// SPDX-License-Identifier: MPL-2.0
//! Talk back's voice: a first-in first-out queue feeding a 2-stage TTS pipeline
//! (Stage 1 synthesizes WAV via Kokoro into a bounded `sync_channel(2)`, while
//! Stage 2 plays decoded PCM on the default output device). Because Stage 1
//! pre-synthesizes sentence N+1 while Stage 2 plays sentence N, multi-sentence
//! replies play back-to-back with zero dead gap.
//!
//! Speech never talks over dictation: a line waits while a take is listening
//! or transcribing, and one made while a take started waits for it to end
//! before it plays. A line the worker cannot make is dropped and the next one
//! goes on. At most [`MAX_QUEUED`] lines wait; the oldest go first. The
//! spoken text is never logged.

use crate::engine::Engine;
use crate::speak::NoticeKind;
use automater_dictation::audio::open_output_stream_with_config;
use serde_json::json;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError, TrySendError},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// Lines waiting at most; a burst keeps the newest.
pub const MAX_QUEUED: usize = 20;
/// What Test speak says.
pub const TEST_LINE: &str = "This is how your agents will sound.";
/// How often a waiting line looks whether the take is over.
const TAKE_POLL: Duration = Duration::from_millis(50);
/// Bounded pre-synthesized buffer between Stage 1 (synth) and Stage 2 (playback).
const READY_BUFFER_CAP: usize = 2;
/// Subtle voice-accepted audio cue parameters (40 ms, 660 Hz -> 880 Hz, vol 0.10).
const ACK_CUE_RATE: u32 = 24_000;
const ACK_CUE_MS: usize = 40;
const ACK_CUE_VOLUME: f32 = 0.10;
/// Sample rate for synthesized Horizon Drift alert earcons (24 kHz).
pub const ALERT_CUE_RATE: u32 = 24_000;

/// Subtle synthesized audio earcons played when `settings.audio_alerts` is enabled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertCue {
    DictationStart,
    DictationStop,
    NeedsYou,
    TaskDone,
    Summary,
    Error,
}

impl AlertCue {
    /// Exact cue duration in milliseconds.
    pub fn duration_ms(self) -> usize {
        match self {
            Self::DictationStart => 55,
            Self::DictationStop => 55,
            Self::NeedsYou => 140,
            Self::TaskDone => 150,
            Self::Summary => 90,
            Self::Error => 120,
        }
    }

    /// Low gentle playback volume (`0.09..=0.13`) so cues never startle.
    pub fn volume(self) -> f32 {
        match self {
            Self::DictationStart => 0.10,
            Self::DictationStop => 0.10,
            Self::NeedsYou => 0.12,
            Self::TaskDone => 0.11,
            Self::Summary => 0.10,
            Self::Error => 0.12,
        }
    }
}

/// One line to speak.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    /// A Kokoro voice id.
    pub voice: String,
    /// 0 to 1.
    pub volume: f32,
    /// `<models dir>/kokoro-multi-lang-v1_0`
    pub model_dir: PathBuf,
}

/// Outcome of an [`AudioSink`] playback request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayOutcome {
    /// Audio played through to normal completion.
    Completed,
    /// Playback was cancelled before opening the output device or mid-playback.
    Cancelled,
}

