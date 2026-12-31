// SPDX-License-Identifier: MPL-2.0
//! Dedicated push-to-talk and hands-free voice capture for Automater Wingsuit.
//!
//! Deliberately independent of `dictation-owner.lock` so talking directly to
//! Wingsuit works seamlessly even while Automater Lite owns the global system
//! dictation hotkey.
//!
//! Architecture (zero API keys required):
//! 1. Captures 16 kHz mono audio via Mini's `AudioSource` (native WASAPI/CoreAudio/ALSA).
//! 2. Runs a continuous adaptive [`EnergyVad`] (adaptive room noise floor, 330 ms
//!    pre-roll so first syllables are never clipped, 550 ms pause hangover, and
//!    750 ms steady-noise escape for PC fans/hums). In hands-free mode, silence
//!    never accumulates unboundedly or times out while waiting for the user.
//! 3. Streams active speech chunks to `streaming-zipformer` (~25 ms/chunk) for
//!    live on-screen captions without ever blocking on a per-turn `warm` request.
//! 4. As soon as the user pauses, transcribes the exact clean voiced utterance
//!    via warm local `parakeet-tdt-0.6b-v3` (~190 ms warm on CPU, full punctuation),
//!    falling back to the live Zipformer transcript if needed.

use crate::{
    calibration::{Calibration, ChoiceKey},
    capture::{self, pcm16_base64, AudioSource, STT_SAMPLE_RATE},
    engine::{Engine, EngineError, Reply},
    settings::EngineProvider,
    state::Mic,
};
use automater_voice_models::{DEFAULT_STT_MODEL_ID, STREAMING_STT_MODEL_ID};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(60);
const VAD_FRAME_SAMPLES: usize = 480; // 30 ms at 16 kHz
const STREAM_CHUNK_SAMPLES: usize = 3_200; // 200 ms live caption chunks
const STREAM_PENDING_CAP: usize = 24_000;
const MAX_PTT_SAMPLES: usize = 25 * STT_SAMPLE_RATE as usize;
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_STOP_WAIT: Duration = Duration::from_millis(350);
const PARAKEET_TIMEOUT: Duration = Duration::from_secs(12);
const EMIT_GAP: Duration = Duration::from_millis(100);
const EARLY_MIN_SPEECH_MS: usize = 180;
const EARLY_PAUSE_MS: usize = 240;
const EARLY_QUIET_MIN_DB: f32 = -52.0;
const EARLY_QUIET_MARGIN_DB: f32 = 6.0;

/// Computes RMS level in dBFS for `f32` audio samples in `-1.0..=1.0`.
pub fn rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let acc: f64 = samples
        .iter()
        .map(|&s| {
            let v = if s.is_finite() { s as f64 } else { 0.0 };
            v * v
        })
        .sum::<f64>()
        / samples.len() as f64;
    if acc <= 1e-12 {
        return -120.0;
    }
    (20.0 * acc.sqrt().log10()) as f32
}

/// Strips non-speech tags that local ASR models occasionally emit for noise
/// (`[BLANK_AUDIO]`, `(coughing)`, `*laughs*`, `♪`) and normalizes whitespace.
pub fn clean_transcript(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut bracket_depth: usize = 0;
    let mut paren_depth: usize = 0;
    let mut in_asterisk = false;

    for ch in text.chars() {
        match ch {
            '[' => bracket_depth += 1,
            ']' if bracket_depth > 0 => {
                bracket_depth -= 1;
                cleaned.push(' ');
            }
            '(' => paren_depth += 1,
            ')' if paren_depth > 0 => {
                paren_depth -= 1;
                cleaned.push(' ');
            }
            '*' => {
                in_asterisk = !in_asterisk;
                cleaned.push(' ');
            }
            '♪' | '♫' => cleaned.push(' '),
            _ if bracket_depth == 0 && paren_depth == 0 && !in_asterisk => cleaned.push(ch),
            _ => {}
        }
    }

    if !cleaned.chars().any(|c| c.is_alphanumeric()) {
        return String::new();
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, PartialEq)]
pub enum VadEvent {
    /// Speech started; payload contains the pre-roll + opening frames.
    Start(Vec<f32>),
    /// Speech ended cleanly; payload is the complete utterance including pre-roll.
    End(Vec<f32>),
}

/// Adaptive energy VAD ported from FreeFall (`audio/vad.py`):
/// - Adapts `noise_db` continuously to the room floor while quiet.
/// - Preserves a 330 ms pre-roll ring so opening consonants are never clipped.
/// - Closes after `hangover_ms` of silence OR `noise_escape_ms` of steady
///   below-speech fan/hum noise, raising the noise floor past the steady hum.
/// - Never fills an unbounded buffer or times out while waiting silently.
#[derive(Debug)]
pub struct EnergyVad {
    rate: usize,
    margin_db: f32,
    min_db: f32,
    start_ms: usize,
    hangover_ms: usize,
    noise_escape_ms: usize,
    noise_escape_db: f32,
    noise_steady_db: f32,
    max_utterance_samples: usize,
    noise_db: f32,
    voiced_samples: usize,
    silent_samples: usize,
    steady_samples: usize,
    steady_lo: f32,
    steady_hi: f32,
    peak_db: f32,
    active: bool,
    buf: Vec<f32>,
    pre: VecDeque<Vec<f32>>,
    pre_max_frames: usize,
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self::new(STT_SAMPLE_RATE as usize)
    }
}

