// SPDX-License-Identifier: MPL-2.0
//! Full-duplex real-time Live Mode + Hands-Free Continuous Live bridge for Automater Mini Wingsuit.
//!
//! - **BYOK Cloud Realtime (Gemini / OpenAI key — works alongside CLI planners via delegation!):**
//!   Streams raw 16 kHz mic PCM and change-gated screen frames directly into:
//!   - **Gemini Live** (`BidiGenerateContent`, default `gemini-live-1`, ~1 fps native video)
//!   - **Gemini Duplex** (`v1beta/interactions/live`, `gemini-live-duplex-1`, full-duplex)
//!   - **OpenAI Realtime** (`wss://api.openai.com/v1/realtime`, default `gpt-realtime-2.1`,
//!     0.5 fps idle + 2.5 fps post-action bursts with rolling `keep_images = 2` pruning)
//!   Plays native 24 kHz assistant audio out the speakers with instant barge-in cancellation,
//!   executes `wingsuit_act` (with `<5 ms` `@"Label"` UIA grounding) & `wingsuit_find`, and
//!   delegates complex multi-step/coding tasks via `wingsuit_delegate` to the user's selected CLI!
//! - **Official Automater Direct Voice (`automater:fast`):** Metered voice-only realtime relay
//!   (`wss://api.automater.ai/api/hosted-ai/v1/realtime`, included credits, zero API key).
//! - **Hands-Free Continuous Live:** Zero-key continuous voice loop over pre-warmed local
//!   Zipformer STT + warm `codex app-server` / `automater:fast` + Kokoro TTS.

use crate::{
    capture::{pcm16_le, AudioSource},
    speech::resample,
};
use automater_os_control::{LocalDesktopTarget, NativePlatformDriver};
use automater_wingsuit_core::{
    CaptureScope, LiveClientMessage, LivePhase, LiveProvider, LiveServerEvent, LiveStreamHandle,
    WingsuitTarget,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// Post-playback acoustic echo suppression window (ms) after the final sample leaves the speakers.
/// Covers WASAPI buffer tail + room reverberation + mic capture ring flush so speaker bleed
/// cannot trigger false server VAD `speech_started` barge-in.
const LIVE_ECHO_TAIL_MS: u64 = 650;

/// Shared lock-free playback + echo-guard state bridging the WebSocket receiver,
/// continuous 24 kHz output stream, and 16 kHz mic pump with zero false-negative gaps.
#[derive(Default)]
struct LivePlaybackState {
    /// True from the first `AudioPcm24k` delta of a turn until `TurnComplete` or barge-in.
    server_turn_active: AtomicBool,
    /// Number of PCM chunks queued in `audio_rx` awaiting delivery to the output stream.
    pending_chunks: AtomicUsize,
    /// True while the continuous output stream holds unplayed audio or hardware buffer tail.
    speaker_active: AtomicBool,
    /// Monotonic ms since session start when speaker playback finished (`0` = never played).
    last_speaker_end_ms: AtomicU64,
}

impl LivePlaybackState {
    fn is_ai_speaking(&self) -> bool {
        self.server_turn_active.load(Ordering::SeqCst)
            || self.pending_chunks.load(Ordering::SeqCst) > 0
            || self.speaker_active.load(Ordering::SeqCst)
    }

    fn is_echo_guarded(&self, now_ms: u64) -> bool {
        if self.is_ai_speaking() {
            return true;
        }
        let ended = self.last_speaker_end_ms.load(Ordering::SeqCst);
        ended > 0 && now_ms.saturating_sub(ended) < LIVE_ECHO_TAIL_MS
    }
}

fn elapsed_ms(since: &Instant) -> u64 {
    since.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct LiveOutputRing {
    samples: VecDeque<f32>,
    /// Microseconds from `stream_started` until the final queued sample finishes hardware playback.
    drain_end_us: u64,
    ever_played: bool,
    failed: bool,
}

struct ActiveLiveOutputStream {
    // Held for its Drop, which stops and closes the continuous output stream.
    _stream: cpal::Stream,
    rate: u32,
    started: Instant,
    last_push: Instant,
    ring: Arc<Mutex<LiveOutputRing>>,
}

impl ActiveLiveOutputStream {
    fn open() -> Result<Self, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| "no output device".to_string())?;
        let config = device
            .default_output_config()
            .map_err(|e| format!("output config: {e}"))?;
        let rate = config.sample_rate().0.max(1);
        let channels = usize::from(config.channels().max(1));
        let started = Instant::now();
        let ring = Arc::new(Mutex::new(LiveOutputRing {
            samples: VecDeque::with_capacity(rate as usize),
            drain_end_us: 0,
            ever_played: false,
            failed: false,
        }));
        let stream_config = config.config();
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build_live_output_stream::<f32>(
                &device,
                &stream_config,
                channels,
                started,
                Arc::clone(&ring),
                |v| v,
            ),
            cpal::SampleFormat::I16 => build_live_output_stream::<i16>(
                &device,
                &stream_config,
                channels,
                started,
                Arc::clone(&ring),
                |v| (v * 32_767.0) as i16,
            ),
            cpal::SampleFormat::U16 => build_live_output_stream::<u16>(
                &device,
                &stream_config,
                channels,
                started,
                Arc::clone(&ring),
                |v| (v * 32_767.0 + 32_768.0) as u16,
            ),
            other => Err(format!("unsupported output format {other:?}")),
        }?;
        stream.play().map_err(|e| format!("output start: {e}"))?;
        Ok(Self {
            _stream: stream,
            rate,
            started,
            last_push: Instant::now(),
            ring,
        })
    }

    fn push_pcm24k(&mut self, bytes: &[u8]) {
        let samples = pcm16_le_to_f32(bytes);
        if samples.is_empty() {
            return;
        }
        let resampled = resample(&samples, 24_000, self.rate);
        let mut guard = lock_unpoison(&self.ring);
        guard.samples.extend(resampled);
        guard.drain_end_us = 0;
        self.last_push = Instant::now();
    }

    fn is_drained(&self) -> bool {
        let guard = lock_unpoison(&self.ring);
        if guard.failed {
            return true;
        }
        if !guard.samples.is_empty() {
            return false;
        }
        if guard.ever_played && guard.drain_end_us > 0 {
            return self.started.elapsed() >= Duration::from_micros(guard.drain_end_us);
        }
        // Safety fallback if an audio driver stops firing callbacks after draining.
        self.last_push.elapsed() >= Duration::from_secs(3)
    }

    fn is_failed(&self) -> bool {
        lock_unpoison(&self.ring).failed
    }
}