/// Plays mono samples and returns when they are done. The real one is
/// [`CpalSink`]; tests bring a fake, so no test opens an audio device.
pub trait AudioSink: Send + Sync {
    fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String>;
    /// Plays mono samples while checking `is_cancelled` before opening the audio
    /// output device and throughout playback, distinguishing cancellation from
    /// normal completion.
    fn play_cancellable(
        &self,
        samples: &[f32],
        sample_rate: u32,
        volume: f32,
        started: &dyn Fn(),
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<PlayOutcome, String> {
        if is_cancelled() {
            return Ok(PlayOutcome::Cancelled);
        }
        self.play(samples, sample_rate, volume, started)?;
        if is_cancelled() {
            Ok(PlayOutcome::Cancelled)
        } else {
            Ok(PlayOutcome::Completed)
        }
    }
    /// Requests immediate cancellation of an actively playing stream (when supported).
    fn cancel(&self) {}
}

/// No output (a host built for tests).
pub struct NoSink;

impl AudioSink for NoSink {
    fn play(&self, _: &[f32], _: u32, _: f32, _: &dyn Fn()) -> Result<(), String> {
        Err("no audio output".into())
    }
}

type OnPlayed = Arc<dyn Fn(Line, u64, u64) + Send + Sync>;

pub enum Caption<'a> {
    Playing { text: &'a str, duration_ms: u64, kind: NoticeKind },
    Finished { played: bool },
}

type OnCaption = Arc<dyn Fn(Caption<'_>, u64) + Send + Sync>;

struct QueuedLine {
    line: Line,
    agent: Option<(u64, NoticeKind)>,
    clear_gen: u64,
}

struct Queue {
    lines: VecDeque<QueuedLine>,
    stop: bool,
}

struct Inner {
    queue: Mutex<Queue>,
    wake: Condvar,
    on_played: Mutex<Option<OnPlayed>>,
    on_caption: Mutex<Option<OnCaption>>,
    /// Active lines across Stage 1 (synth), bounded ready channel, and Stage 2 (playback).
    in_pipeline: AtomicUsize,
    /// Bumped on every `clear()` and `Drop` so queued and buffered unplayed lines are dropped cleanly.
    clear_gen: AtomicU64,
    /// Set once `Speech` is dropped so playback checks can observe shutdown lock-free.
    stopped: AtomicBool,
}

/// RAII token tracking one line through Stage 1 -> `sync_channel(2)` -> Stage 2
/// so `is_speaking()` stays `true` seamlessly with zero flicker between stages.
struct PipelinePermit {
    inner: Arc<Inner>,
}

impl PipelinePermit {
    fn acquire(inner: &Arc<Inner>) -> Self {
        inner.in_pipeline.fetch_add(1, Ordering::SeqCst);
        Self { inner: Arc::clone(inner) }
    }
}

impl Drop for PipelinePermit {
    fn drop(&mut self) {
        self.inner.in_pipeline.fetch_sub(1, Ordering::SeqCst);
    }
}

struct ReadyAudio {
    line: Line,
    agent: Option<(u64, NoticeKind)>,
    samples: Vec<f32>,
    rate: u32,
    clear_gen: u64,
    _permit: PipelinePermit,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The queue and its 2-stage synth + playback pipeline; dropping it stops both threads.
pub struct Speech {
    inner: Arc<Inner>,
    engine: Arc<Engine>,
    sink: Arc<dyn AudioSink>,
    busy: Arc<AtomicBool>,
}

impl Speech {
    /// `busy` is the dictation flag: set while a take is listening or
    /// transcribing.
    pub fn start(engine: Arc<Engine>, sink: Arc<dyn AudioSink>, busy: Arc<AtomicBool>) -> Self {
        let inner = Arc::new(Inner {
            queue: Mutex::new(Queue { lines: VecDeque::new(), stop: false }),
            wake: Condvar::new(),
            on_played: Mutex::default(),
            on_caption: Mutex::default(),
            in_pipeline: AtomicUsize::new(0),
            clear_gen: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel::<ReadyAudio>(READY_BUFFER_CAP);

        let synth_inner = Arc::clone(&inner);
        let synth_engine = Arc::clone(&engine);
        let synth_busy = Arc::clone(&busy);
        let synth_spawned = thread::Builder::new()
            .name("mini-speech-synth".into())
            .spawn(move || run_synth(synth_inner, synth_engine, synth_busy, ready_tx));
        if let Err(error) = synth_spawned {
            eprintln!("[mini] talk back: the synth thread did not start: {error}");
        }

        let play_inner = Arc::clone(&inner);
        let play_sink = Arc::clone(&sink);
        let play_busy = Arc::clone(&busy);
        let play_spawned = thread::Builder::new()
            .name("mini-speech-play".into())
            .spawn(move || run_playback(play_inner, play_sink, play_busy, ready_rx));
        if let Err(error) = play_spawned {
            eprintln!("[mini] talk back: the playback thread did not start: {error}");
        }

        Self { inner, engine, sink, busy }
    }

    /// Pre-warms Kokoro TTS silently in the background and keeps its worker hot
    /// in RAM so Wingsuit's first spoken reply does not pay a ~3.5 s cold load.
    pub fn prewarm(&self, model_dir: PathBuf, voice: String) {
        if automater_wingsuit_core::session::available() { return; }
        self.engine.keep_up(true);
        let engine = Arc::clone(&self.engine);
        let _ = thread::Builder::new()
            .name("mini-speech-prewarm".into())
            .spawn(move || {
                let _ = engine.request(json!({
                    "action": "tts",
                    "modelDir": model_dir.to_string_lossy(),
                    "voice": voice,
                    "text": "Hi.",
                }));
            });
    }

    /// Core handles subsequent requests. Release a previously warmed standalone worker.
    pub fn release_local_worker(&self) {
        self.engine.keep_up(false);
        if self.engine.worker().is_some() { self.engine.stop(); }
    }

    /// Play the acknowledgement on a background thread only when speech is idle.
    pub fn play_ack_cue(&self) {
        if self.is_speaking() || self.busy.load(Ordering::SeqCst) {
            return;
        }
        let sink = Arc::clone(&self.sink);
        let _ = thread::Builder::new()
            .name("mini-speech-ack".into())
            .spawn(move || {
                let samples = ack_cue_samples(ACK_CUE_RATE);
                let _ = sink.play(&samples, ACK_CUE_RATE, ACK_CUE_VOLUME, &|| {});
            });
    }

    /// Plays a subtle synthesized earcon on a background thread via `self.sink`.
    /// Never blocks the caller, never fails on `NoSink`, and skips background
    /// alerts while active dictation owns the microphone.
    pub fn play_alert_cue(&self, cue: AlertCue) {
        let busy = self.busy.load(Ordering::SeqCst);
        match cue {
            AlertCue::Summary if busy || self.is_speaking() => return,
            AlertCue::NeedsYou | AlertCue::TaskDone if busy => return,
            _ => {}
        }
        let sink = Arc::clone(&self.sink);
        let _ = thread::Builder::new()
            .name("mini-speech-cue".into())
            .spawn(move || {
                let samples = alert_cue_samples(cue, ALERT_CUE_RATE);
                if !samples.is_empty() {
                    let _ = sink.play(&samples, ALERT_CUE_RATE, cue.volume(), &|| {});
                }
            });
    }

    /// True while a reply is queued, synthesizing, buffered ready, or actively playing audio.
    pub fn is_speaking(&self) -> bool {
        // Check queue before `in_pipeline` (opposite of `next()` which acquires
        // `in_pipeline` before popping `queue`) so there is never a false-negative gap.
        !lock(&self.inner.queue).lines.is_empty()
            || self.inner.in_pipeline.load(Ordering::SeqCst) > 0
    }

    /// Queues a line behind the others, dropping the oldest past the cap.
    pub fn say(&self, line: Line) {
        self.enqueue(line, None);
    }

    pub fn say_agent(&self, line: Line, generation: u64, kind: NoticeKind) {
        self.enqueue(line, Some((generation, kind)));
    }

    pub fn on_caption(&self, callback: OnCaption) {
        *lock(&self.inner.on_caption) = Some(callback);
    }

    pub fn on_played(&self, callback: OnPlayed) {
        *lock(&self.inner.on_played) = Some(callback);
    }

    fn enqueue(&self, line: Line, agent: Option<(u64, NoticeKind)>) {
        let mut queue = lock(&self.inner.queue);
        let clear_gen = self.inner.clear_gen.load(Ordering::SeqCst);
        queue.lines.push_back(QueuedLine { line, agent, clear_gen });
        while queue.lines.len() > MAX_QUEUED {
            queue.lines.pop_front();
        }
        self.inner.wake.notify_all();
    }

    /// Drops every line still waiting or pre-synthesized in the ready buffer
    /// and signals the active audio sink to stop immediately.
    pub fn clear(&self) {
        let mut queue = lock(&self.inner.queue);
        queue.lines.clear();
        self.inner.clear_gen.fetch_add(1, Ordering::SeqCst);
        self.sink.cancel();
        self.inner.wake.notify_all();
    }

    #[cfg(test)]
    pub fn queued(&self) -> usize {
        lock(&self.inner.queue).lines.len()
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        {
            let mut queue = lock(&self.inner.queue);
            queue.lines.clear();
            queue.stop = true;
            self.inner.stopped.store(true, Ordering::SeqCst);
            self.inner.clear_gen.fetch_add(1, Ordering::SeqCst);
        }
        self.sink.cancel();
        self.inner.wake.notify_all();
    }
}

/// Generates a gentle 40 ms upward sine chirp (660 Hz -> 880 Hz) shaped with a
/// smooth Hann envelope so it has zero click or pop.
pub(crate) fn ack_cue_samples(sample_rate: u32) -> Vec<f32> {
    let rate = sample_rate.max(1) as f32;
    let count = ((sample_rate as usize) * ACK_CUE_MS) / 1_000;
    if count == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    let mut phase = 0.0f32;
    let denom = count.saturating_sub(1).max(1) as f32;
    for i in 0..count {
        let t = i as f32 / denom;
        let env = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * t).cos());
        let freq = 660.0 + (880.0 - 660.0) * t;
        phase += 2.0 * std::f32::consts::PI * freq / rate;
        out.push(phase.sin() * env);
    }
    out
}

/// Raised-cosine envelope over `u` in `[0, 1]` with smooth cosine attack and release,
/// guaranteeing exact zero at both endpoints (`u = 0` and `u = 1`) for zero clicks/pops.
fn smooth_note_env(u: f32, attack_frac: f32, decay_rate: f32) -> f32 {
    if u <= 0.0 || u >= 1.0 {
        return 0.0;
    }
    let pi = std::f32::consts::PI;
    let attack = if u < attack_frac {
        0.5 * (1.0 - (pi * (u / attack_frac)).cos())
    } else {
        1.0
    };
    let tail_start = 0.72f32.max(attack_frac);
    let release = if u > tail_start {
        0.5 * (1.0 + (pi * ((u - tail_start) / (1.0 - tail_start))).cos())
    } else {
        1.0
    };
    let decay = (-decay_rate * u).exp();
    attack * decay * release
}

/// Mixes one soft harmonic note window `[start_ms, end_ms]` into `out`.
fn mix_harmonic_note(
    out: &mut [f32],
    sample_rate: u32,
    start_ms: f32,
    end_ms: f32,
    freq_start: f32,
    freq_end: f32,
    harmonic2: f32,
    harmonic3: f32,
    attack_frac: f32,
    decay_rate: f32,
    gain: f32,
) {
    let rate = sample_rate as f32;
    let start_idx = ((start_ms * rate) / 1_000.0).round() as usize;
    let end_idx = (((end_ms * rate) / 1_000.0).round() as usize).min(out.len());
    if end_idx <= start_idx + 1 {
        return;
    }
    let len = end_idx - start_idx;
    let denom = (len - 1) as f32;
    let tau = 2.0 * std::f32::consts::PI;
    let mut phase = 0.0f32;
    for (offset, slot) in out[start_idx..end_idx].iter_mut().enumerate() {
        let u = offset as f32 / denom;
        let freq = freq_start + (freq_end - freq_start) * u;
        phase += tau * freq / rate;
        let env = smooth_note_env(u, attack_frac, decay_rate);
        let overtone_fade = (-3.5 * u).exp();
        let sample = phase.sin()
            + harmonic2 * overtone_fade * (2.0 * phase).sin()
            + harmonic3 * overtone_fade * (3.0 * phase).sin();
        *slot += sample * env * gain;
    }
}

/// Synthesizes crisp, smooth-enveloped, pleasant harmonic PCM earcons at `sample_rate`
/// with smooth cosine fade-in/out and peak normalization strictly within `[-1.0, 1.0]`.
pub fn alert_cue_samples(cue: AlertCue, sample_rate: u32) -> Vec<f32> {
    if sample_rate == 0 {
        return Vec::new();
    }
    let count = ((sample_rate as usize) * cue.duration_ms()) / 1_000;
    if count == 0 {
        return Vec::new();
    }
    let mut out = vec![0.0f32; count];
    match cue {
        // Gentle ascending soft pop (520 Hz -> 740 Hz, 55 ms)
        AlertCue::DictationStart => {
            mix_harmonic_note(&mut out, sample_rate, 0.0, 55.0, 520.0, 740.0, 0.18, 0.0, 0.22, 1.4, 1.0);
        }
        // Soft descending settle (680 Hz -> 460 Hz, 55 ms)
        AlertCue::DictationStop => {
            mix_harmonic_note(&mut out, sample_rate, 0.0, 55.0, 680.0, 460.0, 0.15, 0.0, 0.18, 1.6, 1.0);
        }
        // Warm gentle 2-note bell chime (587 Hz -> 880 Hz, 140 ms)
        AlertCue::NeedsYou => {
            mix_harmonic_note(&mut out, sample_rate, 0.0, 80.0, 587.0, 587.0, 0.24, 0.06, 0.08, 2.8, 0.85);
            mix_harmonic_note(&mut out, sample_rate, 55.0, 140.0, 880.0, 880.0, 0.22, 0.05, 0.08, 3.0, 1.0);
        }
        // Calm major-fifth chime (523 Hz -> 784 Hz, 150 ms)
        AlertCue::TaskDone => {
            mix_harmonic_note(&mut out, sample_rate, 0.0, 85.0, 523.0, 523.0, 0.18, 0.04, 0.08, 2.6, 0.85);
            mix_harmonic_note(&mut out, sample_rate, 60.0, 150.0, 784.0, 784.0, 0.18, 0.04, 0.08, 2.8, 1.0);
        }
        // Subtle single marimba-like ping (659 Hz, 90 ms) with fast-decaying 4th harmonic
        AlertCue::Summary => {
            let rate = sample_rate as f32;
            let denom = count.saturating_sub(1).max(1) as f32;
            let tau = 2.0 * std::f32::consts::PI;
            let mut phase = 0.0f32;
            for (i, slot) in out.iter_mut().enumerate() {
                let u = i as f32 / denom;
                phase += tau * 659.0 / rate;
                let env = smooth_note_env(u, 0.06, 4.2);
                let wood_overtone = 0.16 * (-9.0 * u).exp() * (4.0 * phase).sin();
                *slot = (phase.sin() + wood_overtone) * env;
            }
        }
        // Gentle low double-tap (330 Hz -> 262 Hz, 120 ms)
        AlertCue::Error => {
            mix_harmonic_note(&mut out, sample_rate, 0.0, 52.0, 330.0, 326.0, 0.20, 0.0, 0.14, 2.4, 0.95);
            mix_harmonic_note(&mut out, sample_rate, 64.0, 120.0, 262.0, 258.0, 0.20, 0.0, 0.14, 2.6, 1.0);
        }
    }

    // Apply a global 3 ms raised-cosine edge taper and normalize peak to 0.92 so
    // every cue is guaranteed click-free and strictly within [-1.0, 1.0].
    let edge = ((sample_rate as usize) * 3 / 1_000).min(count / 4).max(1);
    let pi = std::f32::consts::PI;
    for i in 0..edge {
        let fade = 0.5 * (1.0 - (pi * (i as f32 / edge as f32)).cos());
        out[i] *= fade;
        out[count - 1 - i] *= fade;
    }
    out[0] = 0.0;
    out[count - 1] = 0.0;
    let peak = out.iter().copied().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 1e-6 {
        let scale = 0.92 / peak;
        for s in &mut out {
            *s = (*s * scale).clamp(-1.0, 1.0);
        }
    }
    out
}

/// Stage 1 (Synth thread): pops queued lines, synthesizes WAV via Kokoro,
/// decodes PCM, and pushes [`ReadyAudio`] into the bounded channel while Stage 2
/// plays the previous sentence concurrently.
fn run_synth(
    inner: Arc<Inner>,
    engine: Arc<Engine>,
    busy: Arc<AtomicBool>,
    ready_tx: mpsc::SyncSender<ReadyAudio>,
) {
    while let Some((queued, permit)) = next(&inner, &busy) {
        if queued.clear_gen != inner.clear_gen.load(Ordering::SeqCst) {
            drop(permit);
            continue;
        }
        match synthesize(&engine, &queued.line) {
            Ok((samples, rate)) => {
                if queued.clear_gen != inner.clear_gen.load(Ordering::SeqCst) {
                    drop(permit);
                    continue;
                }
                let mut ready = ReadyAudio {
                    line: queued.line,
                    agent: queued.agent,
                    samples,
                    rate,
                    clear_gen: queued.clear_gen,
                    _permit: permit,
                };
                loop {
                    if lock(&inner.queue).stop
                        || ready.clear_gen != inner.clear_gen.load(Ordering::SeqCst)
                    {
                        break;
                    }
                    match ready_tx.try_send(ready) {
                        Ok(()) => break,
                        Err(TrySendError::Full(item)) => {
                            ready = item;
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                }
            }
            Err(_) => {
                eprintln!("[mini] talk back: a line was not spoken");
                drop(permit);
            }
        }
    }
}

/// Stage 2 (Playback thread): drains [`ReadyAudio`] from the bounded channel,
/// respects the dictation `busy` flag and `clear()` generation, plays audio via
/// `sink`, and fires `on_caption` / `on_played`.
fn run_playback(
    inner: Arc<Inner>,
    sink: Arc<dyn AudioSink>,
    busy: Arc<AtomicBool>,
    ready_rx: mpsc::Receiver<ReadyAudio>,
) {
    loop {
        let ready = match ready_rx.recv_timeout(TAKE_POLL) {
            Ok(item) => item,
            Err(RecvTimeoutError::Timeout) => {
                if lock(&inner.queue).stop {
                    break;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };

        if ready.clear_gen != inner.clear_gen.load(Ordering::SeqCst) {
            continue;
        }

        // A take that started while the line was made goes first.
        let mut cancelled = false;
        while busy.load(Ordering::SeqCst) {
            if lock(&inner.queue).stop
                || ready.clear_gen != inner.clear_gen.load(Ordering::SeqCst)
            {
                cancelled = true;
                break;
            }
            thread::sleep(TAKE_POLL);
        }
        let expected_gen = ready.clear_gen;
        let is_cancelled = || {
            inner.stopped.load(Ordering::SeqCst)
                || inner.clear_gen.load(Ordering::SeqCst) != expected_gen
        };
        if cancelled || is_cancelled() {
            continue;
        }

        let duration_ms = ready.samples.len() as u64 * 1_000 / u64::from(ready.rate);
        let observer = ready.agent.zip(lock(&inner.on_caption).clone());
        let caption_started = AtomicBool::new(false);
        let played = sink.play_cancellable(
            &ready.samples,
            ready.rate,
            ready.line.volume,
            &|| {
                if is_cancelled() {
                    return;
                }
                caption_started.store(true, Ordering::SeqCst);
                if let Some(((generation, kind), callback)) = &observer {
                    callback(
                        Caption::Playing { text: &ready.line.text, duration_ms, kind: *kind },
                        *generation,
                    );
                }
            },
            &is_cancelled,
        );
        let was_cancelled = matches!(played, Ok(PlayOutcome::Cancelled)) || is_cancelled();
        match played {
            Ok(PlayOutcome::Completed) if !was_cancelled => {
                if let Some(((generation, _), callback)) = observer {
                    callback(Caption::Finished { played: true }, generation);
                }
                let callback = lock(&inner.on_played).clone();
                if let (Some((generation, _)), Some(callback)) = (ready.agent, callback) {
                    callback(ready.line, duration_ms, generation);
                }
            }
            Ok(PlayOutcome::Cancelled) | Ok(PlayOutcome::Completed) => {
                // Cancelled before opening or mid-playback: never fire completion
                // (`on_played`). Only emit `Caption::Finished { played: false }` if
                // `Caption::Playing` was already shown so the bar dismisses cleanly.
                if caption_started.load(Ordering::SeqCst) {
                    if let Some(((generation, _), callback)) = observer {
                        callback(Caption::Finished { played: false }, generation);
                    }
                }
            }
            Err(_) => {
                if let Some(((generation, _), callback)) = observer {
                    callback(Caption::Finished { played: false }, generation);
                }
                eprintln!("[mini] talk back: a line was not spoken");
            }
        }
    }
}

/// The oldest line once no take is running; `None` once stopped.
fn next(inner: &Arc<Inner>, busy: &AtomicBool) -> Option<(QueuedLine, PipelinePermit)> {
    let mut queue = lock(&inner.queue);
    loop {
        if queue.stop {
            return None;
        }
        if !busy.load(Ordering::SeqCst) && !queue.lines.is_empty() {
            // Acquire the pipeline permit BEFORE popping so `is_speaking()`
            // never observes a false-negative gap during handoff.
            let permit = PipelinePermit::acquire(inner);
            if let Some(line) = queue.lines.pop_front() {
                return Some((line, permit));
            }
        }
        queue = inner.wake.wait_timeout(queue, TAKE_POLL).unwrap_or_else(PoisonError::into_inner).0;
    }
}

fn synthesize(engine: &Engine, line: &Line) -> Result<(Vec<f32>, u32), String> {
    let reply = engine
        .request(json!({
            "action": "tts",
            "modelDir": line.model_dir.to_string_lossy(),
            "voice": line.voice,
            "text": line.text,
        }))
        .map_err(|error| error.code().to_string())?;
    let wav = reply["wavBase64"].as_str().ok_or("the worker sent no audio")?;
    let wav = automater_std::base64::decode_standard(wav).map_err(|_| "the audio is not base64")?;
    let (samples, rate) = decode_wav(&wav)?;
    if samples.is_empty() {
        return Err("the worker sent empty audio".into());
    }
    Ok((samples, rate))
}

/// A PCM16 WAV as mono samples (channels averaged) and its sample rate.
pub(crate) fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, u32), &'static str> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("the audio is not a WAV");
    }
    let (mut format, mut data) = (None, None);
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]]) as usize;
        let body = &bytes[at + 8..(at + 8).saturating_add(size).min(bytes.len())];
        match &bytes[at..at + 4] {
            b"fmt " => format = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at = at.saturating_add(8).saturating_add(size).saturating_add(size & 1);
    }
    let (Some(format), Some(data)) = (format.filter(|format| format.len() >= 16), data) else {
        return Err("the WAV has no format or data");
    };
    let word = |at: usize| u16::from_le_bytes([format[at], format[at + 1]]);
    let (tag, channels, bits) = (word(0), word(2) as usize, word(14));
    let rate = u32::from_le_bytes([format[4], format[5], format[6], format[7]]);
    if tag != 1 || bits != 16 || channels == 0 || rate == 0 {
        return Err("the WAV is not 16-bit PCM");
    }
    let samples = data
        .chunks_exact(2 * channels)
        .map(|frame| {
            let sum: f32 = frame.chunks_exact(2).map(|pcm| f32::from(i16::from_le_bytes([pcm[0], pcm[1]])) / 32_768.0).sum();
            sum / channels as f32
        })
        .collect();
    Ok((samples, rate))
}

/// Linear interpolation from `from` Hz to `to` Hz.
pub(crate) fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 || to == 0 {
        return samples.to_vec();
    }
    let length = (samples.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    let last = samples.len() - 1;
    (0..length)
        .map(|index| {
            let position = index as f64 * step;
            let (whole, part) = (position as usize, position.fract() as f32);
            let (a, b) = (samples[whole.min(last)], samples[(whole + 1).min(last)]);
            a + (b - a) * part
        })
        .collect()
}

/// Generation counter bumped by [`CpalSink::cancel`] to silence active output immediately.
static AUDIO_STOP_GEN: AtomicU64 = AtomicU64::new(0);

/// The default output device through Automater's first-party native audio engine
/// (WASAPI on Windows, CoreAudio on macOS, ALSA on Linux).
pub struct CpalSink;

impl AudioSink for CpalSink {
    fn cancel(&self) {
        AUDIO_STOP_GEN.fetch_add(1, Ordering::SeqCst);
    }

    fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String> {
        self.play_cancellable(samples, sample_rate, volume, started, &|| false)
            .map(|_| ())
    }

    fn play_cancellable(
        &self,
        samples: &[f32],
        sample_rate: u32,
        volume: f32,
        started: &dyn Fn(),
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<PlayOutcome, String> {
        let stop_gen = AUDIO_STOP_GEN.load(Ordering::SeqCst);
        if is_cancelled() {
            return Ok(PlayOutcome::Cancelled);
        }
        if sample_rate == 0 {
            return Err("invalid output sample rate".into());
        }
        if samples.is_empty() {
            return Err("no output samples".into());
        }
        let volume = volume.clamp(0.0, 1.0);
        let source = samples.to_vec();
        let playback = Arc::new(Playback {
            started: Instant::now(),
            ends_us: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        });
        let cb_state = Arc::clone(&playback);
        let err_state = Arc::clone(&playback);
        // Re-check generation-based cancellation immediately before opening the OS device.
        if is_cancelled() || AUDIO_STOP_GEN.load(Ordering::SeqCst) != stop_gen {
            return Ok(PlayOutcome::Cancelled);
        }
        let (mut stream, _cfg) = open_output_stream_with_config(
            None,
            true,
            Some(sample_rate),
            Some(1),
            move |cfg| {
                let rate = cfg.sample_rate.max(1);
                let channels = usize::from(cfg.channels.max(1));
                let prepared: Vec<f32> = resample(&source, sample_rate, rate)
                    .into_iter()
                    .map(|sample| {
                        let scaled = sample * volume;
                        if scaled.is_finite() {
                            scaled.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        }
                    })
                    .collect();
                if prepared.is_empty() {
                    cb_state.ends_us.store(1, Ordering::Release);
                }
                let mut cursor = 0usize;
                move |data: &mut [f32]| {
                    let before = cursor;
                    for frame in data.chunks_mut(channels) {
                        let value = prepared.get(cursor).copied().unwrap_or(0.0);
                        frame.fill(value);
                        cursor += usize::from(cursor < prepared.len());
                    }
                    if before < prepared.len() && cursor == prepared.len() {
                        // Cover typical shared-mode OS buffer tail (WASAPI / CoreAudio / ALSA).
                        let lead = Duration::from_millis(120);
                        let audio = Duration::from_secs_f64((cursor - before) as f64 / f64::from(rate));
                        let end = cb_state.started.elapsed() + lead + audio;
                        let end_us = end.as_micros().min(u128::from(u64::MAX)) as u64;
                        cb_state.ends_us.store(end_us.max(1), Ordering::Release);
                    }
                }
            },
            move |_| err_state.failed.store(true, Ordering::Release),
        )
        .map_err(|error| format!("output stream: {error}"))?;

        if is_cancelled() || AUDIO_STOP_GEN.load(Ordering::SeqCst) != stop_gen {
            stream.stop();
            return Ok(PlayOutcome::Cancelled);
        }
        started();
        let length = Duration::from_secs_f64(samples.len() as f64 / f64::from(sample_rate.max(1)));
        let deadline = Instant::now() + length + Duration::from_secs(3);
        let result = loop {
            if is_cancelled() || AUDIO_STOP_GEN.load(Ordering::SeqCst) != stop_gen {
                break Ok(PlayOutcome::Cancelled);
            }
            if playback.failed.load(Ordering::Acquire) || Instant::now() >= deadline {
                break Err("output did not finish".into());
            }
            let ends_us = playback.ends_us.load(Ordering::Acquire);
            if ends_us > 0 && playback.started.elapsed() >= Duration::from_micros(ends_us) {
                break Ok(PlayOutcome::Completed);
            }
            thread::sleep(Duration::from_millis(8));
        };
        stream.stop();
        result
    }
}

struct Playback {
    started: Instant,
    /// Microseconds from `started` to the estimated end on the output device.
    /// Zero until the callback that sends the final sample.
    ends_us: AtomicU64,
    failed: AtomicBool,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        engine::tests::fake_engine,
        engine::{IDLE_STOP, REPLY_TIMEOUT},
        paths::tests::Scratch,
    };
    use serde_json::Value;
    use std::fs;