impl EnergyVad {
    pub fn new(rate: usize) -> Self {
        Self {
            rate: rate.max(1),
            margin_db: 10.0,
            min_db: -46.0,
            start_ms: 90,
            hangover_ms: 550,
            noise_escape_ms: 750,
            noise_escape_db: 10.0,
            noise_steady_db: 6.0,
            max_utterance_samples: rate.max(1) * 20,
            noise_db: -60.0,
            voiced_samples: 0,
            silent_samples: 0,
            steady_samples: 0,
            steady_lo: 0.0,
            steady_hi: 0.0,
            peak_db: -120.0,
            active: false,
            buf: Vec::new(),
            pre: VecDeque::with_capacity(12),
            pre_max_frames: 11, // ~330 ms pre-roll at 30 ms/frame
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn noise_db(&self) -> f32 {
        self.noise_db
    }

    pub fn voiced_samples(&self) -> usize {
        self.voiced_samples
    }

    pub fn utterance_samples(&self) -> &[f32] {
        &self.buf
    }

    pub fn feed_frame(&mut self, frame: &[f32]) -> Vec<VadEvent> {
        if frame.is_empty() {
            return Vec::new();
        }
        let samples = frame.len();
        let db = rms_dbfs(frame);
        let threshold = self.min_db.max(self.noise_db + self.margin_db);
        let voiced = db > threshold;

        if !voiced && !self.active {
            self.noise_db = 0.95 * self.noise_db + 0.05 * db;
        }

        let mut events = Vec::new();
        if !self.active {
            if self.pre.len() >= self.pre_max_frames {
                self.pre.pop_front();
            }
            self.pre.push_back(frame.to_vec());
            if voiced {
                self.voiced_samples += samples;
                self.peak_db = self.peak_db.max(db);
            } else {
                self.voiced_samples = 0;
                self.peak_db = -120.0;
            }
            if self.voiced_samples * 1000 >= self.start_ms * self.rate {
                self.active = true;
                self.silent_samples = 0;
                self.steady_samples = 0;
                self.buf.clear();
                for pre_frame in self.pre.drain(..) {
                    self.buf.extend_from_slice(&pre_frame);
                }
                events.push(VadEvent::Start(self.buf.clone()));
            }
            return events;
        }

        self.buf.extend_from_slice(frame);
        if voiced {
            self.peak_db = self.peak_db.max(db);
            self.silent_samples = 0;
            self.track_steady_noise(db, samples);
        } else {
            self.silent_samples += samples;
        }

        let escaped = self.noise_escape_ms > 0
            && self.steady_samples * 1000 >= self.noise_escape_ms * self.rate;
        if escaped {
            self.noise_db = self.noise_db.max(self.steady_hi);
        }

        let silence_done = self.silent_samples * 1000 >= self.hangover_ms * self.rate;
        let max_done = self.buf.len() >= self.max_utterance_samples;

        if silence_done || escaped || max_done {
            let finished = std::mem::take(&mut self.buf);
            self.active = false;
            self.voiced_samples = 0;
            self.silent_samples = 0;
            self.steady_samples = 0;
            self.peak_db = -120.0;
            self.pre.clear();
            events.push(VadEvent::End(finished));
        }
        events
    }

    fn track_steady_noise(&mut self, db: f32, samples: usize) {
        if db > self.peak_db - self.noise_escape_db {
            self.steady_samples = 0;
            return;
        }
        let lo = if self.steady_samples > 0 { self.steady_lo.min(db) } else { db };
        let hi = if self.steady_samples > 0 { self.steady_hi.max(db) } else { db };
        if self.steady_samples > 0 && hi - lo <= self.noise_steady_db {
            self.steady_lo = lo;
            self.steady_hi = hi;
            self.steady_samples += samples;
        } else {
            self.steady_lo = db;
            self.steady_hi = db;
            self.steady_samples = samples;
        }
    }

    pub fn flush(&mut self) -> Option<Vec<f32>> {
        if self.active && !self.buf.is_empty() {
            self.active = false;
            self.voiced_samples = 0;
            self.silent_samples = 0;
            self.steady_samples = 0;
            self.peak_db = -120.0;
            self.pre.clear();
            Some(std::mem::take(&mut self.buf))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EarlyAction {
    None,
    /// Speaker spoke >= 180 ms and paused quietly for >= 240 ms while VAD is
    /// still open: snapshot the utterance and run Parakeet in the background.
    Trigger { fire_prewarm: bool },
    /// Speaker resumed talking (`db > max(-52.0, noise_db + 6.0)`): discard any
    /// in-flight or cached early run so the complete utterance is transcribed.
    Invalidate,
}

/// FreeFall-style early transcription pause tracker:
/// - Tracks voiced duration and strict consecutive quiet samples while `EnergyVad`
///   is active (`db <= max(-52.0, vad.noise_db() + 6.0)`).
/// - Fires `EarlyAction::Trigger` once speech >= 180 ms and pause >= 240 ms
///   (310 ms before the 550 ms VAD hangover ends), firing `on_early_speech` at
///   most once per utterance.
/// - Resuming speech invalidates the in-flight/cached early run cleanly.
#[derive(Debug)]
pub(crate) struct EarlyTranscriber {
    rate: usize,
    spoken_samples: usize,
    silent_samples: usize,
    valid: bool,
    prewarm_fired: bool,
}

impl Default for EarlyTranscriber {
    fn default() -> Self {
        Self::new(STT_SAMPLE_RATE as usize)
    }
}

impl EarlyTranscriber {
    pub(crate) fn new(rate: usize) -> Self {
        Self {
            rate: rate.max(1),
            spoken_samples: 0,
            silent_samples: 0,
            valid: false,
            prewarm_fired: false,
        }
    }

    pub(crate) fn on_start(&mut self, initial_voiced_samples: usize) {
        self.spoken_samples = initial_voiced_samples;
        self.silent_samples = 0;
        self.valid = false;
        self.prewarm_fired = false;
    }

    #[cfg(test)]
    pub(crate) fn is_valid(&self) -> bool {
        self.valid
    }

    pub(crate) fn feed_active_frame(&mut self, frame: &[f32], noise_db: f32) -> EarlyAction {
        if frame.is_empty() {
            return EarlyAction::None;
        }
        let db = rms_dbfs(frame);
        let quiet_threshold = EARLY_QUIET_MIN_DB.max(noise_db + EARLY_QUIET_MARGIN_DB);
        if db <= quiet_threshold {
            self.silent_samples += frame.len();
            if !self.valid
                && self.spoken_samples * 1000 >= EARLY_MIN_SPEECH_MS * self.rate
                && self.silent_samples * 1000 >= EARLY_PAUSE_MS * self.rate
            {
                self.valid = true;
                let fire_prewarm = !self.prewarm_fired;
                self.prewarm_fired = true;
                return EarlyAction::Trigger { fire_prewarm };
            }
            EarlyAction::None
        } else {
            self.spoken_samples += frame.len();
            self.silent_samples = 0;
            if self.valid {
                self.valid = false;
                return EarlyAction::Invalidate;
            }
            EarlyAction::None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WingsuitVoicePhase {
    #[default]
    Idle,
    Listening,
    Transcribing,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WingsuitVoiceSnapshot {
    pub phase: WingsuitVoicePhase,
    pub transcript: String,
    pub level: f32,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

pub type VoiceNotify = Arc<dyn Fn() + Send + Sync>;
pub type VoiceFinal = Arc<dyn Fn(String) + Send + Sync>;

pub struct VoiceSetup {
    pub engine: Arc<Engine>,
    pub audio: Arc<dyn AudioSource>,
    pub mics: Arc<Mutex<Vec<Mic>>>,
    pub dictionary: Arc<crate::dictionary::Dictionary>,
    pub models_dir: PathBuf,
    pub models_ready: bool,
    pub provider: EngineProvider,
    pub calibration: Arc<Calibration>,
    pub choice_key: ChoiceKey,
    pub mic_device_id: Option<String>,
    /// When `true` (Hands-Free Live), silence never times out and we wait
    /// continuously until the user speaks an utterance or cancels.
    pub hands_free: bool,
    pub notify: VoiceNotify,
    /// Optional non-blocking callback fired immediately once the microphone opens
    /// and listening begins (warms screenshot/UI snapshot in parallel during speech).
    pub on_listen_start: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Optional callback fired once per utterance when FreeFall-style early
    /// transcription triggers after a 240 ms pause (used to speculatively warm
    /// the screen frame cache while Parakeet finishes in the background).
    pub on_early_speech: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_final: VoiceFinal,
}

enum VoiceControl {
    Stop,
    Cancel,
}

struct ActiveVoice {
    sender: mpsc::Sender<VoiceControl>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct WingsuitVoice {
    control: Mutex<Option<ActiveVoice>>,
    view: Arc<Mutex<WingsuitVoiceSnapshot>>,
    busy: Arc<AtomicBool>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WingsuitVoice {
    pub fn snapshot(&self) -> WingsuitVoiceSnapshot {
        lock(&self.view).clone()
    }

    #[allow(dead_code)]
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn clear_error(&self) {
        lock(&self.view).error = None;
    }

    pub fn start(&self, setup: VoiceSetup) -> Result<(), String> {
        let mut ctrl = lock(&self.control);
        if self.busy.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !setup.models_ready {
            lock(&self.view).error = Some("models_missing".into());
            (setup.notify)();
            return Err("models_missing".into());
        }
        let microphone = automater_wingsuit_core::session::microphone()?;
        let (tx, rx) = mpsc::channel();
        let (opened_tx, opened_rx) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread_cancelled = Arc::clone(&cancelled);
        self.busy.store(true, Ordering::SeqCst);
        let view = Arc::clone(&self.view);
        let busy = Arc::clone(&self.busy);
        let spawned = thread::Builder::new()
            .name("mini-wingsuit-voice".into())
            .spawn(move || {
                let _mic = microphone;
                run_voice(setup, view, busy, thread_cancelled, rx, opened_tx)
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return Err("wingsuit_voice_failed".into());
        }
        *ctrl = Some(ActiveVoice {
            sender: tx,
            cancelled: Arc::clone(&cancelled),
        });
        match opened_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                if let Some(active) = ctrl.as_ref() {
                    active.cancelled.store(true, Ordering::SeqCst);
                    let _ = active.sender.send(VoiceControl::Cancel);
                }
                Err("mic_unavailable".into())
            }
        }
    }

    pub fn stop(&self) {
        if let Some(active) = lock(&self.control).as_ref() {
            let _ = active.sender.send(VoiceControl::Stop);
        }
    }

    pub fn cancel(&self) {
        if let Some(active) = lock(&self.control).as_ref() {
            active.cancelled.store(true, Ordering::SeqCst);
            let _ = active.sender.send(VoiceControl::Cancel);
        }
    }
}

enum VoiceEnd {
    Utterance(Vec<f32>),
    ManualStop,
    Cancel,
    Fail(&'static str),
}

enum EarlyJob {
    InFlight {
        provider: EngineProvider,
        rx: Receiver<Reply>,
    },
    Ready {
        provider: EngineProvider,
        result: Value,
    },
}

enum Polled {
    Pending,
    Answer(Value),
    Refused,
    Fatal(&'static str),
    Gone,
}

fn poll(slot: &mut Option<Receiver<Reply>>) -> Polled {
    let Some(rx) = slot.as_ref() else {
        return Polled::Gone;
    };
    match rx.try_recv() {
        Ok(Ok(val)) => {
            *slot = None;
            Polled::Answer(val)
        }
        Ok(Err(err)) => {
            *slot = None;
            match err {
                EngineError::Missing | EngineError::Failed => Polled::Fatal(err.code()),
                EngineError::Refused(_) => Polled::Refused,
            }
        }
        Err(TryRecvError::Empty) => Polled::Pending,
        Err(TryRecvError::Disconnected) => {
            *slot = None;
            Polled::Fatal("engine_failed")
        }
    }
}

fn model_dir_string(root: &Path, id: &str) -> String {
    root.join(id).to_string_lossy().into_owned()
}

fn run_voice(
    setup: VoiceSetup,
    view: Arc<Mutex<WingsuitVoiceSnapshot>>,
    busy: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    control: Receiver<VoiceControl>,
    opened: mpsc::Sender<Result<(), String>>,
) {
    let devices = setup.audio.devices();
    *lock(&setup.mics) = devices;

    let mut cap = match setup.audio.open(setup.mic_device_id.as_deref()) {
        Ok(c) => c,
        Err(err) => {
            {
                let mut v = lock(&view);
                v.phase = WingsuitVoicePhase::Idle;
                v.error = Some(err.code().into());
            }
            busy.store(false, Ordering::SeqCst);
            (setup.notify)();
            let _ = opened.send(Err(err.code().into()));
            return;
        }
    };
    if cancelled.load(Ordering::SeqCst) {
        drop(cap);
        *lock(&view) = WingsuitVoiceSnapshot::default();
        busy.store(false, Ordering::SeqCst);
        let _ = opened.send(Ok(()));
        (setup.notify)();
        return;
    }

    let started = Instant::now();
    {
        let mut v = lock(&view);
        *v = WingsuitVoiceSnapshot {
            phase: WingsuitVoicePhase::Listening,
            transcript: String::new(),
            level: 0.0,
            elapsed_ms: 0,
            error: None,
        };
    }
    (setup.notify)();
    if let Some(cb) = setup.on_listen_start.as_ref() {
        cb();
    }
    let _ = opened.send(Ok(()));

    let final_dir = model_dir_string(&setup.models_dir, DEFAULT_STT_MODEL_ID);
    let stream_dir = model_dir_string(&setup.models_dir, STREAMING_STT_MODEL_ID);

    // Note: Do NOT queue `warm` here! `prewarm_wingsuit_voice()` warms Parakeet
    // once at startup; submitting `warm` per turn stalls the single-threaded
    // `automater-voice` worker for up to 15s and starves live captions.
    let mut stream_start: Option<Receiver<Reply>> = None;
    let mut session: Option<String> = None;
    let mut in_flight: Option<Receiver<Reply>> = None;
    let (mut seq, mut streamed_in_utt) = (0u64, 0usize);

    let mut vad = EnergyVad::default();
    let mut early_tracker = EarlyTranscriber::default();
    let mut early_job: Option<EarlyJob> = None;
    let mut pending_vad: Vec<f32> = Vec::with_capacity(VAD_FRAME_SAMPLES * 4);
    let mut read_scratch: Vec<f32> = Vec::with_capacity(4_096);
    // For manual push-to-talk only, keep raw audio so clicking "Tap to send"
    // works even if the speaker was softer than the VAD threshold.
    let mut ptt_raw: Vec<f32> = Vec::new();
    let mut live_text = String::new();
    let mut last_emit = Instant::now();

    let end = loop {
        if cancelled.load(Ordering::SeqCst) {
            break VoiceEnd::Cancel;
        }
        match control.recv_timeout(TICK) {
            Ok(VoiceControl::Stop) => break VoiceEnd::ManualStop,
            Ok(VoiceControl::Cancel) | Err(RecvTimeoutError::Disconnected) => {
                break VoiceEnd::Cancel
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        read_scratch.clear();
        if let Err(err) = cap.read(&mut read_scratch) {
            break VoiceEnd::Fail(err.code());
        }

        if !setup.hands_free && !read_scratch.is_empty() {
            ptt_raw.extend_from_slice(&read_scratch);
            if ptt_raw.len() >= MAX_PTT_SAMPLES {
                break VoiceEnd::ManualStop;
            }
        }

        // Responsive true mic meter (0.0 in quiet room, pulses smoothly with voice).
        let sample_rms = if !read_scratch.is_empty() {
            let sum_sq: f32 = read_scratch.iter().map(|s| s * s).sum();
            (sum_sq / read_scratch.len() as f32).sqrt()
        } else {
            0.0
        };
        let norm_rms = ((sample_rms - 0.003).max(0.0) / 0.14).clamp(0.0, 1.0).sqrt();
        let level = capture::level().max(norm_rms);

        // Feed exact 30 ms frames into adaptive EnergyVad + FreeFall EarlyTranscriber.
        pending_vad.extend_from_slice(&read_scratch);
        let mut finished_utterance: Option<Vec<f32>> = None;
        while pending_vad.len() >= VAD_FRAME_SAMPLES {
            let frame: Vec<f32> = pending_vad.drain(..VAD_FRAME_SAMPLES).collect();
            let mut saw_start = false;
            for ev in vad.feed_frame(&frame) {
                match ev {
                    VadEvent::Start(_) => {
                        saw_start = true;
                        streamed_in_utt = 0;
                        seq = 0;
                        live_text.clear();
                        early_tracker.on_start(vad.voiced_samples());
                        early_job = None;
                        if session.is_none() && stream_start.is_none() {
                            stream_start = Some(setup.engine.submit(json!({
                                "action": "stream-start",
                                "modelDir": stream_dir,
                            })));
                        }
                    }
                    VadEvent::End(utt) => {
                        finished_utterance = Some(utt);
                    }
                }
            }
            if finished_utterance.is_some() {
                break;
            }
            if vad.is_active() && !saw_start {
                match early_tracker.feed_active_frame(&frame, vad.noise_db()) {
                    EarlyAction::Trigger { fire_prewarm } => {
                        let snapshot = vad.utterance_samples();
                        if !snapshot.is_empty() {
                            let provider =
                                setup.calibration.provider(setup.provider, &setup.choice_key);
                            let rx = setup.engine.submit(json!({
                                "action": "transcribe",
                                "modelDir": &final_dir,
                                "modelId": DEFAULT_STT_MODEL_ID,
                                "provider": provider.as_str(),
                                "pcm16": pcm16_base64(snapshot),
                                "sampleRate": STT_SAMPLE_RATE,
                            }));
                            early_job = Some(EarlyJob::InFlight { provider, rx });
                        }
                        if fire_prewarm {
                            if let Some(cb) = setup.on_early_speech.as_ref() {
                                cb();
                            }
                        }
                    }
                    EarlyAction::Invalidate => {
                        early_job = None;
                    }
                    EarlyAction::None => {}
                }
            }
        }

        // Poll any in-flight early Parakeet run non-blockingly so it is already
        // captured by the time the 550 ms hangover ends.
        if matches!(early_job, Some(EarlyJob::InFlight { .. })) {
            if let Some(EarlyJob::InFlight { provider, rx }) = early_job.take() {
                match rx.try_recv() {
                    Ok(Ok(result)) => {
                        early_job = Some(EarlyJob::Ready { provider, result });
                    }
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => {}
                    Err(TryRecvError::Empty) => {
                        early_job = Some(EarlyJob::InFlight { provider, rx });
                    }
                }
            }
        }

        if let Some(utt) = finished_utterance {
            break VoiceEnd::Utterance(utt);
        }

        match poll(&mut stream_start) {
            Polled::Answer(result) if result["supported"] == true => {
                session = result["sessionId"].as_str().map(str::to_string);
            }
            Polled::Fatal(code) => break VoiceEnd::Fail(code),
            _ => {}
        }

        match poll(&mut in_flight) {
            Polled::Answer(result) if result["stale"] == true => session = None,
            Polled::Answer(result) => {
                if let Some(text) = result["text"].as_str() {
                    let cleaned = clean_transcript(text);
                    if !cleaned.is_empty() && cleaned != live_text {
                        live_text = cleaned;
                    }
                }
            }
            Polled::Refused | Polled::Gone => session = None,
            Polled::Fatal(code) => break VoiceEnd::Fail(code),
            Polled::Pending => {}
        }

        // Stream live chunks ONLY while EnergyVad confirms active speech and no
        // early Parakeet run is already active during the pause.
        if vad.is_active() && early_job.is_none() {
            let utt = vad.utterance_samples();
            let pending = utt.len().saturating_sub(streamed_in_utt);
            if let Some(id) = session.as_deref() {
                if in_flight.is_none() && pending >= STREAM_CHUNK_SAMPLES {
                    seq += 1;
                    let from = utt.len() - pending.min(STREAM_PENDING_CAP);
                    in_flight = Some(setup.engine.submit(json!({
                        "action": "stream-audio",
                        "sessionId": id,
                        "seq": seq,
                        "pcm16": pcm16_base64(&utt[from..]),
                        "sampleRate": STT_SAMPLE_RATE,
                    })));
                    streamed_in_utt = utt.len();
                }
            }
        }

        {
            let mut v = lock(&view);
            v.elapsed_ms = started.elapsed().as_millis() as u64;
            v.level = level;
            v.transcript = live_text.clone();
        }
        if last_emit.elapsed() >= EMIT_GAP {
            (setup.notify)();
            last_emit = Instant::now();
        }
    };

    drop(cap);

    let engine_gone = matches!(end, VoiceEnd::Fail(code) if code.starts_with("engine_"));
    let stopped = match (session, engine_gone) {
        (Some(id), false) => {
            Some(setup.engine.submit(json!({ "action": "stream-stop", "sessionId": id })))
        }
        _ => None,
    };

    let end = if cancelled.load(Ordering::SeqCst) {
        VoiceEnd::Cancel
    } else {
        end
    };

    match end {
        VoiceEnd::Cancel => {
            *lock(&view) = WingsuitVoiceSnapshot::default();
            busy.store(false, Ordering::SeqCst);
            (setup.notify)();
        }
        VoiceEnd::Fail(code) => {
            let final_live = clean_transcript(&live_text);
            *lock(&view) = WingsuitVoiceSnapshot {
                phase: WingsuitVoicePhase::Idle,
                transcript: String::new(),
                level: 0.0,
                elapsed_ms: 0,
                error: if final_live.is_empty() { Some(code.into()) } else { None },
            };
            busy.store(false, Ordering::SeqCst);
            (setup.notify)();
            if !final_live.is_empty() && !cancelled.load(Ordering::SeqCst) {
                (setup.on_final)(setup.dictionary.apply_spelling_only(&final_live));
            }
        }
        VoiceEnd::Utterance(utt) => {
            finish_transcription(&setup, &view, &busy, &cancelled, utt, live_text, stopped, early_job, &final_dir);
        }
        VoiceEnd::ManualStop => {
            let audio_to_transcribe = vad.flush().unwrap_or_else(|| {
                if !ptt_raw.is_empty() {
                    ptt_raw.truncate(MAX_PTT_SAMPLES);
                    ptt_raw
                } else {
                    Vec::new()
                }
            });
            finish_transcription(
                &setup,
                &view,
                &busy,
                &cancelled,
                audio_to_transcribe,
                live_text,
                stopped,
                early_job,
                &final_dir,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_transcription(
    setup: &VoiceSetup,
    view: &Arc<Mutex<WingsuitVoiceSnapshot>>,
    busy: &Arc<AtomicBool>,
    cancelled: &AtomicBool,
    audio: Vec<f32>,
    live_text: String,
    stopped: Option<Receiver<Reply>>,
    early_job: Option<EarlyJob>,
    final_dir: &str,
) {
    if cancelled.load(Ordering::SeqCst) {
        *lock(view) = WingsuitVoiceSnapshot::default();
        busy.store(false, Ordering::SeqCst);
        (setup.notify)();
        return;
    }
    {
        let mut v = lock(view);
        v.phase = WingsuitVoicePhase::Transcribing;
        v.level = 0.0;
    }
    (setup.notify)();

    // Local Parakeet (~190 ms warm on CPU) delivers crisp punctuation and full
    // opening consonants without any API key. Consume the FreeFall-style early
    // transcription fired at the 240 ms pause when still valid (0 ms extra wait!),
    // otherwise transcribe the full utterance and fall back to Zipformer if needed.
    let mut parakeet_text = String::new();
    let mut early_consumed = false;

    if let Some(early) = early_job {
        early_consumed = true;
        match early {
            EarlyJob::Ready { provider, result } => {
                setup
                    .calibration
                    .settle(setup.provider, &setup.choice_key, provider, Ok(&result));
                parakeet_text = clean_transcript(result["text"].as_str().unwrap_or(""));
            }
            EarlyJob::InFlight { provider, rx } => {
                if let Ok(Ok(res)) = rx.recv_timeout(PARAKEET_TIMEOUT) {
                    setup
                        .calibration
                        .settle(setup.provider, &setup.choice_key, provider, Ok(&res));
                    parakeet_text = clean_transcript(res["text"].as_str().unwrap_or(""));
                }
            }
        }
    }

    if !early_consumed && !audio.is_empty() {
        let provider = setup.calibration.provider(setup.provider, &setup.choice_key);
        let reply_rx = setup.engine.submit(json!({
            "action": "transcribe",
            "modelDir": final_dir,
            "modelId": DEFAULT_STT_MODEL_ID,
            "provider": provider.as_str(),
            "pcm16": pcm16_base64(&audio),
            "sampleRate": STT_SAMPLE_RATE,
        }));
        if let Ok(Ok(res)) = reply_rx.recv_timeout(PARAKEET_TIMEOUT) {
            setup
                .calibration
                .settle(setup.provider, &setup.choice_key, provider, Ok(&res));
            parakeet_text = clean_transcript(res["text"].as_str().unwrap_or(""));
        }
    }

    let transcribed = if !parakeet_text.is_empty() {
        parakeet_text
    } else {
        stopped
            .and_then(|rx| rx.recv_timeout(STREAM_STOP_WAIT).ok())
            .and_then(Result::ok)
            .and_then(|v| v["text"].as_str().map(str::to_string))
            .map(|t| clean_transcript(&t))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| clean_transcript(&live_text))
    };

    if cancelled.load(Ordering::SeqCst) {
        *lock(view) = WingsuitVoiceSnapshot::default();
        busy.store(false, Ordering::SeqCst);
        (setup.notify)();
        return;
    }

    let final_text = if transcribed.is_empty() {
        String::new()
    } else {
        setup.dictionary.apply_spelling_only(&transcribed)
    };

    *lock(view) = WingsuitVoiceSnapshot {
        phase: WingsuitVoicePhase::Idle,
        transcript: String::new(),
        level: 0.0,
        elapsed_ms: 0,
        error: if final_text.is_empty() && !setup.hands_free {
            Some("wingsuit_voice_empty".into())
        } else {
            None
        },
    };
    busy.store(false, Ordering::SeqCst);
    (setup.notify)();

    if !final_text.is_empty() && !cancelled.load(Ordering::SeqCst) {
        (setup.on_final)(final_text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capture, CaptureError};

    struct SilentCapture {
        samples: Vec<f32>,
    }

    impl Capture for SilentCapture {
        fn read(&mut self, out: &mut Vec<f32>) -> Result<(), CaptureError> {
            out.extend_from_slice(&self.samples);
            Ok(())
        }
    }

    struct FakeAudio;
    impl AudioSource for FakeAudio {
        fn devices(&self) -> Vec<Mic> {
            vec![Mic { id: "fake".into(), label: "Fake Mic".into() }]
        }
        fn open(&self, _: Option<&str>) -> Result<Box<dyn Capture>, CaptureError> {
            Ok(Box::new(SilentCapture { samples: vec![0.01; 1600] }))
        }
    }

    fn tone_frame(amp: f32) -> Vec<f32> {
        (0..VAD_FRAME_SAMPLES)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 16_000.0).sin())
            .collect()
    }

    #[test]
    fn energy_vad_ignores_long_silence_preserves_preroll_and_closes_after_pause() {
        let mut vad = EnergyVad::default();
        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES]; // ~ -66 dBFS room floor

        // 40 seconds of room silence must never open or emit anything.
        for _ in 0..1_333 {
            assert!(vad.feed_frame(&quiet).is_empty());
            assert!(!vad.is_active());
        }

        // 600 ms of speech (-16 dBFS) opens with pre-roll preserved.
        let speech = tone_frame(0.22);
        let mut started = false;
        for _ in 0..20 {
            for ev in vad.feed_frame(&speech) {
                if let VadEvent::Start(pre) = ev {
                    started = true;
                    assert!(pre.len() >= VAD_FRAME_SAMPLES * 8, "expected pre-roll frames");
                }
            }
        }
        assert!(started && vad.is_active());

        // 650 ms of room silence closes the utterance cleanly.
        let mut ended_len = 0usize;
        for _ in 0..22 {
            for ev in vad.feed_frame(&quiet) {
                if let VadEvent::End(utt) = ev {
                    ended_len = utt.len();
                }
            }
        }
        assert!(ended_len > VAD_FRAME_SAMPLES * 25, "utterance should include pre-roll + speech + hangover");
        assert!(!vad.is_active());
    }

    #[test]
    fn energy_vad_escapes_steady_fan_noise_after_speech() {
        let mut vad = EnergyVad::default();
        let loud_speech = tone_frame(0.30); // ~ -13.5 dBFS
        let steady_fan = tone_frame(0.03); // ~ -33.5 dBFS (20 dB under peak, above -46 dBFS floor)

        for _ in 0..10 {
            let _ = vad.feed_frame(&loud_speech);
        }
        assert!(vad.is_active());

        let mut escaped = false;
        for _ in 0..40 {
            for ev in vad.feed_frame(&steady_fan) {
                if matches!(ev, VadEvent::End(_)) {
                    escaped = true;
                }
            }
        }
        assert!(escaped, "steady lower-level fan noise must trigger noise_escape");
        assert!(!vad.is_active());
    }

    #[test]
    fn clean_transcript_drops_noise_tags_and_preserves_speech() {
        assert_eq!(clean_transcript("[BLANK_AUDIO]"), "");
        assert_eq!(clean_transcript("(coughing) ♪"), "");
        assert_eq!(
            clean_transcript(" [music] What is on my screen? (click) "),
            "What is on my screen?"
        );
    }

    #[test]
    fn wingsuit_voice_refuses_cleanly_when_models_missing() {
        let voice = WingsuitVoice::default();
        let dir = std::env::temp_dir().join(format!("mini-ws-voice-test-{}", std::process::id()));
        let res = voice.start(VoiceSetup {
            engine: Arc::new(Engine::start(crate::engine::EngineConfig {
                locate: Box::new(|| None),
                idle_stop: Duration::from_secs(60),
                reply_timeout: Duration::from_secs(5),
            })),
            audio: Arc::new(FakeAudio),
            mics: Arc::new(Mutex::new(Vec::new())),
            dictionary: Arc::new(crate::dictionary::Dictionary::load(&dir)),
            models_dir: dir.clone(),
            models_ready: false,
            provider: EngineProvider::Auto,
            calibration: Arc::new(Calibration::load(&dir)),
            choice_key: ChoiceKey::new(&dir, None),
            mic_device_id: None,
            hands_free: false,
            notify: Arc::new(|| {}),
            on_listen_start: None,
            on_early_speech: None,
            on_final: Arc::new(|_| {}),
        });
        assert_eq!(res, Err("models_missing".into()));
        assert_eq!(voice.snapshot().error.as_deref(), Some("models_missing"));
    }

    #[test]
    fn early_transcriber_triggers_after_240ms_pause_while_utterance_open() {
        let mut vad = EnergyVad::default();
        let mut early = EarlyTranscriber::default();
        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES]; // ~ -66 dBFS
        let speech = tone_frame(0.22); // ~ -16 dBFS

        // Establish quiet room floor.
        for _ in 0..10 {
            assert!(vad.feed_frame(&quiet).is_empty());
        }

        // 240 ms of speech (8 frames of 30 ms): 3 frames trigger Start, 5 more active.
        let mut started = false;
        for _ in 0..8 {
            let mut saw_start = false;
            for ev in vad.feed_frame(&speech) {
                if matches!(ev, VadEvent::Start(_)) {
                    started = true;
                    saw_start = true;
                    early.on_start(vad.voiced_samples());
                }
            }
            if vad.is_active() && !saw_start {
                assert_eq!(early.feed_active_frame(&speech, vad.noise_db()), EarlyAction::None);
            }
        }
        assert!(started && vad.is_active());
        assert!(!early.is_valid());

        // 7 quiet frames (210 ms): still < 240 ms, must not trigger yet.
        for _ in 0..7 {
            assert!(vad.feed_frame(&quiet).is_empty());
            assert!(vad.is_active());
            assert_eq!(early.feed_active_frame(&quiet, vad.noise_db()), EarlyAction::None);
        }
        assert!(!early.is_valid());

        // 8th quiet frame (240 ms): triggers early transcription while VAD is still active!
        assert!(vad.feed_frame(&quiet).is_empty());
        assert!(vad.is_active(), "VAD must remain open past 240 ms pause until 550 ms hangover");
        assert_eq!(
            early.feed_active_frame(&quiet, vad.noise_db()),
            EarlyAction::Trigger { fire_prewarm: true }
        );
        assert!(early.is_valid());

        // Staying quiet until VadEvent::End never re-triggers and stays valid.
        let mut ended = false;
        for _ in 0..15 {
            let evs = vad.feed_frame(&quiet);
            if evs.iter().any(|e| matches!(e, VadEvent::End(_))) {
                ended = true;
                break;
            }
            assert_eq!(early.feed_active_frame(&quiet, vad.noise_db()), EarlyAction::None);
        }
        assert!(ended && !vad.is_active());
        assert!(early.is_valid(), "early transcription should remain valid through VadEvent::End");
    }

    #[test]
    fn early_transcriber_invalidates_when_speech_resumes_and_prewarms_once() {
        let mut vad = EnergyVad::default();
        let mut early = EarlyTranscriber::default();
        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES];
        let speech = tone_frame(0.22);

        for _ in 0..6 {
            let _ = vad.feed_frame(&quiet);
        }
        // Speak 210 ms (7 frames).
        for _ in 0..7 {
            let mut saw_start = false;
            for ev in vad.feed_frame(&speech) {
                if matches!(ev, VadEvent::Start(_)) {
                    saw_start = true;
                    early.on_start(vad.voiced_samples());
                }
            }
            if vad.is_active() && !saw_start {
                assert_eq!(early.feed_active_frame(&speech, vad.noise_db()), EarlyAction::None);
            }
        }
        // Pause 240 ms (8 quiet frames) -> early run triggers.
        let mut triggered = false;
        for _ in 0..8 {
            assert!(vad.feed_frame(&quiet).is_empty());
            if early.feed_active_frame(&quiet, vad.noise_db())
                == (EarlyAction::Trigger { fire_prewarm: true })
            {
                triggered = true;
            }
        }
        assert!(triggered && early.is_valid() && vad.is_active());

        // Speaker resumes talking -> immediately invalidates in-flight early run!
        assert!(vad.feed_frame(&speech).is_empty());
        assert!(vad.is_active());
        assert_eq!(
            early.feed_active_frame(&speech, vad.noise_db()),
            EarlyAction::Invalidate
        );
        assert!(!early.is_valid());

        // A second 240 ms pause later in the same utterance re-triggers early transcription
        // on the fuller utterance without re-firing `on_early_speech` prewarm.
        let mut retriggered_no_prewarm = false;
        for _ in 0..8 {
            assert!(vad.feed_frame(&quiet).is_empty());
            if early.feed_active_frame(&quiet, vad.noise_db())
                == (EarlyAction::Trigger { fire_prewarm: false })
            {
                retriggered_no_prewarm = true;
            }
        }
        assert!(retriggered_no_prewarm && early.is_valid());
    }

    #[test]
    fn early_transcriber_ignores_utterances_shorter_than_180ms() {
        let mut vad = EnergyVad::default();
        let mut early = EarlyTranscriber::default();
        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES];
        let speech = tone_frame(0.22);

        // Only 120 ms of speech (4 frames: 3 to open Start + 1 active).
        for _ in 0..4 {
            let mut saw_start = false;
            for ev in vad.feed_frame(&speech) {
                if matches!(ev, VadEvent::Start(_)) {
                    saw_start = true;
                    early.on_start(vad.voiced_samples());
                }
            }
            if vad.is_active() && !saw_start {
                assert_eq!(early.feed_active_frame(&speech, vad.noise_db()), EarlyAction::None);
            }
        }
        assert!(vad.is_active());

        // Even after 300 ms of quiet, early trigger must not fire (< 180 ms speech).
        for _ in 0..10 {
            assert!(vad.feed_frame(&quiet).is_empty());
            assert_eq!(early.feed_active_frame(&quiet, vad.noise_db()), EarlyAction::None);
        }
        assert!(!early.is_valid());
    }

    struct ScriptedCapture {
        chunks: VecDeque<Vec<f32>>,
        on_exhausted: Option<Box<dyn FnMut() + Send>>,
    }

    impl Capture for ScriptedCapture {
        fn read(&mut self, out: &mut Vec<f32>) -> Result<(), CaptureError> {
            if let Some(chunk) = self.chunks.pop_front() {
                out.extend_from_slice(&chunk);
            } else if let Some(cb) = self.on_exhausted.as_mut() {
                cb();
            }
            Ok(())
        }
    }

    struct ScriptedAudio {
        chunks: Mutex<Option<VecDeque<Vec<f32>>>>,
        on_exhausted: Mutex<Option<Box<dyn FnMut() + Send>>>,
    }

    impl AudioSource for ScriptedAudio {
        fn devices(&self) -> Vec<Mic> {
            vec![Mic { id: "scripted".into(), label: "Scripted Mic".into() }]
        }
        fn open(&self, _: Option<&str>) -> Result<Box<dyn Capture>, CaptureError> {
            Ok(Box::new(ScriptedCapture {
                chunks: lock(&self.chunks).take().unwrap_or_default(),
                on_exhausted: lock(&self.on_exhausted).take(),
            }))
        }
    }

    #[test]
    fn wingsuit_voice_consumes_early_transcription_and_fires_prewarm_once() {
        use crate::{
            engine::tests::fake_engine,
            engine::{IDLE_STOP, REPLY_TIMEOUT},
            paths::tests::Scratch,
        };
        use std::sync::atomic::AtomicUsize;

        let scratch = Scratch::new("ws-voice-early-hit");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[
                ("FAKE_VOICE_LOG", log.to_str().expect("utf-8")),
                ("FAKE_VOICE_TRANSCRIPT", "open settings"),
            ],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));

        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES];
        let speech = tone_frame(0.22);
        let mut chunks = VecDeque::new();
        // 4 quiet frames + 10 speech frames (300 ms) + 22 quiet frames (660 ms)
        for _ in 0..2 {
            let mut c = quiet.clone();
            c.extend_from_slice(&quiet);
            chunks.push_back(c);
        }
        for _ in 0..5 {
            let mut c = speech.clone();
            c.extend_from_slice(&speech);
            chunks.push_back(c);
        }
        for _ in 0..11 {
            let mut c = quiet.clone();
            c.extend_from_slice(&quiet);
            chunks.push_back(c);
        }

        let audio = Arc::new(ScriptedAudio {
            chunks: Mutex::new(Some(chunks)),
            on_exhausted: Mutex::new(None),
        });
        let voice = WingsuitVoice::default();
        let prewarm_hits = Arc::new(AtomicUsize::new(0));
        let prewarm_count = Arc::clone(&prewarm_hits);
        let (done_tx, done_rx) = mpsc::channel();

        voice
            .start(VoiceSetup {
                engine,
                audio,
                mics: Arc::new(Mutex::new(Vec::new())),
                dictionary: Arc::new(crate::dictionary::Dictionary::load(&scratch.0)),
                models_dir: scratch.0.clone(),
                models_ready: true,
                provider: EngineProvider::Cpu,
                calibration: Arc::new(Calibration::load(&scratch.0)),
                choice_key: ChoiceKey::new(&scratch.0, None),
                mic_device_id: None,
                hands_free: true,
                notify: Arc::new(|| {}),
                on_listen_start: None,
                on_early_speech: Some(Arc::new(move || {
                    prewarm_count.fetch_add(1, Ordering::SeqCst);
                })),
                on_final: Arc::new(move |text| {
                    let _ = done_tx.send(text);
                }),
            })
            .expect("voice start");

        let final_text = done_rx.recv_timeout(Duration::from_secs(10)).expect("final text");
        assert_eq!(final_text, "open settings");
        assert_eq!(prewarm_hits.load(Ordering::SeqCst), 1, "on_early_speech fires once");

        let requests: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("log json"))
            .collect();
        let transcribes: Vec<&Value> =
            requests.iter().filter(|r| r["action"] == "transcribe").collect();
        assert_eq!(
            transcribes.len(),
            1,
            "early Parakeet result must be consumed without running transcribe a second time"
        );
    }

    #[test]
    fn wingsuit_voice_discards_invalidated_early_run_and_transcribes_full_utterance() {
        use crate::{
            engine::tests::fake_engine,
            engine::{IDLE_STOP, REPLY_TIMEOUT},
            paths::tests::Scratch,
        };

        let scratch = Scratch::new("ws-voice-early-invalidate");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[
                ("FAKE_VOICE_LOG", log.to_str().expect("utf-8")),
                ("FAKE_VOICE_TRANSCRIPT", "open settings and scroll down"),
            ],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));

        let quiet = vec![0.0005f32; VAD_FRAME_SAMPLES];
        let speech = tone_frame(0.22);
        let mut chunks = VecDeque::new();
        // 4 quiet frames + 10 speech frames + 10 quiet frames (300 ms -> triggers early #1)
        // + 8 more speech frames (240 ms -> invalidates early #1!) -> then manual Stop.
        for _ in 0..2 {
            let mut c = quiet.clone();
            c.extend_from_slice(&quiet);
            chunks.push_back(c);
        }
        for _ in 0..5 {
            let mut c = speech.clone();
            c.extend_from_slice(&speech);
            chunks.push_back(c);
        }
        for _ in 0..5 {
            let mut c = quiet.clone();
            c.extend_from_slice(&quiet);
            chunks.push_back(c);
        }
        for _ in 0..4 {
            let mut c = speech.clone();
            c.extend_from_slice(&speech);
            chunks.push_back(c);
        }

        let voice = Arc::new(WingsuitVoice::default());
        let stop_voice = Arc::clone(&voice);
        let audio = Arc::new(ScriptedAudio {
            chunks: Mutex::new(Some(chunks)),
            on_exhausted: Mutex::new(Some(Box::new(move || {
                stop_voice.stop();
            }))),
        });
        let (done_tx, done_rx) = mpsc::channel();

        voice
            .start(VoiceSetup {
                engine,
                audio,
                mics: Arc::new(Mutex::new(Vec::new())),
                dictionary: Arc::new(crate::dictionary::Dictionary::load(&scratch.0)),
                models_dir: scratch.0.clone(),
                models_ready: true,
                provider: EngineProvider::Cpu,
                calibration: Arc::new(Calibration::load(&scratch.0)),
                choice_key: ChoiceKey::new(&scratch.0, None),
                mic_device_id: None,
                hands_free: false,
                notify: Arc::new(|| {}),
                on_listen_start: None,
                on_early_speech: None,
                on_final: Arc::new(move |text| {
                    let _ = done_tx.send(text);
                }),
            })
            .expect("voice start");

        let final_text = done_rx.recv_timeout(Duration::from_secs(10)).expect("final text");
        assert_eq!(final_text, "open settings and scroll down");

        let requests: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("log json"))
            .collect();
        let transcribes: Vec<u64> = requests
            .iter()
            .filter(|r| r["action"] == "transcribe")
            .filter_map(|r| r["samples"].as_u64())
            .collect();
        assert_eq!(
            transcribes.len(),
            2,
            "expected early transcribe plus final full-utterance transcribe after invalidation: {transcribes:?}"
        );
        assert!(
            transcribes[1] > transcribes[0],
            "final transcribe ({}) must include resumed speech beyond early snapshot ({})",
            transcribes[1],
            transcribes[0]
        );
    }

    #[test]
    fn wingsuit_voice_applies_spelling_only_and_never_expands_dictation_snippets() {
        use crate::{
            dictionary::{Dictionary, Edit, EntryKind},
            engine::tests::fake_engine,
            engine::{IDLE_STOP, REPLY_TIMEOUT},
            paths::tests::Scratch,
        };

        let scratch = Scratch::new("ws-voice-no-snippets");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[
                ("FAKE_VOICE_LOG", log.to_str().expect("utf-8")),
                ("FAKE_VOICE_TRANSCRIPT", "open forma and sign off"),
            ],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let dictionary = Arc::new(Dictionary::load(&scratch.0));
        dictionary
            .upsert(Edit {
                id: None,
                spoken: "forma".into(),
                preferred: "Formah".into(),
                kind: Some(EntryKind::Spelling),
            })
            .unwrap();
        dictionary
            .upsert(Edit {
                id: None,
                spoken: "sign off".into(),
                preferred: "Best regards,\nAlex\n{{clipboard}}".into(),
                kind: Some(EntryKind::Snippet),
            })
            .unwrap();

        let speech = tone_frame(0.22);
        let mut chunks = VecDeque::new();
        for _ in 0..4 {
            let mut c = speech.clone();
            c.extend_from_slice(&speech);
            chunks.push_back(c);
        }
        let voice = Arc::new(WingsuitVoice::default());
        let stop_voice = Arc::clone(&voice);
        let audio = Arc::new(ScriptedAudio {
            chunks: Mutex::new(Some(chunks)),
            on_exhausted: Mutex::new(Some(Box::new(move || stop_voice.stop()))),
        });
        let (done_tx, done_rx) = mpsc::channel();
        voice
            .start(VoiceSetup {
                engine,
                audio,
                mics: Arc::new(Mutex::new(Vec::new())),
                dictionary,
                models_dir: scratch.0.clone(),
                models_ready: true,
                provider: EngineProvider::Cpu,
                calibration: Arc::new(Calibration::load(&scratch.0)),
                choice_key: ChoiceKey::new(&scratch.0, None),
                mic_device_id: None,
                hands_free: false,
                notify: Arc::new(|| {}),
                on_listen_start: None,
                on_early_speech: None,
                on_final: Arc::new(move |text| {
                    let _ = done_tx.send(text);
                }),
            })
            .expect("start");

        let final_text = done_rx.recv_timeout(Duration::from_secs(10)).expect("final");
        assert_eq!(final_text, "open Formah and sign off");
    }

    #[test]
    fn wingsuit_voice_fires_on_listen_start_immediately_while_speaking() {
        use crate::{
            engine::tests::fake_engine,
            engine::{IDLE_STOP, REPLY_TIMEOUT},
            paths::tests::Scratch,
        };
        use std::sync::atomic::AtomicUsize;

        let scratch = Scratch::new("ws-voice-listen-start");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[
                ("FAKE_VOICE_LOG", log.to_str().expect("utf-8")),
                ("FAKE_VOICE_TRANSCRIPT", "check status"),
            ],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let voice = Arc::new(WingsuitVoice::default());
        let listen_hits = Arc::new(AtomicUsize::new(0));
        let listen_counter = Arc::clone(&listen_hits);
        voice
            .start(VoiceSetup {
                engine,
                audio: Arc::new(FakeAudio),
                mics: Arc::new(Mutex::new(Vec::new())),
                dictionary: Arc::new(crate::dictionary::Dictionary::load(&scratch.0)),
                models_dir: scratch.0.clone(),
                models_ready: true,
                provider: EngineProvider::Cpu,
                calibration: Arc::new(Calibration::load(&scratch.0)),
                choice_key: ChoiceKey::new(&scratch.0, None),
                mic_device_id: None,
                hands_free: false,
                notify: Arc::new(|| {}),
                on_listen_start: Some(Arc::new(move || {
                    listen_counter.fetch_add(1, Ordering::SeqCst);
                })),
                on_early_speech: None,
                on_final: Arc::new(|_| {}),
            })
            .expect("start");
        // Must have fired immediately on start before any speech pause!
        assert_eq!(listen_hits.load(Ordering::SeqCst), 1);
        voice.cancel();
    }
}