fn build_live_output_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    started: Instant,
    ring: Arc<Mutex<LiveOutputRing>>,
    convert: fn(f32) -> T,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + Send + 'static,
{
    use cpal::traits::DeviceTrait;
    let rate = config.sample_rate.0.max(1);
    let err_ring = Arc::clone(&ring);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let mut guard = lock_unpoison(&ring);
                let had_samples = !guard.samples.is_empty();
                let mut played_frames = 0usize;
                for frame in data.chunks_mut(channels) {
                    let s = match guard.samples.pop_front() {
                        Some(v) => {
                            played_frames += 1;
                            v.clamp(-1.0, 1.0)
                        }
                        None => 0.0,
                    };
                    frame.fill(convert(s));
                }
                if had_samples {
                    guard.ever_played = true;
                    if guard.samples.is_empty() {
                        let ts = info.timestamp();
                        let lead = ts
                            .playback
                            .duration_since(&ts.callback)
                            .unwrap_or(Duration::from_millis(90));
                        let audio =
                            Duration::from_secs_f64(played_frames as f64 / f64::from(rate));
                        let end = started.elapsed() + lead + audio;
                        guard.drain_end_us = end.as_micros() as u64;
                    } else {
                        guard.drain_end_us = 0;
                    }
                }
            },
            move |_| {
                lock_unpoison(&err_ring).failed = true;
            },
            None,
        )
        .map_err(|e| format!("output stream: {e}"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MicGatePhase {
    Idle,
    ActiveSpeech,
    TrailingSilence,
}

/// Adaptive client-side ambient noise gate + playback echo suppressor for Live Voice.
///
/// - Calibrates to the room's initial ambient RMS floor over the first 2 frames (~200 ms)
///   while preserving a rolling 200 ms pre-roll so initial consonants are never clipped.
/// - Rejects steady fan/HVAC/room hum via an adaptive SNR threshold (`max(0.022, floor * 2.8)`)
///   and rejects sharp transient mouse/keyboard clicks via 4-subframe continuity checks.
/// - Emits a short vocal hangover (250 ms) followed by clean digital-zero PCM16LE frames
///   (900 ms) when speech stops so server VAD cleanly commits turns even in noisy rooms,
///   then stops sending frames completely while idle (preventing phantom triggers and saving credits).
/// - Suppresses all mic uplink + clears pre-roll whenever AI audio is generating, playing out
///   of speakers, or within the 650 ms acoustic echo tail.
struct LiveMicGate {
    phase: MicGatePhase,
    calibration_left: usize,
    noise_floor_rms: f32,
    pre_roll: VecDeque<Vec<u8>>,
    speech_dropped_at_ms: u64,
    silence_started_at_ms: u64,
    flat_active_frames: usize,
    flat_min_rms: f32,
    flat_max_rms: f32,
}

impl LiveMicGate {
    const CALIBRATION_FRAMES: usize = 2;
    const PRE_ROLL_FRAMES: usize = 2;
    const MIN_OPEN_RMS: f32 = 0.015;
    const MIN_KEEP_RMS: f32 = 0.010;
    const OPEN_SNR_MULT: f32 = 2.6;
    const KEEP_SNR_MULT: f32 = 1.8;
    const NOISE_FLOOR_MIN: f32 = 0.003;
    const NOISE_FLOOR_MAX: f32 = 0.035;
    const VOCAL_HANGOVER_MS: u64 = 250;
    const TRAILING_SILENCE_MS: u64 = 900;
    const FLAT_NOISE_ADAPT_FRAMES: usize = 25;

    fn new() -> Self {
        Self {
            phase: MicGatePhase::Idle,
            calibration_left: Self::CALIBRATION_FRAMES,
            noise_floor_rms: 0.008,
            pre_roll: VecDeque::with_capacity(Self::PRE_ROLL_FRAMES + 1),
            speech_dropped_at_ms: 0,
            silence_started_at_ms: 0,
            flat_active_frames: 0,
            flat_min_rms: f32::MAX,
            flat_max_rms: 0.0,
        }
    }

    #[cfg_attr(not(any(feature = "hosted-optin", test)), allow(dead_code))]
    fn is_speech_active(&self) -> bool {
        self.phase == MicGatePhase::ActiveSpeech
    }

    fn open_threshold(&self) -> f32 {
        (self.noise_floor_rms * Self::OPEN_SNR_MULT).max(Self::MIN_OPEN_RMS)
    }

    fn keep_threshold(&self) -> f32 {
        (self.noise_floor_rms * Self::KEEP_SNR_MULT).max(Self::MIN_KEEP_RMS)
    }

    fn push_pre_roll(&mut self, pcm_bytes: Vec<u8>) {
        if self.pre_roll.len() >= Self::PRE_ROLL_FRAMES {
            self.pre_roll.pop_front();
        }
        self.pre_roll.push_back(pcm_bytes);
    }

    fn adapt_noise_floor(&mut self, rms: f32) {
        let clamped = rms.clamp(Self::NOISE_FLOOR_MIN, Self::NOISE_FLOOR_MAX);
        let alpha = if clamped > self.noise_floor_rms { 0.12 } else { 0.06 };
        self.noise_floor_rms = (self.noise_floor_rms * (1.0 - alpha) + clamped * alpha)
            .clamp(Self::NOISE_FLOOR_MIN, Self::NOISE_FLOOR_MAX);
    }

    fn reset_flat_tracker(&mut self) {
        self.flat_active_frames = 0;
        self.flat_min_rms = f32::MAX;
        self.flat_max_rms = 0.0;
    }

    fn is_speech_onset(samples: &[f32], frame_rms: f32, open_thresh: f32) -> bool {
        if frame_rms < open_thresh {
            return false;
        }
        // Very strong speech burst opens immediately even if it starts late in the 100 ms window.
        if frame_rms >= open_thresh * 1.8 {
            return true;
        }
        // Split into 4 sub-frames (~25 ms each) so 5–15 ms desk/key impulses (1 sub-frame)
        // never open the gate while real syllables (2+ sub-frames) open on the very first chunk.
        let sub_len = (samples.len() / 4).max(1);
        let sub_thresh = open_thresh * 0.72;
        let active_subs = samples
            .chunks(sub_len)
            .take(4)
            .filter(|sub| frame_rms_f32(sub) >= sub_thresh)
            .count();
        active_subs >= 2
    }

    /// Processes one 16 kHz mono mic chunk and returns zero or more PCM16LE frames to transmit.
    fn process(&mut self, samples: &[f32], now_ms: u64, echo_guarded: bool) -> Vec<Vec<u8>> {
        if samples.is_empty() {
            return Vec::new();
        }

        // Strict playback & room echo suppression: never stream speaker bleed back to server VAD,
        // clear pre-roll so echo cannot leak into the next turn, and freeze room noise floor.
        if echo_guarded {
            self.phase = MicGatePhase::Idle;
            self.pre_roll.clear();
            self.reset_flat_tracker();
            return Vec::new();
        }

        let rms = frame_rms_f32(samples);
        let pcm = pcm16_le(samples);

        // Quick 2-frame room noise calibration right when the session starts.
        if self.calibration_left > 0 {
            let clamped = rms.clamp(Self::NOISE_FLOOR_MIN, Self::NOISE_FLOOR_MAX);
            if self.calibration_left == Self::CALIBRATION_FRAMES {
                self.noise_floor_rms = clamped;
            } else {
                self.noise_floor_rms =
                    ((self.noise_floor_rms + clamped) * 0.5).clamp(Self::NOISE_FLOOR_MIN, Self::NOISE_FLOOR_MAX);
            }
            self.calibration_left -= 1;
            self.push_pre_roll(pcm);
            return Vec::new();
        }

        let open_thresh = self.open_threshold();
        let keep_thresh = self.keep_threshold();

        match self.phase {
            MicGatePhase::Idle => {
                if Self::is_speech_onset(samples, rms, open_thresh) {
                    self.phase = MicGatePhase::ActiveSpeech;
                    self.speech_dropped_at_ms = 0;
                    self.reset_flat_tracker();
                    let mut out = Vec::with_capacity(self.pre_roll.len() + 1);
                    while let Some(prev) = self.pre_roll.pop_front() {
                        out.push(prev);
                    }
                    out.push(pcm);
                    out
                } else {
                    self.adapt_noise_floor(rms);
                    self.push_pre_roll(pcm);
                    Vec::new()
                }
            }
            MicGatePhase::ActiveSpeech => {
                if rms >= keep_thresh {
                    self.speech_dropped_at_ms = 0;
                    // Guard against sudden constant HVAC / fan startup locking the gate open:
                    // steady mechanical hum has very narrow RMS modulation compared to human speech.
                    if rms < 0.06 {
                        self.flat_active_frames += 1;
                        self.flat_min_rms = self.flat_min_rms.min(rms);
                        self.flat_max_rms = self.flat_max_rms.max(rms);
                        if self.flat_active_frames >= Self::FLAT_NOISE_ADAPT_FRAMES
                            && self.flat_max_rms > 0.0
                            && (self.flat_min_rms / self.flat_max_rms) >= 0.72
                        {
                            self.noise_floor_rms = self
                                .flat_min_rms
                                .clamp(Self::NOISE_FLOOR_MIN, Self::NOISE_FLOOR_MAX);
                            self.reset_flat_tracker();
                            self.phase = MicGatePhase::TrailingSilence;
                            self.silence_started_at_ms = now_ms;
                            return vec![vec![0u8; pcm.len()]];
                        }
                    } else {
                        self.reset_flat_tracker();
                    }
                    vec![pcm]
                } else {
                    self.reset_flat_tracker();
                    if self.speech_dropped_at_ms == 0 {
                        self.speech_dropped_at_ms = now_ms;
                    }
                    if now_ms.saturating_sub(self.speech_dropped_at_ms) < Self::VOCAL_HANGOVER_MS {
                        vec![pcm]
                    } else {
                        self.phase = MicGatePhase::TrailingSilence;
                        self.silence_started_at_ms = now_ms;
                        vec![vec![0u8; pcm.len()]]
                    }
                }
            }
            MicGatePhase::TrailingSilence => {
                if Self::is_speech_onset(samples, rms, open_thresh) {
                    self.phase = MicGatePhase::ActiveSpeech;
                    self.speech_dropped_at_ms = 0;
                    self.reset_flat_tracker();
                    vec![pcm]
                } else if now_ms.saturating_sub(self.silence_started_at_ms) < Self::TRAILING_SILENCE_MS {
                    self.adapt_noise_floor(rms);
                    // Pure digital zero ensures server VAD reliably commits the turn even in a noisy room.
                    vec![vec![0u8; pcm.len()]]
                } else {
                    self.adapt_noise_floor(rms);
                    self.phase = MicGatePhase::Idle;
                    self.pre_roll.clear();
                    self.push_pre_roll(pcm);
                    Vec::new()
                }
            }
        }
    }
}

fn frame_rms_f32(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = if s.is_finite() { f64::from(s) } else { 0.0 };
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub type LiveFollowupSender = Arc<dyn Fn(String) + Send + Sync>;
/// What to look at, with the target that sees it if an app is picked.
pub type LiveView = Option<(CaptureScope, Option<Arc<dyn WingsuitTarget>>)>;

pub struct LiveBridgeConfig {
    #[cfg(feature = "hosted-optin")]
    pub hosted: Option<Arc<crate::hosted::Account>>,
    pub provider: LiveProvider,
    pub api_key: String,
    pub model: String,
    pub capture_scope: CaptureScope,
    /// Asked before every picture: the person can pick an app in the middle of a talk.
    pub view: Arc<dyn Fn() -> LiveView + Send + Sync>,
    pub local_only: bool,
    pub seat: Arc<automater_wingsuit_core::WingsuitSeatArbiter>,
    pub audio: Arc<dyn AudioSource>,
    pub mic_device_id: Option<String>,
    pub on_phase: Arc<dyn Fn(LivePhase, Option<String>) + Send + Sync>,
    pub on_transcript: Arc<dyn Fn(String, bool) + Send + Sync>,
    pub on_tool_command: Arc<dyn Fn(String) -> (bool, String) + Send + Sync>,
    pub on_find_target: Arc<dyn Fn(String) -> (bool, String) + Send + Sync>,
    pub on_delegate_task: Arc<dyn Fn(String, LiveFollowupSender) -> (bool, String) + Send + Sync>,
    pub on_frame_scale: Arc<dyn Fn(u32, u32, f32) + Send + Sync>,
}

struct LiveToolJob {
    id: String,
    name: String,
    args: automater_json::Value,
}

pub struct HandsFreeConfig {
    pub start_listen: Arc<dyn Fn(Arc<dyn Fn(String) + Send + Sync>) -> Result<(), String> + Send + Sync>,
    pub cancel_listen: Arc<dyn Fn() + Send + Sync>,
    pub is_listening: Arc<dyn Fn() -> bool + Send + Sync>,
    pub is_speaking: Arc<dyn Fn() -> bool + Send + Sync>,
    pub run_utterance: Arc<dyn Fn(String) -> Result<Option<String>, String> + Send + Sync>,
    pub on_phase: Arc<dyn Fn(LivePhase, Option<String>) + Send + Sync>,
}

struct ActiveLive {
    stop_flag: Arc<AtomicBool>,
    barge_in_flag: Arc<AtomicBool>,
    handle_slot: Arc<Mutex<Option<LiveStreamHandle>>>,
    audio_tx: Option<mpsc::Sender<Vec<u8>>>,
    tool_tx: Option<mpsc::Sender<LiveToolJob>>,
    on_stop: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
pub struct WingsuitLiveBridge {
    active: Arc<Mutex<Option<ActiveLive>>>,
}

impl WingsuitLiveBridge {
    pub fn is_running(&self) -> bool {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| !a.stop_flag.load(Ordering::SeqCst)))
            .unwrap_or(false)
    }

    pub fn stop(&self) {
        let taken = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(live) = taken {
            live.stop_flag.store(true, Ordering::SeqCst);
            live.barge_in_flag.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = live.handle_slot.lock() {
                if let Some(h) = slot.take() {
                    h.stop();
                }
            }
            if let Some(cb) = live.on_stop {
                cb();
            }
            drop(live.tool_tx);
            drop(live.audio_tx);
        }
    }

    /// Starts a zero-key Hands-Free Continuous Live voice loop:
    /// listen (Zipformer) -> act/answer (warm Codex / Automater Fast) -> speak (warm Kokoro) -> listen again.
    pub fn start_hands_free(&self, cfg: HandsFreeConfig) -> Result<(), String> {
        self.stop();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let barge_in_flag = Arc::new(AtomicBool::new(false));
        let handle_slot: Arc<Mutex<Option<LiveStreamHandle>>> = Arc::new(Mutex::new(None));
        let active_ref = Arc::clone(&self.active);

        let cancel_on_stop = Arc::clone(&cfg.cancel_listen);
        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveLive {
                stop_flag: Arc::clone(&stop_flag),
                barge_in_flag,
                handle_slot,
                audio_tx: None,
                tool_tx: None,
                on_stop: Some(cancel_on_stop),
            });
        }

        let loop_stop = Arc::clone(&stop_flag);
        thread::Builder::new()
            .name("mini-wingsuit-handsfree".into())
            .spawn(move || {
                let mut current_phase: Option<LivePhase> = None;
                let mut set_phase = |next: LivePhase, err: Option<String>| {
                    if current_phase == Some(next) && err.is_none() {
                        return;
                    }
                    current_phase = Some(next);
                    (cfg.on_phase)(next, err);
                };

                set_phase(LivePhase::Listening, None);
                while !loop_stop.load(Ordering::SeqCst) {
                    while !loop_stop.load(Ordering::SeqCst) && (cfg.is_speaking)() {
                        thread::sleep(Duration::from_millis(70));
                    }
                    if loop_stop.load(Ordering::SeqCst) {
                        break;
                    }

                    set_phase(LivePhase::Listening, None);
                    let (tx, rx) = mpsc::channel::<String>();
                    let tx_slot = Arc::new(Mutex::new(Some(tx)));
                    let send_final = Arc::new(move |text: String| {
                        if let Ok(mut g) = tx_slot.lock() {
                            if let Some(sender) = g.take() {
                                let _ = sender.send(text);
                            }
                        }
                    });

                    if loop_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Err(err) = (cfg.start_listen)(send_final) {
                        loop_stop.store(true, Ordering::SeqCst);
                        if let Ok(mut g) = active_ref.lock() {
                            if g.as_ref().is_some_and(|a| Arc::ptr_eq(&a.stop_flag, &loop_stop)) {
                                *g = None;
                            }
                        }
                        set_phase(LivePhase::Off, Some(err));
                        return;
                    }
                    if loop_stop.load(Ordering::SeqCst) {
                        (cfg.cancel_listen)();
                        break;
                    }

                    let mut heard: Option<String> = None;
                    while !loop_stop.load(Ordering::SeqCst) {
                        match rx.recv_timeout(Duration::from_millis(120)) {
                            Ok(text) => {
                                let trimmed = text.trim().to_string();
                                if !trimmed.is_empty() {
                                    heard = Some(trimmed);
                                }
                                break;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if !(cfg.is_listening)() {
                                    if let Ok(t) = rx.try_recv() {
                                        let trimmed = t.trim().to_string();
                                        if !trimmed.is_empty() {
                                            heard = Some(trimmed);
                                        }
                                    }
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }

                    if loop_stop.load(Ordering::SeqCst) {
                        (cfg.cancel_listen)();
                        break;
                    }

                    let Some(utterance) = heard else {
                        thread::sleep(Duration::from_millis(300));
                        continue;
                    };

                    if automater_wingsuit_core::LiveSessionState::is_spoken_stop_word(&utterance) {
                        loop_stop.store(true, Ordering::SeqCst);
                        break;
                    }
                    if loop_stop.load(Ordering::SeqCst) {
                        break;
                    }

                    set_phase(LivePhase::Acting, None);
                    match (cfg.run_utterance)(utterance) {
                        Ok(Some(_)) => {
                            if !loop_stop.load(Ordering::SeqCst) {
                                set_phase(LivePhase::Speaking, None);
                                thread::sleep(Duration::from_millis(120));
                                while !loop_stop.load(Ordering::SeqCst) && (cfg.is_speaking)() {
                                    thread::sleep(Duration::from_millis(70));
                                }
                                thread::sleep(Duration::from_millis(240));
                            }
                        }
                        Ok(None) => {
                            thread::sleep(Duration::from_millis(220));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(450));
                        }
                    }
                }

                if let Ok(mut g) = active_ref.lock() {
                    if g.as_ref().is_some_and(|a| Arc::ptr_eq(&a.stop_flag, &loop_stop)) {
                        *g = None;
                    }
                }
                set_phase(LivePhase::Off, None);
            })
            .map_err(|_| "wingsuit_live_failed".to_string())?;

        Ok(())
    }

    pub fn start(&self, cfg: LiveBridgeConfig) -> Result<(), String> {
        self.stop();

        if cfg.local_only {
            return Err("live_requires_cloud_provider".into());
        }
        let microphone = automater_wingsuit_core::session::microphone()?;
        if let CaptureScope::PrivateApp { pid, .. } = &cfg.capture_scope {
            if *pid == 0 || *pid == std::process::id() {
                return Err("wingsuit_app_target_unavailable".into());
            }
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let connected_flag = Arc::new(AtomicBool::new(false));
        let barge_in_flag = Arc::new(AtomicBool::new(false));
        let session_start = Instant::now();
        let playback_state = Arc::new(LivePlaybackState::default());
        let last_act_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let (audio_tx, audio_rx) = mpsc::channel::<Vec<u8>>();

        // Dedicated continuous 24 kHz PCM playback thread:
        // Keeps a single output stream open across each AI spoken turn (zero 100 ms stream-reopen
        // clicks/stutter) and maintains exact `LivePlaybackState` so the mic pump suppresses
        // speaker echo through hardware buffer drain + the 650 ms room echo tail.
        let play_stop = Arc::clone(&stop_flag);
        let play_barge = Arc::clone(&barge_in_flag);
        let play_state = Arc::clone(&playback_state);
        let play_phase = Arc::clone(&cfg.on_phase);
        let _ = thread::Builder::new()
            .name("mini-wingsuit-live-audio".into())
            .spawn(move || {
                let mut stream: Option<ActiveLiveOutputStream> = None;
                let mut warned_no_device = false;
                let mut played_any_in_turn = false;

                let close_stream = |stream: &mut Option<ActiveLiveOutputStream>,
                                    played_any: &mut bool,
                                    state: &LivePlaybackState,
                                    start: &Instant| {
                    drop(stream.take());
                    if *played_any {
                        // Record speaker-end timestamp BEFORE clearing `speaker_active` so
                        // `is_echo_guarded()` never has a false-negative gap.
                        state
                            .last_speaker_end_ms
                            .store(elapsed_ms(start), Ordering::SeqCst);
                        *played_any = false;
                    }
                    state.speaker_active.store(false, Ordering::SeqCst);
                };

                while !play_stop.load(Ordering::SeqCst) {
                    if play_barge.swap(false, Ordering::SeqCst) {
                        while audio_rx.try_recv().is_ok() {}
                        play_state.pending_chunks.store(0, Ordering::SeqCst);
                        close_stream(&mut stream, &mut played_any_in_turn, &play_state, &session_start);
                        continue;
                    }
                    match audio_rx.recv_timeout(Duration::from_millis(25)) {
                        Ok(first_bytes) => {
                            // Mark speaker active BEFORE decrementing `pending_chunks` so
                            // `is_ai_speaking()` / `is_echo_guarded()` never flicker false.
                            play_state.speaker_active.store(true, Ordering::SeqCst);
                            let mut batch = vec![first_bytes];
                            while let Ok(more) = audio_rx.try_recv() {
                                batch.push(more);
                            }
                            let count = batch.len();
                            play_state
                                .pending_chunks
                                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |prev| {
                                    Some(prev.saturating_sub(count))
                                })
                                .ok();

                            if play_barge.load(Ordering::SeqCst) {
                                close_stream(
                                    &mut stream,
                                    &mut played_any_in_turn,
                                    &play_state,
                                    &session_start,
                                );
                                continue;
                            }

                            if stream.as_ref().is_some_and(ActiveLiveOutputStream::is_failed) {
                                drop(stream.take());
                            }
                            if stream.is_none() {
                                match ActiveLiveOutputStream::open() {
                                    Ok(opened) => {
                                        warned_no_device = false;
                                        stream = Some(opened);
                                    }
                                    Err(err) => {
                                        if !warned_no_device {
                                            eprintln!("[wingsuit-live] output stream unavailable: {err}");
                                            warned_no_device = true;
                                        }
                                        play_state.speaker_active.store(false, Ordering::SeqCst);
                                        continue;
                                    }
                                }
                            }
                            if let Some(out) = stream.as_mut() {
                                for chunk in batch {
                                    out.push_pcm24k(&chunk);
                                    played_any_in_turn = true;
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let server_done = !play_state.server_turn_active.load(Ordering::SeqCst);
                            let queue_empty = play_state.pending_chunks.load(Ordering::SeqCst) == 0;
                            if server_done && queue_empty {
                                if let Some(out) = stream.as_ref() {
                                    if out.is_drained() {
                                        close_stream(
                                            &mut stream,
                                            &mut played_any_in_turn,
                                            &play_state,
                                            &session_start,
                                        );
                                        if !play_stop.load(Ordering::SeqCst)
                                            && !play_state.is_ai_speaking()
                                        {
                                            play_phase(LivePhase::Listening, None);
                                        }
                                    }
                                } else if play_state.speaker_active.swap(false, Ordering::SeqCst)
                                    && !play_stop.load(Ordering::SeqCst)
                                    && !play_state.is_ai_speaking()
                                {
                                    play_phase(LivePhase::Listening, None);
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                close_stream(&mut stream, &mut played_any_in_turn, &play_state, &session_start);
            });

        let handle_slot: Arc<Mutex<Option<LiveStreamHandle>>> = Arc::new(Mutex::new(None));
        let (tool_tx, tool_rx) = mpsc::channel::<LiveToolJob>();

        // Dedicated FIFO OS worker thread for Live tool calls (`wingsuit_act`, `wingsuit_find`,
        // `wingsuit_delegate`). Running off the Tokio WebSocket worker thread BOTH prevents
        // nested `block_on` panics AND keeps live audio streaming + barge-in completely non-blocking.
        {
            let tool_stop = Arc::clone(&stop_flag);
            let tool_slot = Arc::clone(&handle_slot);
            let tool_last_act = Arc::clone(&last_act_at);
            let tool_on_phase = Arc::clone(&cfg.on_phase);
            let tool_on_cmd = Arc::clone(&cfg.on_tool_command);
            let tool_on_find = Arc::clone(&cfg.on_find_target);
            let tool_on_delegate = Arc::clone(&cfg.on_delegate_task);
            let _ = thread::Builder::new()
                .name("mini-wingsuit-live-tool".into())
                .spawn(move || {
                    while let Ok(job) = tool_rx.recv() {
                        if tool_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        tool_on_phase(LivePhase::Acting, None);
                        let exec_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            match job.name.as_str() {
                                "wingsuit_find" => {
                                    let query = job
                                        .args
                                        .get("query")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    if query.is_empty() {
                                        (false, "empty query".to_string())
                                    } else {
                                        tool_on_find(query)
                                    }
                                }
                                "wingsuit_delegate" => {
                                    let task = job
                                        .args
                                        .get("task")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    if task.is_empty() {
                                        (false, "empty task".to_string())
                                    } else {
                                        let followup_slot = Arc::clone(&tool_slot);
                                        let followup_stop = Arc::clone(&tool_stop);
                                        let send_followup: LiveFollowupSender =
                                            Arc::new(move |note| {
                                                if followup_stop.load(Ordering::SeqCst) {
                                                    return;
                                                }
                                                if let Ok(slot) = followup_slot.lock() {
                                                    if let Some(h) = slot.as_ref() {
                                                        h.try_send(LiveClientMessage::SendText(note));
                                                    }
                                                }
                                            });
                                        tool_on_delegate(task, send_followup)
                                    }
                                }
                                _ => {
                                    let cmd_line = job
                                        .args
                                        .get("command")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string();
                                    if cmd_line.is_empty() {
                                        (false, "empty command".to_string())
                                    } else {
                                        let res = tool_on_cmd(cmd_line);
                                        if let Ok(mut ts) = tool_last_act.lock() {
                                            *ts = Some(Instant::now());
                                        }
                                        res
                                    }
                                }
                            }
                        }));
                        let (ok, msg) = match exec_result {
                            Ok(pair) => pair,
                            Err(_) => {
                                eprintln!(
                                    "[wingsuit-live] recovered panic in live tool `{}`",
                                    job.name
                                );
                                (false, "live tool execution failed unexpectedly".to_string())
                            }
                        };
                        if !tool_stop.load(Ordering::SeqCst) {
                            if let Ok(slot) = tool_slot.lock() {
                                if let Some(h) = slot.as_ref() {
                                    h.try_send(LiveClientMessage::SendToolResponse {
                                        id: job.id,
                                        name: job.name,
                                        ok,
                                        message: msg,
                                    });
                                }
                            }
                            tool_on_phase(LivePhase::Listening, None);
                        }
                    }
                });
        }

        let ev_handle_slot = Arc::clone(&handle_slot);
        let ev_stop = Arc::clone(&stop_flag);
        let ev_connected = Arc::clone(&connected_flag);
        let ev_barge = Arc::clone(&barge_in_flag);
        let ev_playback = Arc::clone(&playback_state);
        let ev_audio_tx = audio_tx.clone();
        let ev_tool_tx = tool_tx.clone();
        let ev_active = Arc::clone(&self.active);
        let on_phase = Arc::clone(&cfg.on_phase);
        let on_transcript = Arc::clone(&cfg.on_transcript);

        let clear_active = move |stop: &Arc<AtomicBool>| {
            if let Ok(mut g) = ev_active.lock() {
                if g.as_ref().is_some_and(|a| Arc::ptr_eq(&a.stop_flag, stop)) {
                    *g = None;
                }
            }
        };

        #[cfg(feature = "hosted-optin")]
        let last_speech = Arc::new(Mutex::new(None::<std::time::Instant>));
        #[cfg(feature = "hosted-optin")]
        let response_clock = Arc::clone(&last_speech);
        #[cfg(feature = "hosted-optin")]
        let hosted = cfg.hosted;
        #[cfg(feature = "hosted-optin")]
        let manual_stop: Option<Arc<dyn Fn() + Send + Sync>> = hosted.clone().map(|account| {
            Arc::new(move || account.audio_finished()) as Arc<dyn Fn() + Send + Sync>
        });
        #[cfg(not(feature = "hosted-optin"))]
        let manual_stop = None;
        #[cfg(feature = "hosted-optin")]
        let receiving = Arc::new(AtomicBool::new(false));
        #[cfg(feature = "hosted-optin")]
        let playing_response = Arc::clone(&receiving);

        let on_event = move |ev: LiveServerEvent| {
            if ev_stop.load(Ordering::SeqCst) {
                return;
            }
            match ev {
                LiveServerEvent::Connected => {
                    ev_connected.store(true, Ordering::SeqCst);
                    on_phase(LivePhase::Listening, None);
                }
                LiveServerEvent::AudioPcm24k(bytes) => {
                    #[cfg(feature = "hosted-optin")]
                    if let Some(account) = &hosted {
                        if !playing_response.swap(true, Ordering::SeqCst) {
                            if let Some(start) = response_clock.lock().ok().and_then(|mut t| t.take()) {
                                account.first_audio(start.elapsed().as_millis() as u64);
                            }
                        }
                    }
                    // Set `server_turn_active` and `pending_chunks` BEFORE queueing audio so
                    // the mic echo guard engages instantaneously with zero race window.
                    ev_playback.server_turn_active.store(true, Ordering::SeqCst);
                    ev_playback.pending_chunks.fetch_add(1, Ordering::SeqCst);
                    ev_barge.store(false, Ordering::SeqCst);
                    on_phase(LivePhase::Speaking, None);
                    if ev_audio_tx.send(bytes).is_err() {
                        ev_playback
                            .pending_chunks
                            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |p| {
                                Some(p.saturating_sub(1))
                            })
                            .ok();
                    }
                }
                LiveServerEvent::Interrupted => {
                    // OpenAI Realtime emits `input_audio_buffer.speech_started` even while idle/listening
                    // (normal user turn start). Only flush playback when AI audio is actually active.
                    if ev_playback.is_ai_speaking() {
                        #[cfg(feature = "hosted-optin")]
                        playing_response.store(false, Ordering::SeqCst);
                        ev_playback.server_turn_active.store(false, Ordering::SeqCst);
                        ev_barge.store(true, Ordering::SeqCst);
                        on_phase(LivePhase::Listening, None);
                    }
                }
                LiveServerEvent::UserTranscript(text) => {
                    let is_stop = automater_wingsuit_core::LiveSessionState::is_spoken_stop_word(&text);
                    on_transcript(text, true);
                    if is_stop {
                        ev_stop.store(true, Ordering::SeqCst);
                        ev_playback.server_turn_active.store(false, Ordering::SeqCst);
                        ev_barge.store(true, Ordering::SeqCst);
                        if let Ok(mut slot) = ev_handle_slot.lock() {
                            if let Some(h) = slot.take() {
                                h.stop();
                            }
                        }
                        clear_active(&ev_stop);
                        on_phase(LivePhase::Off, None);
                    }
                }
                LiveServerEvent::Transcript(text) => {
                    on_transcript(text, false);
                }
                LiveServerEvent::TurnComplete => {
                    #[cfg(feature = "hosted-optin")]
                    playing_response.store(false, Ordering::SeqCst);
                    ev_playback.server_turn_active.store(false, Ordering::SeqCst);
                    // Only return UI to `Listening` immediately when no local audio remains to play;
                    // otherwise the playback thread emits `Listening` as soon as the speakers finish.
                    if !ev_playback.is_ai_speaking() {
                        on_phase(LivePhase::Listening, None);
                    }
                }
                LiveServerEvent::HostedTrace(trace) => {
                    #[cfg(feature = "hosted-optin")]
                    if let Some(account) = &hosted {
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&trace.to_string()) {
                            account.record_live_trace(&parsed);
                        }
                    }
                    #[cfg(not(feature = "hosted-optin"))]
                    let _ = trace;
                }
                LiveServerEvent::ToolCall { id, name, args } => {
                    let _ = ev_tool_tx.send(LiveToolJob { id, name, args });
                }
                LiveServerEvent::Error(err) => {
                    ev_stop.store(true, Ordering::SeqCst);
                    clear_active(&ev_stop);
                    on_phase(LivePhase::Off, Some(err));
                }
                LiveServerEvent::Closed => {
                    ev_stop.store(true, Ordering::SeqCst);
                    clear_active(&ev_stop);
                    on_phase(LivePhase::Off, None);
                }
            }
        };

        let _rt_guard = tauri::async_runtime::handle().inner().enter();
        let handle = match cfg.provider {
            LiveProvider::GeminiLive => {
                LiveStreamHandle::start_gemini_live(cfg.api_key, cfg.model, on_event)
                    .map_err(|e| format!("wingsuit_live_failed: {e}"))?
            }
            LiveProvider::GeminiDuplex => {
                LiveStreamHandle::start_gemini_duplex(cfg.api_key, cfg.model, on_event)
                    .map_err(|e| format!("wingsuit_live_failed: {e}"))?
            }
            #[cfg(feature = "hosted-optin")]
            LiveProvider::AutomaterAudio => {
                LiveStreamHandle::start_automater_audio(cfg.api_key, on_event)
                    .map_err(|_| "mini_hosted_unavailable".to_string())?
            }
            LiveProvider::OpenAiRealtime => {
                LiveStreamHandle::start_openai_realtime(cfg.api_key, cfg.model, on_event)
                    .map_err(|e| format!("wingsuit_live_failed: {e}"))?
            }
            LiveProvider::LocalLoop => {
                return Err("wingsuit_live_needs_key".into());
            }
        };

        if let Ok(mut slot) = handle_slot.lock() {
            *slot = Some(handle);
        }

        // Spawn 16 kHz mic pump gated by `LiveMicGate` (echo suppression + adaptive room noise floor).
        let mic_stop = Arc::clone(&stop_flag);
        let mic_connected = Arc::clone(&connected_flag);
        let mic_audio = Arc::clone(&cfg.audio);
        let mic_id = cfg.mic_device_id;
        let mic_slot = Arc::clone(&handle_slot);
        let mic_phase = Arc::clone(&cfg.on_phase);
        let mic_playback = Arc::clone(&playback_state);
        let _ = thread::Builder::new()
            .name("mini-wingsuit-live-mic".into())
            .spawn(move || {
                let _mic = microphone;
                while !mic_stop.load(Ordering::SeqCst) && !mic_connected.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(60));
                }
                if mic_stop.load(Ordering::SeqCst) {
                    return;
                }
                let failed = || {
                    if !mic_stop.swap(true, Ordering::SeqCst) {
                        if let Ok(mut slot) = mic_slot.lock() {
                            if let Some(handle) = slot.take() {
                                handle.stop();
                            }
                        }
                        mic_phase(LivePhase::Off, Some("wingsuit_live_no_mic".into()));
                    }
                };
                let Ok(mut cap) = mic_audio.open(mic_id.as_deref()) else {
                    failed();
                    return;
                };
                let mut samples = Vec::with_capacity(4096);
                let mut gate = LiveMicGate::new();
                while !mic_stop.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(100));
                    samples.clear();
                    if cap.read(&mut samples).is_err() {
                        failed();
                        break;
                    }
                    if samples.len() >= 1200 {
                        let now_ms = elapsed_ms(&session_start);
                        let echo_guarded = mic_playback.is_echo_guarded(now_ms);
                        let outbound = gate.process(&samples, now_ms, echo_guarded);
                        if !outbound.is_empty() {
                            #[cfg(feature = "hosted-optin")]
                            if gate.is_speech_active() && !receiving.load(Ordering::SeqCst) {
                                if let Ok(mut t) = last_speech.lock() {
                                    *t = Some(std::time::Instant::now());
                                }
                            }
                            if let Ok(slot) = mic_slot.lock() {
                                if let Some(h) = slot.as_ref() {
                                    for bytes in outbound {
                                        h.try_send(LiveClientMessage::SendPcm16Audio(bytes));
                                    }
                                }
                            }
                        }
                    }
                }
            });

        // Spawn change-gated screen frame pump for BYOK vision-capable Live providers:
        // - Gemini Live / Gemini Duplex: up to 1 fps native video stream
        // - OpenAI Realtime (gpt-realtime-2.1): 0.5 fps idle + 2.5 fps (400 ms) burst for
        //   2 seconds after any `wingsuit_act` tool call (rolling keep_images=2 pruning in core).
        // - AutomaterAudio (Official hosted Direct voice): strictly voice-only (no screen frames).
        let stream_screen = matches!(
            cfg.provider,
            LiveProvider::GeminiLive | LiveProvider::GeminiDuplex | LiveProvider::OpenAiRealtime
        ) && !matches!(cfg.capture_scope, CaptureScope::AiFleetOnly);

        if stream_screen {
            let scr_stop = Arc::clone(&stop_flag);
            let scr_connected = Arc::clone(&connected_flag);
            let scr_slot = Arc::clone(&handle_slot);
            let scr_view = cfg.view;
            let scr_seat = cfg.seat;
            let scr_provider = cfg.provider;
            let scr_last_act = Arc::clone(&last_act_at);
            let scr_on_scale = Arc::clone(&cfg.on_frame_scale);
            let _ = thread::Builder::new()
                .name("mini-wingsuit-live-screen".into())
                .spawn(move || {
                    while !scr_stop.load(Ordering::SeqCst) && !scr_connected.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(80));
                    }
                    if scr_stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let screen = LocalDesktopTarget::new(
                        "mini-live",
                        NativePlatformDriver::for_seat(scr_seat),
                    );
                    let mut last_sig: u64 = 0;
                    let mut last_sent = Instant::now() - Duration::from_secs(10);
                    let keepalive_interval = if scr_provider == LiveProvider::OpenAiRealtime {
                        Duration::from_secs(8)
                    } else {
                        Duration::from_secs(5)
                    };
                    while !scr_stop.load(Ordering::SeqCst) {
                        let in_burst = scr_provider == LiveProvider::OpenAiRealtime
                            && scr_last_act
                                .lock()
                                .ok()
                                .and_then(|g| *g)
                                .is_some_and(|t| t.elapsed() <= Duration::from_secs(2));
                        let picture = scr_view().and_then(|(scope, app)| {
                            tauri::async_runtime::block_on(async {
                                match app {
                                    Some(app) => app.capture_latest_frame(&scope).await,
                                    None => screen.refresh_hot_frame(&scope).await,
                                }
                            })
                            .ok()?
                        });
                        if let Some(frame) = picture {
                            scr_on_scale(frame.width, frame.height, frame.scale);
                            let sig = quick_frame_sig(&frame.jpeg_bytes);
                            if sig != last_sig || last_sent.elapsed() >= keepalive_interval {
                                last_sig = sig;
                                last_sent = Instant::now();
                                if let Ok(slot) = scr_slot.lock() {
                                    if let Some(h) = slot.as_ref() {
                                        h.try_send(LiveClientMessage::SendJpegFrame(frame.jpeg_bytes));
                                    }
                                }
                            }
                        }
                        let sleep_ms = if in_burst {
                            400
                        } else if scr_provider == LiveProvider::OpenAiRealtime {
                            2000
                        } else {
                            1000
                        };
                        thread::sleep(Duration::from_millis(sleep_ms));
                    }
                });
        }

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveLive {
                stop_flag,
                barge_in_flag,
                handle_slot,
                audio_tx: Some(audio_tx),
                tool_tx: Some(tool_tx),
                on_stop: manual_stop,
            });
        }
        Ok(())
    }
}