    /// Records what it would play; never opens a device.
    #[derive(Default)]
    pub(crate) struct FakeSink {
        pub played: Mutex<Vec<(usize, u32, f32)>>,
    }

    impl FakeSink {
        pub(crate) fn played(&self) -> Vec<(usize, u32, f32)> {
            lock(&self.played).clone()
        }

        pub(crate) fn wait_for(&self, count: usize) -> Vec<(usize, u32, f32)> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let played = self.played();
                if played.len() >= count {
                    return played;
                }
                assert!(Instant::now() < deadline, "only {} of {count} lines played", played.len());
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl AudioSink for FakeSink {
        fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String> {
            started();
            lock(&self.played).push((samples.len(), sample_rate, volume));
            Ok(())
        }
    }

    struct Rig {
        _scratch: Scratch,
        log: PathBuf,
        speech: Speech,
        sink: Arc<FakeSink>,
        busy: Arc<AtomicBool>,
    }

    impl Rig {
        fn new(label: &str, env: &[(&str, &str)]) -> Self {
            let scratch = Scratch::new(label);
            let log = scratch.0.join("engine.jsonl");
            let mut worker_env = vec![("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))];
            worker_env.extend_from_slice(env);
            let engine = Arc::new(fake_engine(&worker_env, IDLE_STOP, REPLY_TIMEOUT));
            let (sink, busy) = (Arc::new(FakeSink::default()), Arc::new(AtomicBool::new(false)));
            let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, Arc::clone(&busy));
            Self { _scratch: scratch, log, speech, sink, busy }
        }

        fn requests(&self) -> Vec<Value> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).expect("log line"))
                .collect()
        }
    }

    /// The fake worker answers 100 samples a character at 24 kHz.
    fn line(text: &str, volume: f32) -> Line {
        Line { text: text.into(), voice: "bf_emma".into(), volume, model_dir: PathBuf::from("/models/kokoro-multi-lang-v1_0") }
    }

    #[test]
    fn lines_play_in_order_through_the_worker() {
        let rig = Rig::new("speech-order", &[]);
        rig.speech.say(line("one", 1.0));
        rig.speech.say(line("three", 0.5));
        rig.speech.say(line("seventeen", 0.0));
        assert_eq!(rig.sink.wait_for(3), [(300, 24_000, 1.0), (500, 24_000, 0.5), (900, 24_000, 0.0)]);
        let requests = rig.requests();
        assert!(requests.iter().all(|request| request["action"] == "tts"
            && request["voice"] == "bf_emma"
            && request["modelDir"] == "/models/kokoro-multi-lang-v1_0"));
        assert_eq!(requests.len(), 3);
    }

    #[test]
    fn speech_waits_while_a_take_runs_and_starts_after_it() {
        let rig = Rig::new("speech-take", &[("FAKE_VOICE_TTS_MS", "300")]);
        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.say(line("hello", 1.0));
        thread::sleep(Duration::from_millis(400));
        assert!(rig.requests().is_empty(), "the worker is not even asked during a take");
        rig.busy.store(false, Ordering::SeqCst);
        assert_eq!(rig.sink.wait_for(1), [(500, 24_000, 1.0)]);

        // A take that starts while a line is being made: the line waits for it.
        rig.speech.say(line("again", 1.0));
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.requests().len() < 2 {
            assert!(Instant::now() < deadline, "the second line never reached the worker");
            thread::sleep(Duration::from_millis(5));
        }
        rig.busy.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(rig.sink.played().len(), 1, "made, but not played over the take");
        rig.busy.store(false, Ordering::SeqCst);
        assert_eq!(rig.sink.wait_for(2).len(), 2);
    }