fn pcm16_le_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32_768.0)
        .collect()
}

fn quick_frame_sig(bytes: &[u8]) -> u64 {
    let mut h: u64 = bytes.len() as u64;
    let step = (bytes.len() / 64).max(1);
    for &b in bytes.iter().step_by(step) {
        h = h.wrapping_mul(1_099_511_628_211).wrapping_add(b as u64);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn hands_free_live_stop_prevents_restart_after_voice_cancel() {
        let bridge = WingsuitLiveBridge::default();
        let listen_starts = Arc::new(AtomicUsize::new(0));
        let listening = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = mpsc::channel();
        let (off_tx, off_rx) = mpsc::channel();

        let ls = Arc::clone(&listen_starts);
        let l_flag = Arc::clone(&listening);
        let c_flag = Arc::clone(&listening);
        let i_flag = Arc::clone(&listening);

        bridge
            .start_hands_free(HandsFreeConfig {
                start_listen: Arc::new(move |_on_final| {
                    ls.fetch_add(1, Ordering::SeqCst);
                    l_flag.store(true, Ordering::SeqCst);
                    let _ = started_tx.send(());
                    Ok(())
                }),
                cancel_listen: Arc::new(move || {
                    c_flag.store(false, Ordering::SeqCst);
                }),
                is_listening: Arc::new(move || i_flag.load(Ordering::SeqCst)),
                is_speaking: Arc::new(|| false),
                run_utterance: Arc::new(|_| Ok(None)),
                on_phase: Arc::new(move |phase, _| {
                    if phase == LivePhase::Off {
                        let _ = off_tx.send(());
                    }
                }),
            })
            .expect("start hands-free");

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("listen started");
        bridge.stop();
        off_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("live transitioned off");
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            listen_starts.load(Ordering::SeqCst),
            1,
            "stopped Hands-Free Live must NEVER restart listening"
        );
        assert!(!bridge.is_running());
    }

    #[test]
    fn hands_free_live_deduplicates_listening_phase_across_silent_cycles() {
        let bridge = WingsuitLiveBridge::default();
        let listen_starts = Arc::new(AtomicUsize::new(0));
        let listening_phase_calls = Arc::new(AtomicUsize::new(0));
        let (second_tx, second_rx) = mpsc::channel();
        let (off_tx, off_rx) = mpsc::channel();

        let ls = Arc::clone(&listen_starts);
        let lp = Arc::clone(&listening_phase_calls);
        let second_tx = Arc::new(Mutex::new(Some(second_tx)));

        bridge
            .start_hands_free(HandsFreeConfig {
                start_listen: Arc::new(move |on_final| {
                    let count = ls.fetch_add(1, Ordering::SeqCst) + 1;
                    // Return empty silence immediately to force silent recycle
                    on_final(String::new());
                    if count >= 2 {
                        if let Some(tx) = second_tx.lock().ok().and_then(|mut g| g.take()) {
                            let _ = tx.send(());
                        }
                    }
                    Ok(())
                }),
                cancel_listen: Arc::new(|| {}),
                is_listening: Arc::new(|| false),
                is_speaking: Arc::new(|| false),
                run_utterance: Arc::new(|_| Ok(None)),
                on_phase: Arc::new(move |phase, _| {
                    if phase == LivePhase::Listening {
                        lp.fetch_add(1, Ordering::SeqCst);
                    }
                    if phase == LivePhase::Off {
                        let _ = off_tx.send(());
                    }
                }),
            })
            .expect("start hands-free");

        second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("completed two silent cycles");
        bridge.stop();
        off_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("live transitioned off");

        assert!(listen_starts.load(Ordering::SeqCst) >= 2);
        assert_eq!(
            listening_phase_calls.load(Ordering::SeqCst),
            1,
            "silent VAD recycle loops must emit Listening once, never flickering state/overlay"
        );
    }

    fn tone_chunk(rms: f32) -> Vec<f32> {
        let amp = rms * std::f32::consts::SQRT_2;
        (0..1600)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 16_000.0).sin())
            .collect()
    }

    #[test]
    fn live_mic_gate_suppresses_steady_ambient_room_noise_and_clicks() {
        let mut gate = LiveMicGate::new();
        // Moderate ambient fan/AC room noise (~0.015 RMS) calibrates the floor and never opens.
        let ambient = tone_chunk(0.015);
        for step in 0..20 {
            let out = gate.process(&ambient, step * 100, false);
            assert!(
                out.is_empty(),
                "steady ambient noise must never transmit frames (step {step})"
            );
        }

        // Sharp 10 ms mouse click impulse inside one of 4 sub-frames must be rejected too.
        let mut click = tone_chunk(0.012);
        for s in click.iter_mut().take(180) {
            *s = 0.14;
        }
        let out = gate.process(&click, 2_100, false);
        assert!(out.is_empty(), "single-subframe mouse/key click must not trigger speech");
    }

    #[test]
    fn live_mic_gate_preserves_preroll_and_sends_zeroed_vad_commit_tail() {
        let mut gate = LiveMicGate::new();
        let ambient = tone_chunk(0.006);
        let speech = tone_chunk(0.075);

        // Calibrate room floor (2 frames) + 1 idle frame -> populates 2-frame pre-roll.
        assert!(gate.process(&ambient, 100, false).is_empty());
        assert!(gate.process(&ambient, 200, false).is_empty());
        assert!(gate.process(&ambient, 300, false).is_empty());

        // Real speech opens immediately and flushes 2 pre-roll frames + current speech frame = 3 frames.
        let onset = gate.process(&speech, 400, false);
        assert_eq!(onset.len(), 3, "speech onset must flush 200 ms pre-roll + speech frame");
        assert!(gate.is_speech_active());

        // Continued speech streams 1 frame per tick.
        assert_eq!(gate.process(&speech, 500, false).len(), 1);

        // Speech drops back to ambient: vocal hangover sends real mic audio briefly (250 ms)...
        let h1 = gate.process(&ambient, 600, false);
        assert_eq!(h1.len(), 1);
        assert!(h1[0].iter().any(|&b| b != 0), "hangover keeps real voice tail");
        let h2 = gate.process(&ambient, 800, false);
        assert_eq!(h2.len(), 1);

        // ...then transitions to clean digital-zero silence for 900 ms so server VAD commits cleanly.
        let z1 = gate.process(&ambient, 900, false);
        assert_eq!(z1.len(), 1);
        assert!(
            z1[0].iter().all(|&b| b == 0),
            "trailing silence must transmit pure digital zeros for reliable server VAD commit"
        );
        assert!(!gate.is_speech_active());

        // Still inside 900 ms trailing silence window at t=1700 ms.
        let z_mid = gate.process(&ambient, 1_700, false);
        assert_eq!(z_mid.len(), 1);
        assert!(z_mid[0].iter().all(|&b| b == 0));

        // After 900 ms trailing silence expires (t=1800 ms), gate closes and transmits 0 bytes.
        assert!(gate.process(&ambient, 1_800, false).is_empty());
        assert!(gate.process(&ambient, 1_900, false).is_empty());
    }

    #[test]
    fn live_mic_gate_blocks_loud_speaker_echo_during_playback_and_echo_tail() {
        let mut gate = LiveMicGate::new();
        let ambient = tone_chunk(0.006);
        let speaker_bleed = tone_chunk(0.11);
        let user_speech = tone_chunk(0.08);

        // Calibrate quiet room.
        assert!(gate.process(&ambient, 100, false).is_empty());
        assert!(gate.process(&ambient, 200, false).is_empty());

        // While AI audio is playing (`echo_guarded = true`), even loud speaker bleed sends ZERO frames
        // and never corrupts pre-roll or room noise floor.
        for step in 3..15 {
            assert!(
                gate.process(&speaker_bleed, step * 100, true).is_empty(),
                "speaker bleed must be 100% muted during echo guard"
            );
        }

        // Once echo guard clears after playback + 650 ms tail, the next human utterance opens
        // immediately with ZERO leaked speaker echo in its pre-roll!
        let resumed = gate.process(&user_speech, 2_000, false);
        assert_eq!(
            resumed.len(),
            1,
            "pre-roll must be empty right after echo guard so zero speaker bleed leaks forward"
        );
        assert!(gate.is_speech_active());
    }

    #[test]
    fn live_mic_gate_recovers_after_sudden_hvac_noise_rise() {
        let mut gate = LiveMicGate::new();
        let quiet = tone_chunk(0.005);
        let hvac = tone_chunk(0.030);

        // Calibrate in a quiet room.
        assert!(gate.process(&quiet, 100, false).is_empty());
        assert!(gate.process(&quiet, 200, false).is_empty());

        // Sudden steady HVAC turns on at 0.030 RMS: may open initially, then auto-adapts and closes.
        let mut closed_after_adapt = false;
        for step in 3..45 {
            let out = gate.process(&hvac, step * 100, false);
            if step >= 38 && out.is_empty() {
                closed_after_adapt = true;
            }
        }
        assert!(
            closed_after_adapt,
            "steady HVAC startup must auto-adapt noise floor and close gate cleanly"
        );
    }

    #[test]
    fn live_mic_gate_hears_soft_speech_in_quiet_room() {
        let mut gate = LiveMicGate::new();
        let quiet = tone_chunk(0.004);
        let soft_speech = tone_chunk(0.020);
        assert!(gate.process(&quiet, 100, false).is_empty());
        assert!(gate.process(&quiet, 200, false).is_empty());
        assert!(gate.process(&quiet, 300, false).is_empty());
        let onset = gate.process(&soft_speech, 400, false);
        assert_eq!(onset.len(), 3, "soft speech in a quiet room must still open cleanly with pre-roll");
        assert!(gate.is_speech_active());
    }

    #[test]
    fn live_playback_state_echo_guard_spans_server_queue_speaker_and_tail() {
        let state = LivePlaybackState::default();
        assert!(!state.is_echo_guarded(100));

        // 1. Server turn active engages guard immediately.
        state.server_turn_active.store(true, Ordering::SeqCst);
        state.pending_chunks.store(1, Ordering::SeqCst);
        assert!(state.is_echo_guarded(200));

        // 2. Server finishes streaming (`TurnComplete`), but speakers still play queued audio.
        state.server_turn_active.store(false, Ordering::SeqCst);
        state.speaker_active.store(true, Ordering::SeqCst);
        state.pending_chunks.store(0, Ordering::SeqCst);
        assert!(state.is_ai_speaking());
        assert!(state.is_echo_guarded(500));

        // 3. Speakers finish at t=1000 ms -> echo tail guards through t=1649 ms.
        state.last_speaker_end_ms.store(1_000, Ordering::SeqCst);
        state.speaker_active.store(false, Ordering::SeqCst);
        assert!(!state.is_ai_speaking());
        assert!(state.is_echo_guarded(1_000));
        assert!(state.is_echo_guarded(1_649));

        // 4. At t=1650 ms (650 ms tail elapsed), mic re-opens for user's next turn.
        assert!(!state.is_echo_guarded(1_650));
    }
}