    #[test]
    fn a_line_the_worker_cannot_make_is_dropped_and_the_next_one_plays() {
        let rig = Rig::new("speech-fail", &[]);
        let (completion, played) = std::sync::mpsc::channel();
        let (caption, captions) = std::sync::mpsc::channel();
        rig.speech.on_caption(Arc::new(move |event, _| {
            let text = match event {
                Caption::Playing { text, kind: NoticeKind::Message, .. } => text.to_owned(),
                Caption::Finished { played: true } => "finished".to_owned(),
                _ => panic!("unexpected playback event"),
            };
            caption.send(text).expect("caption");
        }));
        rig.speech.on_played(Arc::new(move |line, _, _| completion.send(line.text).expect("completion")));
        rig.speech.say_agent(line("one", 1.0), 0, NoticeKind::Message);
        rig.speech.say_agent(line("[fail] two", 1.0), 0, NoticeKind::Message);
        rig.speech.say_agent(line("three", 1.0), 0, NoticeKind::Message);
        assert_eq!(rig.sink.wait_for(2), [(300, 24_000, 1.0), (500, 24_000, 1.0)]);
        assert_eq!(played.recv_timeout(Duration::from_secs(5)).expect("first line"), "one");
        assert_eq!(played.recv_timeout(Duration::from_secs(5)).expect("next line"), "three");
        assert_eq!(captions.try_iter().collect::<Vec<_>>(), ["one", "finished", "three", "finished"]);
        assert_eq!(rig.sink.played().len(), 2);
        assert_eq!(rig.requests().len(), 3);
    }

    #[test]
    fn only_the_newest_twenty_lines_wait() {
        let rig = Rig::new("speech-cap", &[]);
        rig.busy.store(true, Ordering::SeqCst);
        for length in 1..=25 {
            rig.speech.say(line(&"x".repeat(length), 1.0));
        }
        assert_eq!(rig.speech.queued(), MAX_QUEUED);
        rig.busy.store(false, Ordering::SeqCst);
        let played: Vec<usize> = rig.sink.wait_for(20).into_iter().map(|(samples, _, _)| samples).collect();
        assert_eq!(played, (6..=25).map(|length| length * 100).collect::<Vec<_>>());

        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.say(line("dropped", 1.0));
        rig.speech.clear();
        rig.busy.store(false, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.sink.played().len(), 20, "a cleared line never plays");
    }

    #[test]
    fn a_pcm16_wav_decodes_to_mono_and_anything_else_is_refused() {
        let wav = |channels: u16, bits: u16, frames: &[i16]| {
            let data: Vec<u8> = frames.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
            bytes.extend_from_slice(b"LIST\x03\0\0\0abc\0"); // an odd-sized chunk to skip
            bytes.extend_from_slice(b"fmt \x10\0\0\0\x01\0");
            bytes.extend_from_slice(&channels.to_le_bytes());
            bytes.extend_from_slice(&22_050u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&bits.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&data);
            bytes
        };
        let (mono, rate) = decode_wav(&wav(1, 16, &[0, 16_384, -32_768])).expect("mono");
        assert_eq!((mono, rate), (vec![0.0, 0.5, -1.0], 22_050));
        let (stereo, _) = decode_wav(&wav(2, 16, &[16_384, 0, -16_384, -16_384])).expect("stereo");
        assert_eq!(stereo, [0.25, -0.5]);
        assert!(decode_wav(&wav(1, 8, &[0])).is_err());
        assert!(decode_wav(b"RIFF\0\0\0\0WAVE").is_err());
        assert!(decode_wav(b"not a wav at all").is_err());
        assert!(decode_wav(b"").is_err());
    }

    #[test]
    fn resampling_keeps_the_ends_and_scales_the_length() {
        let up = resample(&[0.0, 1.0, 0.0], 24_000, 48_000);
        assert_eq!(up, [0.0, 0.5, 1.0, 0.5, 0.0, 0.0]);
        assert_eq!(resample(&[0.1, 0.2], 48_000, 48_000), [0.1, 0.2]);
        assert_eq!(resample(&vec![0.0; 24_000], 24_000, 44_100).len(), 44_100);
        assert!(resample(&[], 24_000, 48_000).is_empty());
    }

    struct GatedSink {
        hold_first: AtomicBool,
        first_started: AtomicBool,
        played: Mutex<Vec<(usize, u32, f32)>>,
    }

    impl GatedSink {
        fn new() -> Self {
            Self {
                hold_first: AtomicBool::new(true),
                first_started: AtomicBool::new(false),
                played: Mutex::new(Vec::new()),
            }
        }
    }

    impl AudioSink for GatedSink {
        fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String> {
            started();
            if !self.first_started.swap(true, Ordering::SeqCst) {
                while self.hold_first.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            lock(&self.played).push((samples.len(), sample_rate, volume));
            Ok(())
        }
    }

    #[test]
    fn pipeline_synthesizes_sentence_two_while_sentence_one_is_playing() {
        let scratch = Scratch::new("speech-pipeline-overlap");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let sink = Arc::new(GatedSink::new());
        let busy = Arc::new(AtomicBool::new(false));
        let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, busy);

        speech.say(line("first", 1.0));
        speech.say(line("second", 1.0));

        // Wait until Stage 2 is actively inside `play` for sentence 1.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.first_started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "sentence 1 never started playing");
            thread::sleep(Duration::from_millis(5));
        }

        // While sentence 1 is STILL blocked inside `play`, Stage 1 MUST have
        // already sent sentence 2 to the TTS worker!
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = fs::read_to_string(&log).unwrap_or_default().lines().count();
            if count >= 2 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Stage 1 did not pre-synthesize sentence 2 while sentence 1 was playing (requests={count})"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(speech.is_speaking());

        // Release sentence 1; both sentences finish in exact order.
        sink.hold_first.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock(&sink.played).len() < 2 {
            assert!(Instant::now() < deadline, "expected both sentences to finish");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(lock(&sink.played).clone(), [(500, 24_000, 1.0), (600, 24_000, 1.0)]);

        let deadline = Instant::now() + Duration::from_secs(2);
        while speech.is_speaking() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!speech.is_speaking());
    }

    #[test]
    fn clear_invalidates_buffered_ready_sentences_in_pipeline() {
        let scratch = Scratch::new("speech-pipeline-clear");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let sink = Arc::new(GatedSink::new());
        let busy = Arc::new(AtomicBool::new(false));
        let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, busy);

        speech.say(line("one", 1.0));
        speech.say(line("two", 1.0));
        speech.say(line("three", 1.0));

        // Wait until Stage 2 is holding sentence 1 and Stage 1 has already
        // synthesized sentences 2 & 3 into `sync_channel(2)`.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.first_started.load(Ordering::SeqCst)
            || fs::read_to_string(&log).unwrap_or_default().lines().count() < 3
        {
            assert!(Instant::now() < deadline, "pipeline never buffered sentences 2 & 3");
            thread::sleep(Duration::from_millis(5));
        }

        speech.clear();
        sink.hold_first.store(false, Ordering::SeqCst);

        // Sentence 1 completes, buffered sentences 2 & 3 are dropped cleanly.
        let deadline = Instant::now() + Duration::from_secs(5);
        while speech.is_speaking() {
            assert!(Instant::now() < deadline, "is_speaking stayed true after clear");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(120));
        assert_eq!(lock(&sink.played).clone(), [(300, 24_000, 1.0)]);
    }

    #[test]
    fn ack_cue_plays_soft_40ms_blip_when_idle_and_skips_when_busy_or_speaking() {
        let samples = ack_cue_samples(ACK_CUE_RATE);
        assert_eq!(samples.len(), (ACK_CUE_RATE as usize * ACK_CUE_MS) / 1_000);
        assert!(samples[0].abs() < 1e-5, "envelope starts cleanly at zero");
        assert!(samples[samples.len() - 1].abs() < 1e-5, "envelope ends cleanly at zero");
        assert!(samples.iter().copied().fold(0.0f32, |m, s| m.max(s.abs())) > 0.5);

        let rig = Rig::new("speech-ack-cue", &[]);
        // Busy dictation skips the cue.
        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.play_ack_cue();
        thread::sleep(Duration::from_millis(80));
        assert!(rig.sink.played().is_empty());

        // Idle plays the 40 ms low-volume cue on a background thread.
        rig.busy.store(false, Ordering::SeqCst);
        rig.speech.play_ack_cue();
        let played = rig.sink.wait_for(1);
        assert_eq!(played, [(960, 24_000, ACK_CUE_VOLUME)]);
    }

    #[test]
    fn alert_cue_samples_cover_all_six_cues_with_exact_length_finite_bounded_click_free_pcm() {
        let all = [
            (AlertCue::DictationStart, 55usize),
            (AlertCue::DictationStop, 55),
            (AlertCue::NeedsYou, 140),
            (AlertCue::TaskDone, 150),
            (AlertCue::Summary, 90),
            (AlertCue::Error, 120),
        ];
        for (cue, expected_ms) in all {
            assert_eq!(cue.duration_ms(), expected_ms, "{cue:?}");
            assert!(
                (0.09..=0.13).contains(&cue.volume()),
                "{cue:?} volume {} outside gentle 0.09..=0.13 range",
                cue.volume()
            );
            let samples = alert_cue_samples(cue, ALERT_CUE_RATE);
            let expected_len = (ALERT_CUE_RATE as usize * expected_ms) / 1_000;
            assert_eq!(samples.len(), expected_len, "{cue:?} sample count");
            assert!(!samples.is_empty(), "{cue:?} non-empty");
            assert!(samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0), "{cue:?} finite & bounded");
            let peak = samples.iter().copied().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.5 && peak <= 0.95, "{cue:?} peak {peak}");
            assert!(samples[0].abs() < 1e-5, "{cue:?} starts at zero (no click)");
            assert!(samples[samples.len() - 1].abs() < 1e-5, "{cue:?} ends at zero (no click)");
            assert!(alert_cue_samples(cue, 0).is_empty(), "{cue:?} zero sample rate safe");
        }
    }

    #[test]
    fn play_alert_cue_plays_all_cues_respects_busy_and_is_safe_with_no_sink() {
        let rig = Rig::new("speech-alert-cues", &[]);
        // Busy dictation skips background alerts (Summary, NeedsYou, TaskDone)
        // while allowing DictationStart, DictationStop, and Error.
        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.play_alert_cue(AlertCue::Summary);
        rig.speech.play_alert_cue(AlertCue::NeedsYou);
        rig.speech.play_alert_cue(AlertCue::TaskDone);
        thread::sleep(Duration::from_millis(80));
        assert!(rig.sink.played().is_empty(), "background cues stay silent while dictating");

        rig.speech.play_alert_cue(AlertCue::DictationStart);
        let played = rig.sink.wait_for(1);
        assert_eq!(played, [(1_320, ALERT_CUE_RATE, AlertCue::DictationStart.volume())]);

        rig.busy.store(false, Ordering::SeqCst);
        rig.speech.play_alert_cue(AlertCue::Summary);
        let played = rig.sink.wait_for(2);
        assert_eq!(played[1], (2_160, ALERT_CUE_RATE, AlertCue::Summary.volume()));

        // NoSink safety: playing every cue never panics or blocks.
        let no_sink_engine = Arc::new(Engine::start(crate::engine::EngineConfig {
            locate: Box::new(|| None),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        }));
        let no_sink_speech = Speech::start(no_sink_engine, Arc::new(NoSink), Arc::new(AtomicBool::new(false)));
        for cue in [
            AlertCue::DictationStart,
            AlertCue::DictationStop,
            AlertCue::NeedsYou,
            AlertCue::TaskDone,
            AlertCue::Summary,
            AlertCue::Error,
        ] {
            no_sink_speech.play_alert_cue(cue);
        }
        thread::sleep(Duration::from_millis(60));
    }

    struct CancelingSink {
        started: AtomicBool,
        cancelled: AtomicBool,
        finished: AtomicBool,
        play_calls: AtomicUsize,
    }

    impl CancelingSink {
        fn new() -> Self {
            Self {
                started: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
                finished: AtomicBool::new(false),
                play_calls: AtomicUsize::new(0),
            }
        }
    }

    impl AudioSink for CancelingSink {
        fn cancel(&self) {
            self.cancelled.store(true, Ordering::SeqCst);
        }

        fn play(
            &self,
            _samples: &[f32],
            _sample_rate: u32,
            _volume: f32,
            started: &dyn Fn(),
        ) -> Result<(), String> {
            self.play_calls.fetch_add(1, Ordering::SeqCst);
            started();
            self.started.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.cancelled.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            self.finished.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn dropping_speech_cancels_in_flight_playback_and_stops_queued_lines() {
        let scratch = Scratch::new("speech-drop-cancel");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let sink = Arc::new(CancelingSink::new());
        let busy = Arc::new(AtomicBool::new(false));
        let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, busy);

        speech.say(line("first", 1.0));
        speech.say(line("second", 1.0));

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "first line never started playing");
            thread::sleep(Duration::from_millis(5));
        }

        let dropped_at = Instant::now();
        drop(speech);
        assert!(
            sink.cancelled.load(Ordering::SeqCst),
            "Speech::drop must cancel active audio playback immediately"
        );

        let finish_deadline = Instant::now() + Duration::from_secs(2);
        while !sink.finished.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < finish_deadline,
                "in-flight playback did not unblock after Speech::drop"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            dropped_at.elapsed() < Duration::from_secs(1),
            "cancelled playback should finish promptly, took {:?}",
            dropped_at.elapsed()
        );
        thread::sleep(Duration::from_millis(120));
        assert_eq!(
            sink.play_calls.load(Ordering::SeqCst),
            1,
            "queued lines must never play after Speech::drop"
        );
    }

    struct PreOpenRaceSink {
        entered: AtomicBool,
        proceed: AtomicBool,
        exited: AtomicBool,
        device_opened: AtomicUsize,
    }

    impl PreOpenRaceSink {
        fn new() -> Self {
            Self {
                entered: AtomicBool::new(false),
                proceed: AtomicBool::new(false),
                exited: AtomicBool::new(false),
                device_opened: AtomicUsize::new(0),
            }
        }
    }

    impl AudioSink for PreOpenRaceSink {
        fn play(
            &self,
            _samples: &[f32],
            _sample_rate: u32,
            _volume: f32,
            started: &dyn Fn(),
        ) -> Result<(), String> {
            self.device_opened.fetch_add(1, Ordering::SeqCst);
            started();
            Ok(())
        }

        fn play_cancellable(
            &self,
            _samples: &[f32],
            _sample_rate: u32,
            _volume: f32,
            started: &dyn Fn(),
            is_cancelled: &dyn Fn() -> bool,
        ) -> Result<PlayOutcome, String> {
            // Simulate the narrow race window after worker dequeue and BEFORE opening
            // the audio output device.
            self.entered.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.proceed.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if is_cancelled() {
                self.exited.store(true, Ordering::SeqCst);
                return Ok(PlayOutcome::Cancelled);
            }
            self.device_opened.fetch_add(1, Ordering::SeqCst);
            started();
            self.exited.store(true, Ordering::SeqCst);
            Ok(PlayOutcome::Completed)
        }
    }

    #[test]
    fn pre_open_cancellation_skips_device_open_and_completion_callbacks() {
        // Direct CpalSink pre-open cancellation must return Cancelled without touching audio hardware.
        let started_flag = AtomicBool::new(false);
        let outcome = CpalSink.play_cancellable(
            &[0.25; 240],
            24_000,
            1.0,
            &|| started_flag.store(true, Ordering::SeqCst),
            &|| true,
        );
        assert_eq!(outcome, Ok(PlayOutcome::Cancelled));
        assert!(!started_flag.load(Ordering::SeqCst));

        // Full pipeline test: clear() arrives after worker dequeue, right before device open.
        let scratch = Scratch::new("speech-pre-open-cancel");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let sink = Arc::new(PreOpenRaceSink::new());
        let busy = Arc::new(AtomicBool::new(false));
        let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, busy);

        let captions = Arc::new(Mutex::new(Vec::<String>::new()));
        let captions_cb = Arc::clone(&captions);
        speech.on_caption(Arc::new(move |event, _| {
            let label = match event {
                Caption::Playing { .. } => "playing",
                Caption::Finished { played: true } => "finished:played",
                Caption::Finished { played: false } => "finished:cancelled",
            };
            lock(&captions_cb).push(label.to_string());
        }));
        let completed = Arc::new(Mutex::new(Vec::<String>::new()));
        let completed_cb = Arc::clone(&completed);
        speech.on_played(Arc::new(move |line, _, _| {
            lock(&completed_cb).push(line.text);
        }));

        speech.say_agent(line("do not play", 1.0), 7, NoticeKind::Message);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.entered.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "playback thread never reached pre-open window");
            thread::sleep(Duration::from_millis(5));
        }

        // Cancel right in the pre-open race window, then let the worker proceed.
        speech.clear();
        sink.proceed.store(true, Ordering::SeqCst);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.exited.load(Ordering::SeqCst) || speech.is_speaking() {
            assert!(Instant::now() < deadline, "playback thread did not exit after pre-open cancel");
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            sink.device_opened.load(Ordering::SeqCst),
            0,
            "pre-open cancellation must never open the audio output device"
        );
        assert!(
            lock(&captions).is_empty(),
            "pre-open cancellation must not emit caption events, got {:?}",
            *lock(&captions)
        );
        assert!(
            lock(&completed).is_empty(),
            "pre-open cancellation must never invoke on_played completion callback"
        );
    }

    #[test]
    fn mid_playback_cancellation_suppresses_on_played_and_marks_caption_not_played() {
        let scratch = Scratch::new("speech-mid-cancel");
        let log = scratch.0.join("engine.jsonl");
        let engine = Arc::new(fake_engine(
            &[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))],
            IDLE_STOP,
            REPLY_TIMEOUT,
        ));
        let sink = Arc::new(CancelingSink::new());
        let busy = Arc::new(AtomicBool::new(false));
        let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, busy);

        let captions = Arc::new(Mutex::new(Vec::<String>::new()));
        let captions_cb = Arc::clone(&captions);
        speech.on_caption(Arc::new(move |event, _| {
            let label = match event {
                Caption::Playing { .. } => "playing",
                Caption::Finished { played: true } => "finished:played",
                Caption::Finished { played: false } => "finished:cancelled",
            };
            lock(&captions_cb).push(label.to_string());
        }));
        let completed = Arc::new(Mutex::new(Vec::<String>::new()));
        let completed_cb = Arc::clone(&completed);
        speech.on_played(Arc::new(move |line, _, _| {
            lock(&completed_cb).push(line.text);
        }));

        speech.say_agent(line("interrupt me", 1.0), 9, NoticeKind::Message);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.started.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "line never started playing");
            thread::sleep(Duration::from_millis(5));
        }

        speech.clear();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sink.finished.load(Ordering::SeqCst) || speech.is_speaking() {
            assert!(Instant::now() < deadline, "cancelled playback did not unwind");
            thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            lock(&captions).as_slice(),
            ["playing", "finished:cancelled"],
            "mid-playback cancel must dismiss caption with played: false"
        );
        assert!(
            lock(&completed).is_empty(),
            "cancelled playback must never invoke on_played completion callback"
        );
    }
}
