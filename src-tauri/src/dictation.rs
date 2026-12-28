// SPDX-License-Identifier: MPL-2.0
//! A take: the mic control or the hotkey starts it, live words stream in
//! while the user speaks, Stop transcribes the whole take into history (a
//! hotkey take on Windows pastes it where the user was typing first), Cancel
//! throws it away. A take is never lost to a failed final pass: it is tried
//! twice, then the live words become the take (kept, never pasted).
//!
//! The seat follows Lite's in-app take: a take claims the free
//! `dictation-owner.lock` for its own duration (heartbeating while it runs),
//! refuses when a live app holds it, and gives it back when it ends, fails or
//! is cancelled, unless the armed hotkey holds it ([`TakeSetup::seat_held`]).
//!
//! The command thread only checks, claims and spawns. The take thread owns
//! the open microphone and talks to the engine; the window learns what
//! happened through `notify`, at most ten times a second while the live words
//! change and once a second for the clock.
//!
//! While the hotkey is armed, [`Warmup`] loads both models before the press.

use crate::{
    calibration::{Calibration, ChoiceKey},
    capture::{pcm16_base64, AudioSource, STT_SAMPLE_RATE},
    activity::ActivityStore,
    engine::{Engine, EngineError, Reply},
    format_lens,
    paste,
    settings::{EngineProvider, VoiceLens},
    state::{DictationPhase, Mic, Take},
};
use automater_dictation::owner_lock::{DictationOwner, OwnerSeat, SharedPaths};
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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The take thread's beat: Lite's capture drain interval.
const TICK: Duration = Duration::from_millis(100);
/// Live words are sent in Lite's 320 ms `stream-audio` chunks...
const STREAM_CHUNK_SAMPLES: usize = 5_120;
/// ...coalesced to at most 2 s when the engine falls behind.
const STREAM_PENDING_CAP: usize = 32_000;
/// Lite's 90 s capture cap: a take that reaches it stops by itself.
const MAX_TAKE_SAMPLES: usize = 90 * STT_SAMPLE_RATE as usize;
/// How many recent partials agree before their common prefix is final.
const LCP_WINDOW: usize = 3;
/// Opening a microphone normally takes well under a second.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
const MIN_EMIT_GAP: Duration = Duration::from_millis(100);
const CLOCK_EMIT_GAP: Duration = Duration::from_secs(1);
/// How long Stop waits for the live session's full text. The final pass
/// queues behind `stream-stop` anyway, so the wait costs the take no time.
const STREAM_STOP_WAIT: Duration = Duration::from_secs(2);
/// How long a pre-warm refused for memory waits before it tries again.
pub const PREWARM_RETRY: Duration = Duration::from_secs(60);

/// Pure local timings for the most recent completed dictation take (zero telemetry).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeLatency {
    pub mic_open_ms: u64,
    pub first_partial_ms: Option<u64>,
    pub transcribe_ms: u64,
    pub paste_ms: u64,
    pub total_ms: u64,
    pub cold_model: bool,
    pub hint: Option<String>,
}

/// Pure helper constructing [`TakeLatency`] with deterministic warm-up / fallback hints.
pub fn build_take_latency(
    mic_open_ms: u64,
    first_partial_ms: Option<u64>,
    transcribe_ms: u64,
    paste_ms: u64,
    total_ms: u64,
    paste_fell_back: bool,
    cpu_fallback: bool,
) -> TakeLatency {
    let cold_model = transcribe_ms >= 2_500;
    let hint = if cold_model {
        Some("Cold speech model warm-up".to_string())
    } else if paste_fell_back {
        Some("Paste fell back to clipboard".to_string())
    } else if cpu_fallback {
        Some("CPU fallback active".to_string())
    } else {
        None
    };
    TakeLatency {
        mic_open_ms,
        first_partial_ms,
        transcribe_ms,
        paste_ms,
        total_ms,
        cold_model,
        hint,
    }
}

/// The dictation part of `MiniState`.
#[derive(Clone, Debug, PartialEq)]
pub struct TakeView {
    pub phase: DictationPhase,
    pub live_text: String,
    pub live_tentative: String,
    pub elapsed_ms: u64,
    pub last_result: Option<Take>,
    pub last_latency: Option<TakeLatency>,
    /// The take's problem as a code: why it failed (`Error`), that the final
    /// pass could not load yet (`Listening`, `Transcribing`), or why the live
    /// words were kept instead of the final text (`Result`).
    pub error_message: Option<String>,
    /// The running take will paste where the user was typing.
    pub will_paste: bool,
}

impl Default for TakeView {
    fn default() -> Self {
        Self {
            phase: DictationPhase::Idle,
            live_text: String::new(),
            live_tentative: String::new(),
            will_paste: false,
            elapsed_ms: 0,
            last_result: None,
            last_latency: None,
            error_message: None,
        }
    }
}

/// Tells the window the state changed (the host emits `mini://state`).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// What started a take. Hotkey takes paste to the window in front at the press;
/// Pill takes paste back into the cached external window when clicked from the
/// floating bar; Window and Pad takes never paste externally.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    Window,
    Pad,
    Pill { target: paste::Target },
    Hotkey { target: Option<paste::Target> },
}

impl Origin {
    pub fn pastes(self) -> bool {
        match self {
            Self::Window | Self::Pad => false,
            Self::Pill { .. } => true,
            Self::Hotkey { target } => cfg!(windows) || target.is_some(),
        }
    }
}

/// Callback invoked by the host when a take is routed to Catch Pad.
pub type PadAppend = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Optional subtle alert chime callback fired on dictation start, stop, and error.
pub type OnAlertCue = Arc<dyn Fn(crate::speech::AlertCue) + Send + Sync>;

/// Optional smart voice router invoked after STT + formatting and before external paste.
/// Returning `true` claims the spoken text for Wingsuit and suppresses paste/history save.
pub type OnWingsuitRoute = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Pure rule: skip correction learning when a spoken snippet expanded or a
/// non-`Raw` Format Lens was applied, since edits may reflect generated content.
pub fn should_learn_corrections(snippet_triggered: Option<&str>, lens: VoiceLens) -> bool {
    snippet_triggered.is_none() && lens == VoiceLens::Raw
}

/// Everything one take needs, gathered by the host when it starts.
pub struct TakeSetup {
    pub engine: Arc<Engine>,
    pub audio: Arc<dyn AudioSource>,
    pub mics: Arc<Mutex<Vec<Mic>>>,
    pub seat: Arc<OwnerSeat>,
    /// Set while the armed hotkey holds the seat: the take leaves it there.
    pub seat_held: Arc<AtomicBool>,
    pub shared: SharedPaths,
    pub activity: Arc<ActivityStore>,
    pub activity_generation: u64,
    pub dictionary: Arc<crate::dictionary::Dictionary>,
    pub correction_session: crate::corrections::Session,
    pub models_dir: PathBuf,
    pub models_ready: bool,
    /// `settings.engineProvider`: `auto` lets the worker choose.
    pub provider: EngineProvider,
    /// `auto`'s choice, saved for a models folder and worker binary.
    pub calibration: Arc<Calibration>,
    /// The models folder and worker binary now: a saved choice holds for these.
    pub choice_key: ChoiceKey,
    /// What the armed hotkey's pre-warm already loaded.
    pub warmup: Arc<Warmup>,
    pub mic_device_id: Option<String>,
    pub voice_lens: VoiceLens,
    pub origin: Origin,
    /// Ephemeral Private Dictation Mode (Incognito) frozen at take start:
    /// skips disk ledger, correction learning, clipboard snippet reads, and Pad writes.
    pub private_mode: bool,
    /// Immutable host-side destination flag frozen at take start: when true,
    /// external paste is completely suppressed and finalized text appends to Pad.
    pub route_to_pad: bool,
    pub on_pad_append: Option<PadAppend>,
    pub on_alert_cue: Option<OnAlertCue>,
    pub on_wingsuit_route: Option<OnWingsuitRoute>,
    pub notify: Notify,
}

impl TakeSetup {
    /// Gives the seat back unless the armed hotkey holds it.
    fn release_seat(&self) {
        if self.seat_held.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = self.seat.release_at(&self.shared) {
            eprintln!("[mini] dictation: the seat could not be released: {error}");
        }
    }
}

/// The pre-warm: while Mini's hotkey is armed and the models are ready, the
/// worker loads both models before the press, so live words show at once
/// instead of queueing behind a model load. The host's 2 s poll and Take over
/// start it ([`crate::state::MiniHost::poll_seat`]); it runs on its own
/// thread, one at a time, and a press during it queues behind it.
pub struct Warmup {
    retry: Duration,
    running: AtomicBool,
    last: Mutex<Option<Prewarmed>>,
}

impl Default for Warmup {
    fn default() -> Self {
        Self::new(PREWARM_RETRY)
    }
}

/// Everything one pre-warm needs, gathered by the host.
pub struct Prewarm {
    pub engine: Arc<Engine>,
    pub models_dir: PathBuf,
    /// `settings.engineProvider`.
    pub provider: EngineProvider,
    pub calibration: Arc<Calibration>,
    pub choice_key: ChoiceKey,
    /// The hotkey's flag: once it is off, the pre-warm stops short.
    pub armed: Arc<AtomicBool>,
    pub gate: TakeGate,
}

/// How the last pre-warm went, on which worker, for which final model and provider.
struct Prewarmed {
    worker: Option<u64>,
    model_dir: String,
    provider: EngineProvider,
    warmth: Warmth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Warmth {
    /// Both models are loaded.
    Warm,
    /// Refused for memory: tried again, quietly, from this instant on.
    LowMemory(Instant),
    /// They did not load: tried again once the worker, the models folder or
    /// the provider changes, or at the next arm.
    Failed,
}

impl Warmup {
    /// `retry`: how long a refusal for memory waits ([`PREWARM_RETRY`]).
    pub fn new(retry: Duration) -> Self {
        Self { retry, running: AtomicBool::new(false), last: Mutex::new(None) }
    }

    /// The pre-warm loaded the final model from `model_dir` with `provider`,
    /// and the live model, on the worker up now (a restart forgets it).
    pub fn is_warm(&self, engine: &Engine, model_dir: &str, provider: EngineProvider) -> bool {
        let worker = engine.worker();
        worker.is_some()
            && lock(&self.last).as_ref().is_some_and(|last| {
                last.warmth == Warmth::Warm
                    && last.worker == worker
                    && last.model_dir == model_dir
                    && last.provider == provider
            })
    }

    /// Nothing armed: the next arm warms again.
    pub fn forget(&self) {
        *lock(&self.last) = None;
    }

    /// Starts a pre-warm unless one is running or the last one still holds
    /// for the worker up now, the final model's folder and the provider.
    pub fn start(self: &Arc<Self>, setup: Prewarm) {
        let final_dir = model_dir(&setup.models_dir, DEFAULT_STT_MODEL_ID);
        let (worker, provider) = (setup.engine.worker(), setup.calibration.provider(setup.provider, &setup.choice_key));
        let holds = lock(&self.last).as_ref().is_some_and(|last| {
            last.worker == worker
                && last.model_dir == final_dir
                && last.provider == provider
                && !matches!(last.warmth, Warmth::LowMemory(at) if Instant::now() >= at)
        });
        if holds || self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let warmup = Arc::clone(self);
        let spawned = thread::Builder::new().name("mini-prewarm".into()).spawn(move || {
            let outcome = prewarm(&setup, &final_dir);
            warmup.record(&setup, final_dir, outcome);
            warmup.running.store(false, Ordering::SeqCst);
        });
        if spawned.is_err() {
            self.running.store(false, Ordering::SeqCst);
        }
    }

    /// Keeps how a pre-warm went. One that stopped short leaves nothing, so
    /// the next look tries again. A refusal for memory logs one line, not
    /// one per retry.
    fn record(&self, setup: &Prewarm, model_dir: String, outcome: Option<Result<(), EngineError>>) {
        let outcome = outcome.filter(|_| setup.armed.load(Ordering::SeqCst));
        let mut last = lock(&self.last);
        let was_low = last.as_ref().is_some_and(|last| matches!(last.warmth, Warmth::LowMemory(_)));
        *last = outcome.map(|result| {
            let warmth = match result {
                Ok(()) => Warmth::Warm,
                Err(error) if error.code() == "memory_low" => {
                    if !was_low {
                        eprintln!(
                            "[mini] engine: low memory, the speech models are not loaded ahead of a press; trying again every {} s",
                            self.retry.as_secs()
                        );
                    }
                    Warmth::LowMemory(Instant::now() + self.retry)
                }
                Err(error) => {
                    eprintln!("[mini] engine: the speech models did not load ahead of a press: {error:?}");
                    Warmth::Failed
                }
            };
            let (worker, provider) = (setup.engine.worker(), setup.calibration.provider(setup.provider, &setup.choice_key));
            Prewarmed { worker, model_dir, provider, warmth }
        });
    }

    /// How the last pre-warm went once none is running; `Some(None)` when it stopped short.
    #[cfg(test)]
    fn settled(&self) -> Option<Option<Warmth>> {
        (!self.running.load(Ordering::SeqCst)).then(|| lock(&self.last).as_ref().map(|last| last.warmth))
    }
}

/// Loads the final model, then the live model. Under `auto` the calibrating
/// warm keeps every provider it benchmarks loaded, so a warm naming its
/// choice follows at once: a warm that names a provider unloads the other
/// copies. `None` when it stopped short: the hotkey disarmed, a take began
/// before the live model was asked for, or the worker restarted meanwhile.
fn prewarm(setup: &Prewarm, final_dir: &str) -> Option<Result<(), EngineError>> {
    let engine = &setup.engine;
    let armed = || setup.armed.load(Ordering::SeqCst);
    let warm = |provider: EngineProvider| {
        let reply = engine.request(json!({ "action": "warm", "modelDir": final_dir, "provider": provider.as_str() }));
        setup.calibration.settle(setup.provider, &setup.choice_key, provider, reply.as_ref());
        reply
    };
    let asked = setup.calibration.provider(setup.provider, &setup.choice_key);
    let mut reply = warm(asked);
    if asked == EngineProvider::Auto && reply.is_ok() {
        let chosen = setup.calibration.provider(setup.provider, &setup.choice_key);
        if chosen == EngineProvider::Auto {
            return Some(Err(EngineError::Refused("auto chose no provider".into())));
        }
        if !armed() {
            return None;
        }
        reply = warm(chosen);
    }
    if let Err(error) = reply {
        return Some(Err(error));
    }
    let warmed_on = engine.worker();
    if !armed() {
        return None;
    }
    // Between takes only: a stream-start replaces the worker's live session.
    let live = model_dir(&setup.models_dir, STREAMING_STT_MODEL_ID);
    let started = setup.gate.between_takes(|| engine.submit(json!({ "action": "stream-start", "modelDir": live })))?;
    match started.recv().unwrap_or(Err(EngineError::Failed)) {
        Ok(result) if result["supported"] == true => {
            if let Some(id) = result["sessionId"].as_str() {
                let _ = engine.request(json!({ "action": "stream-stop", "sessionId": id }));
            }
        }
        Ok(result) => return Some(Err(EngineError::Refused(format!("no live model: {}", result["reason"])))),
        Err(error) => return Some(Err(error)),
    }
    (engine.worker() == warmed_on).then_some(Ok(()))
}

enum Control {
    Stop,
    Cancel,
}

struct ActiveTake {
    sender: mpsc::Sender<Control>,
    cancelled: Arc<AtomicBool>,
}

/// Lets the pre-warm queue a request only between takes.
pub struct TakeGate {
    control: Arc<Mutex<Option<ActiveTake>>>,
    busy: Arc<AtomicBool>,
}

impl TakeGate {
    /// Runs `queue` unless a take is running. No take can start meanwhile, so
    /// what it queues reaches the engine before the next take's requests.
    fn between_takes<T>(&self, queue: impl FnOnce() -> T) -> Option<T> {
        let _control = lock(&self.control);
        (!self.busy.load(Ordering::SeqCst)).then(queue)
    }
}

#[derive(Default)]
pub struct Dictation {
    view: Arc<Mutex<TakeView>>,
    /// A take thread is alive.
    busy: Arc<AtomicBool>,
    /// Held while a take starts, so [`TakeGate`] can keep out of its way.
    control: Arc<Mutex<Option<ActiveTake>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Dictation {
    pub fn view(&self) -> TakeView {
        lock(&self.view).clone()
    }

    /// Updates `last_result` in place ONLY when the current in-memory take matches
    /// `expected_id` (preventing retroactive edits from overwriting a newer take).
    pub fn update_last_result_if_matches(&self, expected_id: Option<&str>, take: Take) -> bool {
        let mut view = lock(&self.view);
        if view.last_result.as_ref().map(|t| t.id.as_str()) == expected_id {
            view.last_result = Some(take);
            true
        } else {
            false
        }
    }

    /// Clears the in-memory last take projection and latency diagnostics (used by activity clear / history purge).
    pub fn clear_last_result(&self) {
        let mut view = lock(&self.view);
        view.last_result = None;
        view.last_latency = None;
        if view.phase == DictationPhase::Result {
            view.phase = DictationPhase::Idle;
            view.error_message = None;
        }
    }

    /// A take thread is alive (it holds the seat until it ends).
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// The flag behind [`Dictation::is_busy`], for talk back to wait on.
    pub fn busy_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.busy)
    }

    /// What the pre-warm needs to keep out of a take's way.
    pub fn gate(&self) -> TakeGate {
        TakeGate { control: Arc::clone(&self.control), busy: Arc::clone(&self.busy) }
    }

    /// Starts a take, or answers why not: `models_missing`, `owner_foreign`,
    /// `mic_unavailable`, `mic_denied`. A take already running is left alone.
    pub fn start(&self, setup: TakeSetup) -> Result<(), String> {
        let mut control = lock(&self.control);
        if self.busy.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !setup.models_ready {
            return Err("models_missing".into());
        }
        // Only standalone and legacy hosts need the shortcut lock for a window take.
        let microphone = automater_wingsuit_core::session::microphone()?;
        if !microphone.shared() {
            match setup.seat.claim_at(&setup.shared, "in-app-take") {
                Ok(DictationOwner::ThisApp) => {}
                Ok(_) => return Err("owner_foreign".into()),
                Err(error) => {
                    eprintln!("[mini] dictation: the seat could not be claimed: {error}");
                    return Err("seat_unavailable".into());
                }
            }
        }
        let (sender, receiver) = mpsc::channel();
        let (opened_sender, opened) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread_cancelled = Arc::clone(&cancelled);
        self.busy.store(true, Ordering::SeqCst);
        let (view, busy) = (Arc::clone(&self.view), Arc::clone(&self.busy));
        let setup = Arc::new(setup);
        let thread_setup = Arc::clone(&setup);
        let spawned = thread::Builder::new()
            .name("mini-take".into())
            .spawn(move || {
                let _mic = microphone;
                run_take(&thread_setup, view, busy, thread_cancelled, receiver, opened_sender)
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
            setup.release_seat();
            return Err("take_failed".into());
        }
        *control = Some(ActiveTake {
            sender,
            cancelled: Arc::clone(&cancelled),
        });
        match opened.recv_timeout(OPEN_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                // The thread gives the seat back when it sees this.
                if let Some(active) = control.as_ref() {
                    active.cancelled.store(true, Ordering::SeqCst);
                    let _ = active.sender.send(Control::Cancel);
                }
                Err("mic_unavailable".into())
            }
        }
    }

    pub fn stop(&self) {
        if let Some(active) = lock(&self.control).as_ref() {
            let _ = active.sender.send(Control::Stop);
        }
    }

    pub fn cancel(&self) {
        if let Some(active) = lock(&self.control).as_ref() {
            // Set atomic cancellation token BEFORE sending Control::Cancel so even
            // a worker already past its capture loop (transcribing/pasting) aborts.
            active.cancelled.store(true, Ordering::SeqCst);
            let _ = active.sender.send(Control::Cancel);
        }
    }

    /// A hotkey press that could not start a take has no command to answer:
    /// the card shows why instead (a running take is left alone).
    pub fn show_refusal(&self, code: &str) {
        if self.busy.load(Ordering::SeqCst) {
            return;
        }
        let mut view = lock(&self.view);
        view.phase = DictationPhase::Error;
        view.error_message = Some(code.to_string());
    }
}

enum End {
    Stop,
    Cancel,
    Fail(&'static str),
}

/// Who gives the seat back and marks the take over, however it ends.
struct Finish<'a> {
    setup: &'a TakeSetup,
    view: &'a Mutex<TakeView>,
    busy: &'a AtomicBool,
}

impl Finish<'_> {
    fn update(&self, change: impl FnOnce(&mut TakeView)) {
        change(&mut lock(self.view));
        (self.setup.notify)();
    }

    /// The final view is written before the take counts as over, so a new
    /// take started right after is never overwritten by this one.
    fn done(&self, change: impl FnOnce(&mut TakeView)) {
        self.setup.release_seat();
        {
            let mut view = lock(self.view);
            view.live_text.clear();
            view.live_tentative.clear();
            view.will_paste = false;
            view.error_message = None;
            change(&mut view);
        }
        self.busy.store(false, Ordering::SeqCst);
        (self.setup.notify)();
    }

    fn show_ending(&self, ending: Ending, cancelled: &AtomicBool) {
        if cancelled.load(Ordering::SeqCst) {
            self.done(|view| view.phase = DictationPhase::Idle);
            return;
        }
        let failed = matches!(ending, Ending::Failed(_));
        self.done(|view| match ending {
            Ending::Take(take, notice, latency) => {
                // If activity/history was cleared while this take was in flight,
                // never repopulate `last_result` or `last_latency` with invalidated data.
                if self.setup.activity.take_generation() != self.setup.activity_generation {
                    view.phase = DictationPhase::Idle;
                    view.last_latency = None;
                } else {
                    view.phase = DictationPhase::Result;
                    view.last_result = Some(take);
                    view.last_latency = latency;
                    view.error_message = notice.map(str::to_string);
                }
            }
            Ending::Empty | Ending::Cancelled => view.phase = DictationPhase::Idle,
            Ending::Failed(code) => {
                view.phase = DictationPhase::Error;
                view.error_message = Some(code.into());
            }
        });
        if failed {
            if let Some(cue) = &self.setup.on_alert_cue {
                cue(crate::speech::AlertCue::Error);
            }
        }
    }
}

fn run_take(
    setup: &TakeSetup,
    view: Arc<Mutex<TakeView>>,
    busy: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    control: Receiver<Control>,
    opened: mpsc::Sender<Result<(), String>>,
) {
    let finish = Finish { setup, view: &view, busy: &busy };
    let devices = setup.audio.devices();
    *lock(&setup.mics) = devices;
    let open_started = Instant::now();
    let mut capture = match setup.audio.open(setup.mic_device_id.as_deref()) {
        Ok(capture) => capture,
        Err(error) => {
            // Refused before it began: the seat goes back, the card stays as it was.
            setup.release_seat();
            busy.store(false, Ordering::SeqCst);
            let _ = opened.send(Err(error.code().into()));
            return;
        }
    };
    let mic_open_ms = open_started.elapsed().as_millis() as u64;
    if cancelled.load(Ordering::SeqCst) {
        drop(capture);
        finish.done(|view| view.phase = DictationPhase::Idle);
        let _ = opened.send(Ok(()));
        return;
    }
    let started = Instant::now();
    finish.update(|view| {
        *view = TakeView {
            phase: DictationPhase::Listening,
            last_result: view.last_result.take(),
            last_latency: view.last_latency.take(),
            will_paste: (!setup.route_to_pad || setup.private_mode) && setup.origin.pastes(),
            ..TakeView::default()
        };
    });
    let _ = opened.send(Ok(()));
    if let Some(cue) = &setup.on_alert_cue {
        cue(crate::speech::AlertCue::DictationStart);
    }

    let engine = &setup.engine;
    let final_dir = model_dir(&setup.models_dir, DEFAULT_STT_MODEL_ID);
    // Live words first, then load the final model while the user speaks,
    // unless the pre-warm already did on this worker.
    let mut stream_start = Some(engine.submit(json!({
        "action": "stream-start",
        "modelDir": model_dir(&setup.models_dir, STREAMING_STT_MODEL_ID),
    })));
    let warm_provider = setup.calibration.provider(setup.provider, &setup.choice_key);
    let mut warm = (!setup.warmup.is_warm(engine, &final_dir, warm_provider)).then(|| {
        engine.submit(json!({ "action": "warm", "modelDir": final_dir, "provider": warm_provider.as_str() }))
    });
    let mut session: Option<String> = None;
    let mut in_flight: Option<Receiver<Reply>> = None;
    let (mut seq, mut streamed) = (0u64, 0usize);
    let mut audio: Vec<f32> = Vec::new();
    let mut words = LiveWords::default();
    let mut first_partial_ms: Option<u64> = None;
    let (mut last_emit, mut dirty) = (Instant::now(), false);

    let end = loop {
        if cancelled.load(Ordering::SeqCst) {
            break End::Cancel;
        }
        match control.recv_timeout(TICK) {
            Ok(Control::Stop) => break End::Stop,
            Ok(Control::Cancel) | Err(RecvTimeoutError::Disconnected) => break End::Cancel,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if cancelled.load(Ordering::SeqCst) {
            break End::Cancel;
        }
        if let Err(error) = capture.read(&mut audio) {
            break End::Fail(error.code());
        }
        if audio.len() >= MAX_TAKE_SAMPLES {
            break End::Stop;
        }
        match poll(&mut stream_start) {
            Polled::Answer(result) if result["supported"] == true => {
                session = result["sessionId"].as_str().map(str::to_string);
                // Audio from before the model loaded is a late start, not a
                // gap: live words begin from now (Lite does the same).
                streamed = audio.len();
            }
            Polled::Fatal(error) => break End::Fail(error.code()),
            Polled::Answer(_) | Polled::Pending | Polled::Refused(_) | Polled::Gone => {}
        }
        match poll(&mut warm) {
            Polled::Fatal(error) => break End::Fail(error.code()),
            Polled::Answer(result) => setup.calibration.settle(setup.provider, &setup.choice_key, warm_provider, Ok(&result)),
            Polled::Refused(error) => {
                setup.calibration.settle(setup.provider, &setup.choice_key, warm_provider, Err(&error));
                // The final pass cannot load now: say so at once and keep
                // listening; Stop tries it anyway (memory may be free by then).
                if error.code() == "memory_low" {
                    finish.update(|view| view.error_message = Some(error.code().into()));
                }
            }
            Polled::Pending | Polled::Gone => {}
        }
        match poll(&mut in_flight) {
            Polled::Answer(result) if result["stale"] == true => session = None,
            Polled::Answer(result) => {
                if let Some(text) = result["text"].as_str() {
                    if first_partial_ms.is_none() && !text.trim().is_empty() {
                        first_partial_ms = Some(started.elapsed().as_millis() as u64);
                    }
                    dirty |= words.update(text, result["endpoint"] == true);
                }
            }
            Polled::Refused(_) | Polled::Gone => session = None,
            Polled::Fatal(error) => break End::Fail(error.code()),
            Polled::Pending => {}
        }
        // One stream-audio in flight at a time, so live words never queue up.
        let pending = audio.len() - streamed;
        match session.as_deref() {
            Some(id) if in_flight.is_none() && pending >= STREAM_CHUNK_SAMPLES => {
                seq += 1;
                let from = audio.len() - pending.min(STREAM_PENDING_CAP);
                in_flight = Some(engine.submit(json!({
                    "action": "stream-audio",
                    "sessionId": id,
                    "seq": seq,
                    "pcm16": pcm16_base64(&audio[from..]),
                    "sampleRate": STT_SAMPLE_RATE,
                })));
                streamed = audio.len();
            }
            _ => {}
        }
        let since = last_emit.elapsed();
        {
            let mut view = lock(&view);
            view.elapsed_ms = started.elapsed().as_millis() as u64;
            if dirty {
                (view.live_text, view.live_tentative) = words.shown.clone();
            }
        }
        if (dirty && since >= MIN_EMIT_GAP) || since >= CLOCK_EMIT_GAP {
            (setup.notify)();
            (last_emit, dirty) = (Instant::now(), false);
        }
    };

    let end = if cancelled.load(Ordering::SeqCst) {
        End::Cancel
    } else {
        end
    };
    if matches!(end, End::Stop) {
        let _ = capture.read(&mut audio);
        audio.truncate(MAX_TAKE_SAMPLES);
    }
    drop(capture);
    // The live session is done either way. Stop reads its full text, kept
    // should the final pass fail; Cancel and a failure need no reply. A dead
    // engine has no session left to stop.
    let engine_gone = matches!(end, End::Fail(code) if code.starts_with("engine_"));
    let stopped = match (session, engine_gone) {
        (Some(id), false) => Some(engine.submit(json!({ "action": "stream-stop", "sessionId": id }))),
        _ => None,
    };
    match end {
        End::Cancel => finish.done(|view| view.phase = DictationPhase::Idle),
        End::Fail(code) => {
            if cancelled.load(Ordering::SeqCst) {
                finish.done(|view| view.phase = DictationPhase::Idle);
                return;
            }
            let live = words.latest().trim();
            let ending = if live.is_empty() {
                Ending::Failed(code)
            } else {
                let latency = build_take_latency(mic_open_ms, first_partial_ms, 0, 0, 0, false, false);
                save_take(
                    setup,
                    &cancelled,
                    &audio,
                    live.to_owned(),
                    STREAMING_STT_MODEL_ID.to_owned(),
                    false,
                    Some(code),
                    TakeMeta::default(),
                    Some(latency),
                )
            };
            finish.show_ending(ending, &cancelled);
        }
        End::Stop => {
            if cancelled.load(Ordering::SeqCst) {
                finish.done(|view| view.phase = DictationPhase::Idle);
                return;
            }
            let stop_started = Instant::now();
            finish.update(|view| view.phase = DictationPhase::Transcribing);
            if let Some(cue) = &setup.on_alert_cue {
                cue(crate::speech::AlertCue::DictationStop);
            }
            let paste = if setup.route_to_pad || setup.private_mode {
                None
            } else {
                match setup.origin {
                    Origin::Hotkey { target } if setup.origin.pastes() => Some(
                        setup.correction_session.prepare(target, &setup.dictionary, &setup.notify),
                    ),
                    Origin::Pill { target } => Some(
                        setup.correction_session.prepare_with_refocus(
                            Some(target),
                            true,
                            &setup.dictionary,
                            &setup.notify,
                        ),
                    ),
                    _ => None,
                }
            };
            // The final pass queues behind a warm still loading, so waiting
            // for it costs nothing, and the choice it brings serves this take.
            if let Some(reply) = warm.and_then(|reply| reply.recv().ok()) {
                setup.calibration.settle(setup.provider, &setup.choice_key, warm_provider, reply.as_ref());
            }
            if cancelled.load(Ordering::SeqCst) {
                finish.done(|view| view.phase = DictationPhase::Idle);
                return;
            }
            let stopped = stopped.and_then(|reply| reply.recv_timeout(STREAM_STOP_WAIT).ok()).and_then(Result::ok);
            if cancelled.load(Ordering::SeqCst) {
                finish.done(|view| view.phase = DictationPhase::Idle);
                return;
            }
            let live = stopped
                .as_ref()
                .and_then(|result| result["text"].as_str())
                .filter(|text| !text.trim().is_empty())
                .unwrap_or(words.latest());
            let timing = TimingInputs {
                mic_open_ms,
                first_partial_ms,
                stop_started,
            };
            finish.show_ending(
                transcribe(setup, &cancelled, &final_dir, &audio, live, paste, timing),
                &cancelled,
            );
        }
    }
}

struct TimingInputs {
    mic_open_ms: u64,
    first_partial_ms: Option<u64>,
    stop_started: Instant,
}

/// How a stopped take ends.
enum Ending {
    /// Nothing was said.
    Empty,
    /// Cancelled during startup or transcription: neither pasted nor saved.
    Cancelled,
    /// The take, in history; with the code of why the final pass failed when
    /// it holds the live words instead, plus pure local latency diagnostics.
    Take(Take, Option<&'static str>, Option<TakeLatency>),
    Failed(&'static str),
}

/// The whole take through `transcribe`, tried twice. When both fail, the
/// live words are the take, never pasted (the streaming model writes
/// capitals without punctuation); with none, the take fails. A blank final
/// transcript also keeps any live words, while silence remains no take.
fn transcribe(
    setup: &TakeSetup,
    cancelled: &AtomicBool,
    final_dir: &str,
    audio: &[f32],
    live: &str,
    paste: Option<crate::corrections::PreparedPaste>,
    timing: TimingInputs,
) -> Ending {
    if cancelled.load(Ordering::SeqCst) {
        return Ending::Cancelled;
    }
    if audio.is_empty() {
        return Ending::Empty;
    }
    let pcm16 = pcm16_base64(audio);
    let mut asked_provider = setup.calibration.provider(setup.provider, &setup.choice_key);
    let tx_started = Instant::now();
    let mut attempt = || {
        let provider = setup.calibration.provider(setup.provider, &setup.choice_key);
        asked_provider = provider;
        let reply = setup.engine.request(json!({
            "action": "transcribe",
            "modelDir": final_dir,
            "modelId": DEFAULT_STT_MODEL_ID,
            "provider": provider.as_str(),
            "pcm16": pcm16,
            "sampleRate": STT_SAMPLE_RATE,
        }));
        setup.calibration.settle(setup.provider, &setup.choice_key, provider, reply.as_ref());
        reply
    };
    let reply = match attempt() {
        Ok(val) => Ok(val),
        Err(error) => {
            if cancelled.load(Ordering::SeqCst) {
                return Ending::Cancelled;
            }
            eprintln!("[mini] dictation: transcribe failed, trying once more: {}", error.code());
            attempt()
        }
    };
    let transcribe_ms = tx_started.elapsed().as_millis() as u64;
    if cancelled.load(Ordering::SeqCst) {
        return Ending::Cancelled;
    }
    let (text, model, inserted, kept_because, meta, latency) = match reply {
        Ok(result) => {
            let text = result["text"].as_str().unwrap_or("").trim();
            let routed_provider = result["routedProvider"]
                .as_str()
                .or_else(|| result["provider"].as_str());
            let cpu_fallback = (matches!(asked_provider, EngineProvider::Directml | EngineProvider::Cuda)
                || matches!(setup.provider, EngineProvider::Directml | EngineProvider::Cuda))
                && routed_provider == Some("cpu");
            if text.is_empty() {
                let live = live.trim();
                return if live.is_empty() {
                    Ending::Empty
                } else {
                    let latency = build_take_latency(
                        timing.mic_open_ms,
                        timing.first_partial_ms,
                        transcribe_ms,
                        0,
                        timing.stop_started.elapsed().as_millis() as u64,
                        false,
                        cpu_fallback,
                    );
                    save_take(
                        setup,
                        cancelled,
                        audio,
                        live.to_owned(),
                        STREAMING_STT_MODEL_ID.to_owned(),
                        false,
                        Some("transcribe_blank"),
                        TakeMeta::default(),
                        Some(latency),
                    )
                };
            }
            let raw_after_stt = text.to_owned();
            // Lazy clipboard resolution: `paste::read_clipboard` is invoked ONLY
            // if a matched `EntryKind::Snippet` actually contains `{{clipboard}}`
            // AND Private Mode is off.
            let dict_outcome = setup.dictionary.apply_with_meta_in_mode(
                &raw_after_stt,
                setup.private_mode,
                paste::read_clipboard,
            );
            let formatted = format_lens::apply_lens(&dict_outcome.text, setup.voice_lens);
            let allow_learning = !setup.private_mode
                && should_learn_corrections(
                    dict_outcome.snippet_triggered.as_deref(),
                    setup.voice_lens,
                );
            let dict_modified =
                dict_outcome.snippet_triggered.is_some() || dict_outcome.text != raw_after_stt;
            let lens_modified =
                setup.voice_lens != VoiceLens::Raw && formatted != dict_outcome.text;
            let any_modified = dict_modified || lens_modified;

            if cancelled.load(Ordering::SeqCst) {
                return Ending::Cancelled;
            }

            // Smart voice routing (wake-word or Auto Jev): intercept Wingsuit commands
            // BEFORE external paste so spoken commands execute cleanly without typing
            // into the focused editor or flashing a misleading "Pasted" toast.
            if !setup.route_to_pad && !setup.private_mode {
                if let Some(route) = setup.on_wingsuit_route.as_ref() {
                    if route(&formatted) {
                        return Ending::Cancelled;
                    }
                }
            }

            let paste_started = Instant::now();
            // Route to Catch Pad OR deliver externally — NEVER both.
            // Private Mode NEVER writes to Catch Pad or arms correction learning.
            let (inserted, routed_to_pad, pad_notice, paste_attempted) =
                if setup.route_to_pad && !setup.private_mode {
                    let pad_res = match setup.on_pad_append.as_ref() {
                        Some(append) => append(&formatted),
                        None => Ok(()),
                    };
                    match pad_res {
                        Ok(()) => (false, Some(true), None, false),
                        Err(_) => (false, Some(false), Some("note_too_large"), false),
                    }
                } else if setup.private_mode {
                    let (delivered, attempted) = match setup.origin {
                        Origin::Hotkey { target } if setup.origin.pastes() => {
                            (paste::paste_take(target, &formatted), true)
                        }
                        Origin::Pill { target } => {
                            let ok = paste::is_target_live(target)
                                && paste::refocus_if_self_foreground(target)
                                && paste::paste_take(Some(target), &formatted);
                            (ok, true)
                        }
                        _ => (false, false),
                    };
                    (delivered, None, None, attempted)
                } else {
                    // Pasted before the history row is written, so the row says whether it landed.
                    let attempted = paste.is_some();
                    let delivered =
                        paste.is_some_and(|p| p.deliver_with_learning(&formatted, allow_learning));
                    (delivered, None, None, attempted)
                };
            let paste_ms = paste_started.elapsed().as_millis() as u64;
            let total_ms = timing.stop_started.elapsed().as_millis() as u64;
            let latency = build_take_latency(
                timing.mic_open_ms,
                timing.first_partial_ms,
                transcribe_ms,
                paste_ms,
                total_ms,
                paste_attempted && !inserted,
                cpu_fallback,
            );

            let meta = TakeMeta {
                raw_text: any_modified.then_some(raw_after_stt),
                dictionary_text: any_modified.then_some(dict_outcome.text),
                snippet_triggered: dict_outcome.snippet_triggered,
                snippet_warning: dict_outcome.warning,
                lens: Some(setup.voice_lens),
                routed_to_pad,
            };
            let model = result["model"].as_str().unwrap_or(DEFAULT_STT_MODEL_ID);
            (formatted, model.to_string(), inserted, pad_notice, meta, latency)
        }
        Err(error) => {
            eprintln!("[mini] dictation: transcribe failed: {}", error.code());
            let live = live.trim();
            if live.is_empty() {
                return Ending::Failed(error.code());
            }
            let latency = build_take_latency(
                timing.mic_open_ms,
                timing.first_partial_ms,
                transcribe_ms,
                0,
                timing.stop_started.elapsed().as_millis() as u64,
                false,
                false,
            );
            (
                live.to_string(),
                STREAMING_STT_MODEL_ID.to_string(),
                false,
                Some(error.code()),
                TakeMeta::default(),
                latency,
            )
        }
    };
    save_take(setup, cancelled, audio, text, model, inserted, kept_because, meta, Some(latency))
}

#[derive(Default)]
struct TakeMeta {
    raw_text: Option<String>,
    dictionary_text: Option<String>,
    snippet_triggered: Option<String>,
    snippet_warning: Option<crate::dictionary::SnippetWarning>,
    lens: Option<VoiceLens>,
    routed_to_pad: Option<bool>,
}

#[allow(clippy::too_many_arguments)]
fn save_take(
    setup: &TakeSetup,
    cancelled: &AtomicBool,
    audio: &[f32],
    text: String,
    model: String,
    inserted: bool,
    kept_because: Option<&'static str>,
    meta: TakeMeta,
    latency: Option<TakeLatency>,
) -> Ending {
    if cancelled.load(Ordering::SeqCst) {
        return Ending::Cancelled;
    }
    let at = SystemTime::now();
    let epoch_ms = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let take = Take {
        id: format!("take-{epoch_ms}"),
        text,
        at: automater_std::time::OffsetDateTime::from(at)
            .format(&automater_std::time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
        ts: Some(epoch_ms),
        engine: "local".into(),
        model,
        inserted,
        duration_ms: Some(audio.len() as u64 * 1_000 / u64::from(STT_SAMPLE_RATE)),
        kept: kept_because.map(|_| true),
        raw_text: meta.raw_text,
        dictionary_text: meta.dictionary_text,
        snippet_triggered: meta.snippet_triggered,
        snippet_warning: meta.snippet_warning,
        lens: meta.lens,
        routed_to_pad: meta.routed_to_pad,
    };
    if cancelled.load(Ordering::SeqCst) {
        return Ending::Cancelled;
    }
    let notice = if setup.private_mode {
        kept_because
    } else if setup.activity.append_take(setup.activity_generation, &take).is_err() {
        eprintln!("[mini] dictation: the take was not saved to history");
        Some("transcript_not_saved")
    } else {
        kept_because
    };
    Ending::Take(take, notice, latency)
}

fn model_dir(models_dir: &Path, model_id: &str) -> String {
    models_dir.join(model_id).to_string_lossy().into_owned()
}

enum Polled {
    Pending,
    Answer(Value),
    /// The worker refused: carry on without it.
    Refused(EngineError),
    /// No reply will come: carry on without it.
    Gone,
    /// The worker is gone for good.
    Fatal(EngineError),
}

/// Checks a pending reply without waiting; a settled one is taken out.
fn poll(slot: &mut Option<Receiver<Reply>>) -> Polled {
    let Some(receiver) = slot else { return Polled::Pending };
    let polled = match receiver.try_recv() {
        Err(TryRecvError::Empty) => return Polled::Pending,
        Ok(Ok(result)) => Polled::Answer(result),
        Ok(Err(error @ EngineError::Refused(_))) => {
            eprintln!("[mini] dictation: the engine refused: {}", error.code());
            Polled::Refused(error)
        }
        Ok(Err(error)) => Polled::Fatal(error),
        Err(TryRecvError::Disconnected) => Polled::Gone,
    };
    *slot = None;
    polled
}

/// Splits the worker's full-session live text into the words that will not
/// change any more and the tail that still may. Lite's rule: final is what
/// came before the last endpoint, or what the last three partials agree on,
/// and it never moves back. Mini cuts it at a word boundary.
#[derive(Default)]
struct LiveWords {
    recent: VecDeque<String>,
    committed: usize,
    endpoint: usize,
    /// (final, tentative), as the window shows them.
    shown: (String, String),
}

impl LiveWords {
    /// True when what the window shows changed.
    fn update(&mut self, text: &str, endpoint: bool) -> bool {
        if self.recent.len() == LCP_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(text.to_string());
        if endpoint {
            self.endpoint = text.len();
        }
        let agreed = if self.recent.len() == LCP_WINDOW { common_prefix(&self.recent) } else { 0 };
        self.committed = self.committed.max(self.endpoint).max(agreed).min(text.len());
        let cut = word_boundary(text, self.committed);
        let shown = (text[..cut].trim().to_string(), text[cut..].trim().to_string());
        let changed = shown != self.shown;
        self.shown = shown;
        changed
    }

    /// The whole live text, as the worker last sent it.
    fn latest(&self) -> &str {
        self.recent.back().map_or("", String::as_str)
    }
}

fn char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn common_prefix(texts: &VecDeque<String>) -> usize {
    let Some(first) = texts.front() else { return 0 };
    let shared = texts.iter().skip(1).fold(first.len(), |len, other| {
        first.bytes().zip(other.bytes()).take(len).take_while(|(a, b)| a == b).count()
    });
    char_boundary(first, shared)
}

/// `at`, or the last word break before it.
fn word_boundary(text: &str, at: usize) -> usize {
    let at = char_boundary(text, at);
    if at == text.len() || text[at..].starts_with(char::is_whitespace) {
        return at;
    }
    text[..at].rfind(char::is_whitespace).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capture::{tests::FakeSource, CaptureError},
        engine::tests::fake_engine,
        engine::{IDLE_STOP, REPLY_TIMEOUT},
        paths::tests::Scratch,
        presence::tests::write_lite,
        state::{tests::install, MiniHost, Owner},
    };
    use automater_dictation::{history, owner_lock::DICTATION_OWNER_LOCK_FILE};
    use std::{fs, sync::atomic::AtomicUsize};

    const MODELS: [&str; 3] = [DEFAULT_STT_MODEL_ID, STREAMING_STT_MODEL_ID, "silero-vad-v5"];

    struct Rig {
        scratch: Scratch,
        host: MiniHost,
        source: Arc<FakeSource>,
        log: PathBuf,
        notified: Arc<AtomicUsize>,
    }

    impl Rig {
        fn new(label: &str, worker_env: &[(&str, &str)], source: FakeSource, models: bool) -> Self {
            let scratch = Scratch::new(label);
            let log = scratch.0.join("engine.jsonl");
            if models {
                for model in MODELS {
                    install(&scratch.0.join("models"), model);
                }
            }
            let source = Arc::new(source);
            let host = Self::host(&scratch, &log, worker_env, &source);
            Self { scratch, host, source, log, notified: Arc::new(AtomicUsize::new(0)) }
        }

        fn host(scratch: &Scratch, log: &Path, worker_env: &[(&str, &str)], source: &Arc<FakeSource>) -> MiniHost {
            let mut env = vec![("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))];
            env.extend_from_slice(worker_env);
            let shared = SharedPaths { write_dir: scratch.0.join("shared"), read_dirs: vec![scratch.0.join("shared")] };
            let mut host = MiniHost::new(scratch.0.join("app-data"), shared, scratch.0.join("models"), "0.1.0".into());
            host.engine = Arc::new(fake_engine(&env, IDLE_STOP, REPLY_TIMEOUT));
            host.audio = Arc::clone(source) as Arc<dyn AudioSource>;
            // The tests press once to start and again to stop (Hold is the default).
            host.settings.lock().expect("settings").hotkey_mode = crate::settings::HotkeyMode::Toggle;
            host
        }

        /// Quit, then start again on the same folders: a new host and worker.
        fn restart(&mut self, worker_env: &[(&str, &str)]) {
            self.host.seat.shutdown();
            self.host = Self::host(&self.scratch, &self.log, worker_env, &self.source);
        }

        fn start(&self) -> Result<(), String> {
            let notified = Arc::clone(&self.notified);
            self.host.start_take(Arc::new(move || {
                notified.fetch_add(1, Ordering::SeqCst);
            }))
        }

        fn wait_for(&self, what: &str, done: impl Fn(&TakeView) -> bool) -> TakeView {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let view = self.host.dictation.view();
                if done(&view) {
                    return view;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {view:?}");
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn lock_path(&self) -> PathBuf {
            self.scratch.0.join("shared").join(DICTATION_OWNER_LOCK_FILE)
        }

        fn requests(&self) -> Vec<Value> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).expect("log line"))
                .collect()
        }

        fn actions(&self) -> Vec<String> {
            self.requests().iter().map(|entry| entry["action"].as_str().unwrap_or("").to_string()).collect()
        }

        fn history(&self) -> Vec<Value> {
            history::read_recent(&self.host.app_data_dir, 200)
                .into_iter()
                .filter_map(|v| crate::ipc_json::from_automater_value(&v).ok())
                .collect()
        }
    }

    #[test]
    fn a_take_shows_live_words_then_its_result_and_lands_in_history() {
        let rig = Rig::new("take", &[], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        let listening = rig.host.dictation.view();
        assert_eq!(listening.phase, DictationPhase::Listening);
        assert!(!listening.will_paste, "a take from the window never pastes");
        // The take holds the seat, heartbeating, for its own duration.
        assert_eq!(rig.host.snapshot().owner.owner, Owner::This);
        assert!(rig.lock_path().exists());
        assert!(rig.host.seat.heartbeat_active());
        let started = Instant::now();
        let live = rig.wait_for("final live words", |view| !view.live_text.is_empty());
        assert!(live.live_text.starts_with("hello"), "{live:?}");
        let state = serde_json::to_value(rig.host.snapshot()).expect("state");
        assert_eq!(state["phase"], "listening");
        assert!(state["elapsedMs"].as_u64().expect("elapsed") > 0);
        let shown = rig.notified.load(Ordering::SeqCst);
        let seconds = started.elapsed().as_secs_f64() + 0.5;
        assert!((shown as f64) <= 11.0 * seconds + 2.0, "{shown} emits in {seconds:.1} s");

        rig.host.stop_take();
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        let take = done.last_result.expect("result");
        assert_eq!(take.text, "hello from the fake voice worker");
        assert_eq!((take.engine.as_str(), take.model.as_str(), take.inserted), ("local", DEFAULT_STT_MODEL_ID, false));
        assert!(done.live_text.is_empty() && done.live_tentative.is_empty());
        assert!(take.duration_ms.is_some_and(|ms| ms >= 100));
        assert_eq!(rig.history(), vec![serde_json::to_value(&take).expect("take json")]);

        assert!(!rig.lock_path().exists(), "the seat is released after the take");
        assert!(!rig.host.seat.heartbeat_active());
        assert_eq!(rig.host.snapshot().owner.owner, Owner::None);
        assert_eq!(rig.source.closed.load(Ordering::SeqCst), 1, "the microphone closed");
        assert_eq!(rig.source.opened.lock().expect("opened").as_slice(), [None::<String>]);
        assert_eq!(rig.host.snapshot().mics.len(), 1, "a take lists the microphones again");

        let requests = rig.requests();
        let actions = rig.actions();
        assert_eq!(&actions[..2], ["stream-start", "warm"]);
        assert!(actions.iter().filter(|action| *action == "stream-audio").count() >= 3);
        assert_eq!(&actions[actions.len() - 2..], ["stream-stop", "transcribe"]);
        let models = rig.scratch.0.join("models");
        assert_eq!(requests[0]["modelDir"], models.join(STREAMING_STT_MODEL_ID).to_str().expect("utf-8"));
        let transcribe = requests.last().expect("transcribe");
        assert_eq!(transcribe["modelDir"], models.join(DEFAULT_STT_MODEL_ID).to_str().expect("utf-8"));
        assert_eq!(requests[1]["provider"], "auto");
        assert_eq!(transcribe["provider"], "cpu", "the warm's auto choice");
        assert!(transcribe["samples"].as_u64().expect("samples") >= 3 * STREAM_CHUNK_SAMPLES as u64);
        assert!(requests.iter().filter(|r| r["action"] == "stream-audio").all(|r| r["samples"].as_u64() >= Some(5_120)));
    }

    #[test]
    fn cancel_drops_the_take_and_keeps_nothing() {
        let rig = Rig::new("cancel", &[], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("some live words", |view| !view.live_tentative.is_empty() || !view.live_text.is_empty());
        rig.host.cancel_take();
        let idle = rig.wait_for("idle", |view| view.phase == DictationPhase::Idle);
        assert!(idle.last_result.is_none() && idle.error_message.is_none() && idle.live_text.is_empty());
        assert!(rig.history().is_empty());
        assert!(!rig.lock_path().exists());
        assert_eq!(rig.source.closed.load(Ordering::SeqCst), 1);
        // Let the fire-and-forget stream-stop land, then check nothing was transcribed.
        assert!(rig.host.engine.request(json!({ "action": "runtime-check" })).is_ok());
        assert!(!rig.actions().contains(&"transcribe".to_string()));
    }

    #[test]
    fn a_start_is_refused_with_the_reason_and_claims_nothing() {
        let missing = Rig::new("refuse-models", &[], FakeSource::new(), false);
        assert_eq!(missing.start(), Err("models_missing".into()));
        assert!(!missing.lock_path().exists());
        assert!(missing.source.opened.lock().expect("opened").is_empty());

        let foreign = Rig::new("refuse-owner", &[], FakeSource::new(), true);
        fs::create_dir_all(foreign.scratch.0.join("shared")).expect("shared");
        let now = "2999-01-01T00:00:00Z";
        let lock = serde_json::to_vec(&json!({
            "version": 1, "appId": "example.other-app", "ownerLabel": "Automater Lite",
            "pid": std::process::id(), "startedAt": now, "heartbeatAt": now,
            "staleTimeoutMs": 30_000, "takeoverReason": null
        }))
        .expect("lock");
        fs::write(foreign.lock_path(), &lock).expect("foreign lock");
        assert_eq!(foreign.start(), Err("owner_foreign".into()));
        assert_eq!(fs::read(foreign.lock_path()).expect("lock"), lock, "a live owner keeps its seat");
        assert!(foreign.source.opened.lock().expect("opened").is_empty());

        for (error, code) in [(CaptureError::Unavailable, "mic_unavailable"), (CaptureError::Denied, "mic_denied")] {
            let source = FakeSource { open_error: Some(error), ..FakeSource::new() };
            let rig = Rig::new("refuse-mic", &[], source, true);
            assert_eq!(rig.start(), Err(code.into()));
            assert!(!rig.lock_path().exists(), "{code}: the seat went back");
            assert!(!rig.host.seat.heartbeat_active());
            assert_eq!(rig.host.dictation.view().phase, DictationPhase::Idle);
            // Nothing is stuck: the next press tries again.
            assert_eq!(rig.start(), Err(code.into()));
        }
    }

    fn notify_into(counter: &Arc<AtomicUsize>) -> Notify {
        let counter = Arc::clone(counter);
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn hotkey_presses_start_and_stop_takes_and_the_armed_hotkey_keeps_the_seat() {
        use crate::hotkey::{tests::FakeRegistrar, Hotkey, KeyEvent};
        use tauri_plugin_global_shortcut::ShortcutState::{Pressed, Released};
        let mut rig = Rig::new("hotkey-take", &[], FakeSource::new(), true);
        rig.host.hotkey = Hotkey::new(Box::new(FakeRegistrar::default()));
        assert!(rig.host.poll_seat());
        let key = |state| KeyEvent { state, target: None };
        let notify = || notify_into(&rig.notified);

        // Toggle: one press starts, the next stops.
        rig.host.on_key(key(Pressed), notify());
        assert_eq!(rig.host.dictation.view().phase, DictationPhase::Listening);
        assert_eq!(rig.host.dictation.view().will_paste, cfg!(windows), "only Windows pastes");
        rig.host.on_key(key(Released), notify());
        thread::sleep(Duration::from_millis(300));
        assert_eq!(rig.host.dictation.view().phase, DictationPhase::Listening, "a release does nothing in Toggle");
        rig.host.on_key(key(Pressed), notify());
        rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        assert!(rig.lock_path().exists(), "the armed hotkey keeps the seat after the take");
        assert!(rig.host.seat.heartbeat_active());
        assert_eq!(rig.host.snapshot().owner.owner, Owner::This);

        // Hold: press starts, release stops.
        rig.host.settings.lock().expect("settings").hotkey_mode = crate::settings::HotkeyMode::Hold;
        rig.host.on_key(key(Pressed), notify());
        assert_eq!(rig.host.dictation.view().phase, DictationPhase::Listening);
        thread::sleep(Duration::from_millis(300));
        rig.host.on_key(key(Released), notify());
        rig.wait_for("the second result", |view| view.phase == DictationPhase::Result && view.last_result != None);
        assert_eq!(rig.history().len(), 2);
        assert!(rig.lock_path().exists());

        // Nothing armed: the take gives the seat back at its end, as before.
        rig.host.hotkey.disarm();
        assert_eq!(rig.start(), Ok(()));
        rig.host.stop_take();
        rig.wait_for("idle or a result", |view| matches!(view.phase, DictationPhase::Result | DictationPhase::Idle));
        assert!(!rig.lock_path().exists());
    }

    #[test]
    fn a_hotkey_press_that_cannot_start_shows_why_on_the_card() {
        use crate::hotkey::KeyEvent;
        use tauri_plugin_global_shortcut::ShortcutState::Pressed;
        let rig = Rig::new("hotkey-refused", &[], FakeSource::new(), false);
        rig.host.on_key(KeyEvent { state: Pressed, target: None }, notify_into(&rig.notified));
        let view = rig.host.dictation.view();
        assert_eq!((view.phase, view.error_message.as_deref()), (DictationPhase::Error, Some("models_missing")));
        assert!(rig.notified.load(Ordering::SeqCst) >= 1, "the window hears about it");
        assert!(!rig.lock_path().exists());
    }

    #[test]
    fn a_settings_microphone_is_asked_for_by_name() {
        let rig = Rig::new("mic-choice", &[], FakeSource::new(), true);
        let patch = serde_json::from_value(json!({ "micDeviceId": "Fake USB mic" })).expect("patch");
        let next = crate::settings::apply(&rig.host.current_settings(), patch).expect("apply");
        *rig.host.settings.lock().expect("settings") = next;
        assert_eq!(rig.start(), Ok(()));
        rig.host.cancel_take();
        rig.wait_for("idle", |view| view.phase == DictationPhase::Idle);
        assert_eq!(rig.source.opened.lock().expect("opened").as_slice(), [Some("Fake USB mic".to_string())]);
    }

    #[test]
    fn an_engine_crash_mid_take_is_an_error_and_releases_everything() {
        let rig = Rig::new("crash", &[("FAKE_VOICE_CRASH_ON", "stream-audio")], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        let failed = rig.wait_for("the error", |view| view.phase == DictationPhase::Error);
        assert_eq!(failed.error_message.as_deref(), Some("engine_failed"));
        assert!(rig.history().is_empty());
        assert!(!rig.lock_path().exists());
        assert_eq!(rig.source.closed.load(Ordering::SeqCst), 1);
        assert_eq!(serde_json::to_value(rig.host.snapshot()).expect("state")["errorMessage"], "engine_failed");
    }

    #[test]
    fn a_missing_engine_or_microphone_mid_take_is_an_error() {
        let mut rig = Rig::new("no-engine", &[], FakeSource::new(), true);
        rig.host.engine = Arc::new(Engine::start(crate::engine::EngineConfig {
            locate: Box::new(|| None),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        }));
        assert_eq!(rig.start(), Ok(()));
        let failed = rig.wait_for("the error", |view| view.phase == DictationPhase::Error);
        assert_eq!(failed.error_message.as_deref(), Some("engine_missing"));
        assert!(!rig.lock_path().exists());

        let unplugged = FakeSource { fail_after_reads: Some(3), ..FakeSource::new() };
        let rig = Rig::new("unplugged", &[], unplugged, true);
        assert_eq!(rig.start(), Ok(()));
        let failed = rig.wait_for("the error", |view| view.phase == DictationPhase::Error);
        assert_eq!(failed.error_message.as_deref(), Some("mic_unavailable"));
        assert!(!rig.lock_path().exists());
        assert_eq!(rig.source.closed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_empty_transcript_is_not_kept() {
        let rig = Rig::new("empty", &[("FAKE_VOICE_TRANSCRIPT", "   "), ("FAKE_VOICE_STOP_TEXT", "")], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        thread::sleep(Duration::from_millis(300));
        rig.host.stop_take();
        rig.wait_for("transcribe", |view| view.phase != DictationPhase::Listening);
        let idle = rig.wait_for("idle", |view| view.phase == DictationPhase::Idle);
        assert!(idle.last_result.is_none());
        assert!(rig.history().is_empty());
        assert!(!rig.lock_path().exists());
        assert!(rig.actions().contains(&"transcribe".to_string()));
    }

    #[test]
    fn a_blank_final_pass_keeps_live_words_unpasted() {
        let env = [("FAKE_VOICE_TRANSCRIPT", " "), ("FAKE_VOICE_STOP_TEXT", "THE LIVE TAKE")];
        let rig = Rig::new("blank-kept", &env, FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("the kept take", |view| view.phase == DictationPhase::Result);
        let take = done.last_result.expect("result");
        assert_eq!(take.text, "THE LIVE TAKE");
        assert_eq!(take.kept, Some(true));
        assert!(!take.inserted);
        assert_eq!(done.error_message.as_deref(), Some("transcribe_blank"));
        assert_eq!(rig.history().len(), 1);
    }

    fn transcribes(rig: &Rig) -> usize {
        rig.actions().iter().filter(|action| *action == "transcribe").count()
    }

    #[test]
    fn a_final_pass_that_fails_twice_keeps_the_live_words_unpasted_in_history() {
        let env = [("FAKE_VOICE_LOW_MEMORY", "transcribe"), ("FAKE_VOICE_STOP_TEXT", "HELLO FROM THE STREAM")];
        let rig = Rig::new("kept", &env, FakeSource::new(), true);
        rig.host.dictionary.upsert(crate::dictionary::Edit {
            id: None, spoken: "the stream".into(), preferred: "live recognition".into(), kind: None,
        }).expect("dictionary");
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("the kept take", |view| view.phase == DictationPhase::Result);
        let take = done.last_result.expect("result");
        // The live session's full text, read from `stream-stop`.
        assert_eq!(take.text, "HELLO FROM THE STREAM");
        assert_eq!((take.model.as_str(), take.inserted), (STREAMING_STT_MODEL_ID, false));
        assert_eq!(done.error_message.as_deref(), Some("memory_low"), "the card says why");
        assert_eq!(rig.history(), vec![serde_json::to_value(&take).expect("take json")]);
        assert_eq!(transcribes(&rig), 2, "tried once more");
        assert!(!rig.lock_path().exists());
    }

    #[test]
    fn a_final_pass_that_fails_once_then_works_is_the_take() {
        let rig = Rig::new("retried", &[("FAKE_VOICE_LOW_MEMORY", "transcribe:1")], FakeSource::new(), true);
        rig.host.dictionary.upsert(crate::dictionary::Edit {
            id: None, spoken: "fake voice worker".into(), preferred: "test engine".into(), kind: None,
        }).expect("dictionary");
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        let take = done.last_result.expect("result");
        assert_eq!((take.text.as_str(), take.model.as_str()), ("hello from the test engine", DEFAULT_STT_MODEL_ID));
        assert_eq!(done.error_message, None);
        assert_eq!(rig.history(), vec![serde_json::to_value(&take).expect("take json")]);
        assert_eq!(transcribes(&rig), 2);
    }

    #[test]
    fn a_final_pass_that_fails_with_no_live_words_is_an_error() {
        let env = [("FAKE_VOICE_LOW_MEMORY", "stream-start,transcribe")];
        let rig = Rig::new("lost", &env, FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        thread::sleep(Duration::from_millis(400));
        rig.host.stop_take();
        let failed = rig.wait_for("the error", |view| view.phase == DictationPhase::Error);
        assert_eq!(failed.error_message.as_deref(), Some("memory_low"));
        assert!(failed.live_text.is_empty() && failed.last_result.is_none());
        assert!(rig.history().is_empty());
        assert_eq!(transcribes(&rig), 2);
        assert!(!rig.actions().iter().any(|action| action == "stream-audio" || action == "stream-stop"));
        assert!(!rig.lock_path().exists());
    }

    #[test]
    fn a_warm_refused_for_memory_is_said_while_listening_and_stop_still_tries() {
        let rig = Rig::new("warm-low", &[("FAKE_VOICE_LOW_MEMORY", "warm")], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        let warned = rig.wait_for("the memory line", |view| view.error_message.is_some());
        assert_eq!((warned.phase, warned.error_message.as_deref()), (DictationPhase::Listening, Some("memory_low")));
        let state = serde_json::to_value(rig.host.snapshot()).expect("state");
        assert_eq!((&state["phase"], &state["errorMessage"]), (&json!("listening"), &json!("memory_low")));
        // Still listening: live words keep coming.
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        assert_eq!(done.last_result.expect("result").text, "hello from the fake voice worker");
        assert_eq!(done.error_message, None, "the final pass loaded after all");
    }

    /// One whole take from the window: start, some live words, Stop, the result.
    fn take_once(rig: &Rig) {
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
    }

    /// The provider each warm and transcribe asked for, in order.
    fn providers(rig: &Rig) -> Vec<String> {
        rig.requests()
            .iter()
            .filter(|request| request["action"] == "warm" || request["action"] == "transcribe")
            .map(|request| format!("{} {}", request["action"].as_str().unwrap_or(""), request["provider"].as_str().unwrap_or("")))
            .collect()
    }

    #[test]
    fn auto_is_calibrated_once_per_run_and_chosen_again_when_the_setting_changes() {
        let mut rig = Rig::new("calibrate", &[], FakeSource::new(), true);
        let log = rig.log.to_str().expect("utf-8").to_string();
        let env = [("FAKE_VOICE_LOG", log.as_str()), ("FAKE_VOICE_ROUTED", "directml")];
        // A worker that stops after a quiet second (live words go every 320 ms),
        // so the second take meets a new one.
        rig.host.engine = Arc::new(fake_engine(&env, Duration::from_secs(1), REPLY_TIMEOUT));
        take_once(&rig);
        let pid = |rig: &Rig| rig.host.engine.request(json!({ "action": "pid" })).expect("pid")["pid"].clone();
        let first = pid(&rig);
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.engine.is_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        take_once(&rig);
        assert_ne!(pid(&rig), first, "the second take met a new worker");
        assert_eq!(providers(&rig), ["warm auto", "transcribe directml", "warm directml", "transcribe directml"]);

        let set = |provider: &str| {
            let patch = serde_json::from_value(json!({ "engineProvider": provider })).expect("patch");
            rig.host.set_settings(patch).expect("settings");
        };
        set("cpu");
        take_once(&rig);
        set("auto");
        take_once(&rig);
        assert_eq!(providers(&rig)[4..], ["warm cpu", "transcribe cpu", "warm auto", "transcribe directml"]);
    }

    #[test]
    fn a_refused_choice_goes_back_to_auto_but_low_memory_keeps_it() {
        let env = [("FAKE_VOICE_ROUTED", "directml"), ("FAKE_VOICE_REFUSE_PROVIDER", "directml")];
        let rig = Rig::new("calibrate-refused", &env, FakeSource::new(), true);
        take_once(&rig);
        assert_eq!(rig.host.dictation.view().last_result.expect("result").model, DEFAULT_STT_MODEL_ID);
        take_once(&rig);
        assert_eq!(
            providers(&rig),
            ["warm auto", "transcribe directml", "transcribe auto", "warm auto", "transcribe directml", "transcribe auto"]
        );

        let env = [("FAKE_VOICE_ROUTED", "directml"), ("FAKE_VOICE_LOW_MEMORY", "transcribe:1")];
        let rig = Rig::new("calibrate-memory", &env, FakeSource::new(), true);
        take_once(&rig);
        take_once(&rig);
        assert_eq!(
            providers(&rig),
            ["warm auto", "transcribe directml", "transcribe directml", "warm directml", "transcribe directml"]
        );
    }

    /// Arms the hotkey through the owner poll, as start-up does (a fake registrar).
    fn arm(rig: &mut Rig) {
        use crate::hotkey::{tests::FakeRegistrar, Hotkey};
        rig.host.hotkey = Hotkey::new(Box::new(FakeRegistrar::default()));
        assert!(rig.host.poll_seat(), "armed");
    }

    /// Waits for the pre-warm to finish: how it went, `None` when it stopped short.
    fn prewarmed(rig: &Rig) -> Option<Warmth> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(warmth) = rig.host.warmup.settled() {
                return warmth;
            }
            assert!(Instant::now() < deadline, "the pre-warm never finished: {:?}", rig.actions());
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn press(rig: &Rig) {
        use crate::hotkey::KeyEvent;
        use tauri_plugin_global_shortcut::ShortcutState::Pressed;
        rig.host.on_key(KeyEvent { state: Pressed, target: None }, notify_into(&rig.notified));
    }

    #[test]
    fn arming_loads_both_models_before_the_press_in_order() {
        let mut rig = Rig::new("prewarm", &[("FAKE_VOICE_ROUTED", "directml")], FakeSource::new(), false);
        arm(&mut rig);
        thread::sleep(Duration::from_millis(100));
        assert!(rig.actions().is_empty(), "no models yet, nothing to load");
        // The last model finishes downloading: the next poll loads both.
        for model in MODELS {
            install(&rig.scratch.0.join("models"), model);
        }
        assert!(!rig.host.poll_seat(), "already armed");
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(rig.actions(), ["warm", "warm", "stream-start", "stream-stop"]);
        // `auto` chooses, then the choice is named so only its copy stays loaded.
        assert_eq!(providers(&rig), ["warm auto", "warm directml"]);
        let (requests, models) = (rig.requests(), rig.scratch.0.join("models"));
        assert_eq!(requests[1]["modelDir"], models.join(DEFAULT_STT_MODEL_ID).to_str().expect("utf-8"));
        assert_eq!(requests[2]["modelDir"], models.join(STREAMING_STT_MODEL_ID).to_str().expect("utf-8"));
        // Nothing changed: the next poll leaves it as it is.
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(rig.actions().len(), 4);
    }

    #[test]
    fn auto_chooses_a_gpu_only_when_it_is_clearly_faster_than_cpu() {
        for (engines, chosen) in [
            // A clear GPU win: the fastest GPU, at most three quarters of CPU's time.
            (r#"{"cpu":141,"directml":60}"#, "directml"),
            (r#"{"cpu":200,"directml":120,"cuda":50}"#, "cuda"),
            // A near tie (an integrated GPU, measured 2026-11-13): the worker
            // routes to DirectML, Mini keeps CPU.
            (r#"{"cpu":141,"directml":131}"#, "cpu"),
            // CPU wins outright.
            (r#"{"cpu":100,"directml":180}"#, "cpu"),
        ] {
            let mut rig = Rig::new("choose", &[("FAKE_VOICE_ENGINES", engines)], FakeSource::new(), true);
            arm(&mut rig);
            assert_eq!(prewarmed(&rig), Some(Warmth::Warm), "{engines}");
            // The choice is named next, which unloads the other copies.
            assert_eq!(providers(&rig), ["warm auto".to_string(), format!("warm {chosen}")], "{engines}");
        }
    }

    /// Points the host at a fake worker binary (its saved choice is keyed
    /// to it), written first when `contents` is given (a new modified time).
    fn worker_binary(rig: &mut Rig, contents: Option<&str>) {
        let path = rig.scratch.0.join("automater-voice");
        if let Some(contents) = contents {
            fs::write(&path, contents).expect("worker binary");
        }
        rig.host.worker_binary = Box::new(move || Some(path.clone()));
    }

    fn saved_choice(rig: &Rig) -> Option<Value> {
        let file = rig.host.app_data_dir.join(crate::calibration::CHOICE_FILE);
        fs::read(file).ok().map(|bytes| serde_json::from_slice(&bytes).expect("engine-choice.json"))
    }

    #[test]
    fn a_start_with_a_saved_choice_loads_only_that_copy_until_the_worker_changes() {
        let env = [("FAKE_VOICE_ENGINES", r#"{"cpu":141,"directml":60}"#)];
        let mut rig = Rig::new("choice-restart", &env, FakeSource::new(), true);
        worker_binary(&mut rig, Some("worker 1"));
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig), ["warm auto", "warm directml"]);
        let saved = saved_choice(&rig).expect("saved");
        assert_eq!((&saved["provider"], &saved["scores"]), (&json!("directml"), &json!({ "cpu": 141, "directml": 60 })));
        assert_eq!(saved["key"]["modelsDir"], rig.scratch.0.join("models").to_str().expect("utf-8"));
        assert_eq!(saved["key"]["worker"]["size"], 8);

        // The next start warms the saved choice directly: one load, no calibration.
        rig.restart(&env);
        worker_binary(&mut rig, None);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig)[2..], ["warm directml"]);
        // A take uses it too.
        take_once(&rig);
        assert_eq!(providers(&rig)[3..], ["transcribe directml"]);

        // An updated worker (another size) measures again, here at the next poll.
        worker_binary(&mut rig, Some("worker 1.1"));
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig)[4..], ["warm auto", "warm directml"]);
        assert_eq!(saved_choice(&rig).expect("saved again")["key"]["worker"]["size"], 10);
    }

    #[test]
    fn changing_the_engine_setting_away_from_auto_and_back_measures_again() {
        let env = [("FAKE_VOICE_ENGINES", r#"{"cpu":100,"directml":180}"#)];
        let mut rig = Rig::new("choice-setting", &env, FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(saved_choice(&rig).expect("saved")["provider"], "cpu");
        let set = |rig: &Rig, provider: &str| {
            let patch = serde_json::from_value(json!({ "engineProvider": provider })).expect("patch");
            rig.host.set_settings(patch).expect("settings");
            assert!(!rig.host.poll_seat());
            assert_eq!(prewarmed(rig), Some(Warmth::Warm));
        };
        set(&rig, "directml");
        assert_eq!(saved_choice(&rig), None, "forgotten on disk too");
        // An explicit setting is obeyed and saves nothing.
        set(&rig, "directml");
        set(&rig, "auto");
        assert_eq!(providers(&rig), ["warm auto", "warm cpu", "warm directml", "warm auto", "warm cpu"]);
        assert_eq!(saved_choice(&rig).expect("saved again")["provider"], "cpu");
        // Restarted on the same folders, it holds.
        rig.restart(&env);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig)[5..], ["warm cpu"]);
    }

    #[test]
    fn real_takes_no_faster_on_the_gpu_than_cpu_move_auto_to_cpu_for_good() {
        // DirectML wins the calibration clearly, then real takes say otherwise
        // (the Windows laptop of 2026-11-13: 1.6 to 2.4 s for 11.6 s of speech,
        // against CPU's 141 ms a second). The 1.5 s take does not count.
        let decodes = "1600/11600,900/1500,2400/11600,1900/11600,1700/11600,2000/11600";
        let env = [("FAKE_VOICE_ENGINES", r#"{"cpu":141,"directml":60}"#), ("FAKE_VOICE_DECODE_MS", decodes)];
        let mut rig = Rig::new("choice-learn", &env, FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        for _ in 0..5 {
            take_once(&rig);
        }
        let saved = saved_choice(&rig).expect("saved");
        assert_eq!((&saved["provider"], &saved["takes"]), (&json!("directml"), &json!([137, 206, 163, 146])));
        take_once(&rig);
        let saved = saved_choice(&rig).expect("saved");
        assert_eq!((&saved["provider"], &saved["takes"]), (&json!("cpu"), &json!([])));
        assert_eq!(saved["scores"], json!({ "cpu": 141, "directml": 60 }), "the calibration is kept");

        // The next pre-warm names CPU, which unloads the DirectML copy.
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        let mut expected = vec!["warm auto", "warm directml"];
        expected.extend(["transcribe directml"; 6]);
        expected.push("warm cpu");
        assert_eq!(providers(&rig), expected);
        // And the next start goes straight to CPU.
        rig.restart(&env);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig)[expected.len()..], ["warm cpu"]);
    }

    #[test]
    fn a_press_after_the_prewarm_sends_no_warm_until_the_worker_restarts() {
        let mut rig = Rig::new("prewarm-then-press", &[("FAKE_VOICE_ROUTED", "directml")], FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        press(&rig);
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        press(&rig);
        rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        let take = rig.actions()[4..].to_vec();
        assert_eq!(take[0], "stream-start");
        assert!(!take.contains(&"warm".to_string()), "already loaded: {take:?}");
        assert_eq!(&take[take.len() - 2..], ["stream-stop", "transcribe"]);
        assert_eq!(providers(&rig), ["warm auto", "warm directml", "transcribe directml"]);

        // A new worker has nothing loaded: a press before the next poll warms as before.
        let marker = rig.scratch.0.join("crashed-once");
        assert!(rig.host.engine.request(json!({ "action": "crash-once", "marker": marker.to_str().expect("utf-8") })).is_ok());
        press(&rig);
        rig.wait_for("live words", |view| view.phase == DictationPhase::Listening && !view.live_text.is_empty());
        press(&rig);
        rig.wait_for("the second result", |view| view.phase == DictationPhase::Result);
        assert_eq!(providers(&rig)[3..], ["warm directml", "transcribe directml"]);
    }

    #[test]
    fn a_press_during_the_prewarm_queues_behind_it_and_never_waits_for_it() {
        let mut rig = Rig::new("prewarm-press", &[("FAKE_VOICE_WARM_MS", "800")], FakeSource::new(), true);
        arm(&mut rig);
        let pressed = Instant::now();
        press(&rig);
        assert!(pressed.elapsed() < Duration::from_millis(500), "the press waited {:?}", pressed.elapsed());
        assert_eq!(rig.host.dictation.view().phase, DictationPhase::Listening);
        // The pre-warm ends while the take listens and leaves its live session alone.
        assert_eq!(prewarmed(&rig), None, "stopped short of the live model");
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        let starts = rig.actions().iter().filter(|action| *action == "stream-start").count();
        assert_eq!(starts, 1, "only the take's session: {:?}", rig.actions());
        press(&rig);
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        assert_eq!(done.last_result.expect("result").text, "hello from the fake voice worker");
        // After the take, the next poll finishes the job.
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
    }

    #[test]
    fn a_worker_restarted_while_armed_is_warmed_again() {
        let mut rig = Rig::new("prewarm-restart", &[], FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        let first = rig.host.engine.worker();
        let marker = rig.scratch.0.join("crashed-once");
        let restarted = rig.host.engine.request(json!({ "action": "crash-once", "marker": marker.to_str().expect("utf-8") }));
        assert_eq!(restarted.expect("answered by a new worker")["restarted"], true);
        assert_ne!(rig.host.engine.worker(), first);
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        // The choice is kept for the run: the new worker loads only its copy.
        assert_eq!(rig.actions()[4..], ["crash-once", "crash-once", "warm", "stream-start", "stream-stop"]);
        assert_eq!(providers(&rig), ["warm auto", "warm cpu", "warm cpu"]);
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn another_app_owning_dictation_stops_the_worker_at_once_and_take_over_warms_it_again() {
        let mut rig = Rig::new("prewarm-foreign", &[], FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert!(rig.host.engine.is_running());
        let shared = rig.scratch.0.join("shared");
        crate::state::tests::foreign_lock(&shared, std::process::id());
        assert!(rig.host.poll_seat(), "disarmed");
        assert!(!rig.host.hotkey.is_armed());
        // At once: the idle stop is five minutes away.
        wait_until("the worker to stop", || !rig.host.engine.is_running());
        assert!(!rig.host.poll_seat());
        thread::sleep(Duration::from_millis(200));
        assert!(!rig.host.engine.is_running(), "nothing loads it while another app owns dictation");
        let before = rig.actions().len();

        // Take over: armed and warmed again, on a new worker.
        assert_eq!(rig.host.take_over(), Ok(()));
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert!(rig.host.engine.is_running());
        assert_eq!(rig.actions()[before..], ["warm", "stream-start", "stream-stop"]);
    }

    #[test]
    fn the_worker_stays_up_while_armed_and_idles_out_when_nothing_is() {
        let mut rig = Rig::new("prewarm-idle", &[], FakeSource::new(), true);
        let log = rig.log.to_str().expect("utf-8").to_string();
        rig.host.engine = Arc::new(fake_engine(&[("FAKE_VOICE_LOG", log.as_str())], Duration::from_millis(300), REPLY_TIMEOUT));
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        let worker = rig.host.engine.worker();
        thread::sleep(Duration::from_millis(1_200));
        assert_eq!(rig.host.engine.worker(), worker, "no idle stop while armed");

        // Window only: the system refused the combination, so nothing is armed.
        use crate::hotkey::{tests::FakeRegistrar, Hotkey};
        let mut rig = Rig::new("prewarm-window-only", &[], FakeSource::new(), true);
        let log = rig.log.to_str().expect("utf-8").to_string();
        // Longer than a live-words chunk (320 ms), so the take itself never idles out.
        rig.host.engine = Arc::new(fake_engine(&[("FAKE_VOICE_LOG", log.as_str())], Duration::from_secs(1), REPLY_TIMEOUT));
        let fake = FakeRegistrar::default();
        let shortcut = crate::hotkey::parse(&rig.host.current_settings().hotkey).expect("shortcut").into_string();
        fake.refuse.lock().expect("refuse").push(shortcut);
        rig.host.hotkey = Hotkey::new(Box::new(fake));
        assert!(!rig.host.poll_seat());
        assert!(!rig.host.hotkey.is_armed());
        take_once(&rig);
        assert!(rig.actions().contains(&"warm".to_string()), "the take warms as before");
        wait_until("the idle stop", || !rig.host.engine.is_running());
    }

    #[test]
    fn a_prewarm_refused_for_memory_is_tried_again_quietly_after_the_interval() {
        let mut rig = Rig::new("prewarm-memory", &[("FAKE_VOICE_LOW_MEMORY", "warm:2")], FakeSource::new(), true);
        rig.host.warmup = Arc::new(Warmup::new(Duration::from_millis(400)));
        arm(&mut rig);
        assert!(matches!(prewarmed(&rig), Some(Warmth::LowMemory(_))), "{:?}", rig.actions());
        let view = rig.host.dictation.view();
        assert_eq!((view.phase, view.error_message), (DictationPhase::Idle, None), "quietly");
        assert!(!rig.host.poll_seat());
        assert_eq!(rig.actions(), ["warm"], "not again before the interval");

        // A take meanwhile behaves as before: its own warm is refused, the
        // card says so while listening, and the final pass still runs.
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("the memory line", |view| view.error_message.as_deref() == Some("memory_low"));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        assert_eq!(done.error_message, None);

        thread::sleep(Duration::from_millis(400));
        assert!(!rig.host.poll_seat());
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert_eq!(providers(&rig), ["warm auto", "warm auto", "transcribe auto", "warm auto", "warm cpu"]);
    }

    #[test]
    fn a_take_running_when_lite_starts_finishes_before_mini_stands_aside() {
        let mut rig = Rig::new("rank-take", &[], FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        write_lite(&rig.host.automater_home, std::process::id(), std::time::SystemTime::now());
        assert!(!rig.host.poll_seat(), "the take goes on");
        assert!(rig.host.hotkey.is_armed() && rig.lock_path().exists());
        assert_eq!(rig.host.dictation.view().phase, DictationPhase::Listening);
        rig.host.stop_take();
        let done = rig.wait_for("the result", |view| view.phase == DictationPhase::Result);
        assert!(done.last_result.is_some(), "the take kept its words");
        assert!(rig.host.poll_seat(), "then Mini stands aside");
        assert!(!rig.host.hotkey.is_armed() && !rig.lock_path().exists());
    }

    #[test]
    fn standing_aside_for_lite_stops_the_worker_at_once() {
        let mut rig = Rig::new("rank-engine", &[], FakeSource::new(), true);
        arm(&mut rig);
        assert_eq!(prewarmed(&rig), Some(Warmth::Warm));
        assert!(rig.host.engine.is_running());
        write_lite(&rig.host.automater_home, std::process::id(), std::time::SystemTime::now());
        assert!(rig.host.poll_seat(), "stood aside");
        // At once: the idle stop is five minutes away.
        wait_until("the worker to stop", || !rig.host.engine.is_running());
        assert!(!rig.host.poll_seat());
        thread::sleep(Duration::from_millis(200));
        assert!(!rig.host.engine.is_running(), "nothing loads it while Mini waits");
    }

    #[test]
    fn live_words_split_into_final_and_tentative_at_a_word_break() {
        let mut words = LiveWords::default();
        assert!(words.update("hello", false));
        assert_eq!(words.shown, (String::new(), "hello".into()));
        assert!(words.update("hello wor", false));
        assert!(words.update("hello world", false));
        // The last three agree on "hello wor"; the cut goes back to the word break.
        assert_eq!(words.shown, ("hello".into(), "world".into()));
        assert!(!words.update("hello world", false), "nothing new to show");
        words.update("hello world and", false);
        assert_eq!(words.shown, ("hello world".into(), "and".into()));
        // A revised tail never pulls the final words back.
        words.update("hello world an", false);
        words.update("hello world", false);
        assert_eq!(words.shown.0, "hello world");
        // An endpoint makes everything so far final.
        words.update("hello world then more", true);
        assert_eq!(words.shown, ("hello world then more".into(), String::new()));
        words.update("hello world then more again", false);
        assert_eq!(words.shown, ("hello world then more".into(), "again".into()));

        let mut accents = LiveWords::default();
        for text in ["héllo wö", "héllo wör", "héllo wörld 👋"] {
            accents.update(text, false);
        }
        assert_eq!(accents.shown, ("héllo".into(), "wörld 👋".into()));
    }

    #[test]
    fn pill_origin_pastes_while_window_and_pad_origins_do_not() {
        let target = paste::Target { window: 0x1234, process_id: 4_242 };
        assert!(!Origin::Window.pastes());
        assert!(!Origin::Pad.pastes());
        assert!(Origin::Pill { target }.pastes());
        assert!(should_learn_corrections(None, VoiceLens::Raw));
        assert!(!should_learn_corrections(Some("my sig"), VoiceLens::Raw));
        assert!(!should_learn_corrections(None, VoiceLens::Clean));
    }

    #[test]
    fn take_applies_spoken_snippets_and_voice_lens_and_records_provenance_without_touching_clipboard() {
        let (_, final_clip, writes, reads) = paste::mock_clipboard::with(Some("untouched"), false, || {
            let rig = Rig::new(
                "take-lens-snippet",
                &[("FAKE_VOICE_TRANSCRIPT", "um my intro, the the build is ready")],
                FakeSource::new(),
                true,
            );
            rig.host
                .dictionary
                .upsert(crate::dictionary::Edit {
                    id: None,
                    spoken: "my intro".into(),
                    preferred: "hi team".into(),
                    kind: Some(crate::dictionary::EntryKind::Snippet),
                })
                .expect("snippet");
            rig.host.settings.lock().expect("settings").voice_lens = VoiceLens::Clean;
            take_once(&rig);

            let take = rig.host.dictation.view().last_result.expect("result");
            assert_eq!(take.text, "Hi team, the build is ready.");
            assert_eq!(take.raw_text.as_deref(), Some("um my intro, the the build is ready"));
            assert_eq!(take.dictionary_text.as_deref(), Some("um hi team, the the build is ready"));
            assert_eq!(take.snippet_triggered.as_deref(), Some("my intro"));
            assert_eq!(take.lens, Some(VoiceLens::Clean));
            assert!(take.ts.is_some());

            // Retroactive reformat switches to Bullets PRESERVING snippet expansion ("Hi team")
            // and updates the on-disk ledger by take.id without writing to the clipboard!
            rig.host.reformat_last_take(VoiceLens::Bullets, false).expect("reformat");
            let reformatted = rig.host.dictation.view().last_result.expect("reformatted");
            assert_eq!(reformatted.id, take.id);
            assert_eq!(reformatted.lens, Some(VoiceLens::Bullets));
            assert_eq!(reformatted.text, "- Hi team\n- The build is ready");
            assert_eq!(reformatted.raw_text.as_deref(), Some("um my intro, the the build is ready"));
            assert_eq!(
                reformatted.dictionary_text.as_deref(),
                Some("um hi team, the the build is ready")
            );
            assert_eq!(reformatted.snippet_triggered.as_deref(), Some("my intro"));
            let ledger_reformatted = rig.host.activity.recent_takes(1);
            assert_eq!(ledger_reformatted[0].text, "- Hi team\n- The build is ready");

            // Undo snippet reverts text & dictionary_text back to raw_text, clears snippet_triggered,
            // and updates the ledger cleanly.
            rig.host.undo_last_snippet(false).expect("undo");
            let undone = rig.host.dictation.view().last_result.expect("undone");
            assert_eq!(undone.text, "um my intro, the the build is ready");
            assert_eq!(undone.dictionary_text.as_deref(), Some("um my intro, the the build is ready"));
            assert_eq!(undone.snippet_triggered, None);
            assert_eq!(undone.lens, Some(VoiceLens::Raw));
            let ledger_undone = rig.host.activity.recent_takes(1);
            assert_eq!(ledger_undone[0].text, "um my intro, the the build is ready");
            assert_eq!(ledger_undone[0].snippet_triggered, None);

            // Second undo when snippet_triggered is None is a clean no-op (does not alter text).
            rig.host.reformat_last_take(VoiceLens::Clean, false).expect("clean");
            let cleaned_text = rig.host.dictation.view().last_result.unwrap().text;
            rig.host.undo_last_snippet(false).expect("noop undo");
            assert_eq!(rig.host.dictation.view().last_result.unwrap().text, cleaned_text);
        });
        assert_eq!(final_clip.as_deref(), Some("untouched"));
        assert_eq!(writes, 0, "preview-first reformat/undo must never write clipboard");
        assert_eq!(reads, 0, "non-clipboard snippet must never read clipboard");
    }

    #[test]
    fn cancel_during_transcription_aborts_without_pasting_or_saving() {
        // Delay warm/transcribe slightly so we can reliably cancel while in Transcribing phase.
        let rig = Rig::new("cancel-transcribing", &[("FAKE_VOICE_WARM_MS", "500")], FakeSource::new(), true);
        assert_eq!(rig.start(), Ok(()));
        thread::sleep(Duration::from_millis(120));
        rig.host.stop_take();
        rig.wait_for("transcribing", |view| view.phase == DictationPhase::Transcribing);
        rig.host.cancel_take();
        let idle = rig.wait_for("idle after cancel", |view| view.phase == DictationPhase::Idle && !rig.host.dictation.is_busy());
        assert!(idle.last_result.is_none());
        assert!(rig.history().is_empty(), "cancelled transcription must never save to history");
    }

    #[test]
    fn pad_capture_armed_suppresses_external_paste_and_appends_to_note_respecting_limit() {
        let rig = Rig::new("pad-capture-routing", &[("FAKE_VOICE_TRANSCRIPT", "first catch pad idea")], FakeSource::new(), true);
        rig.host.set_pad_capture_armed(true);
        assert!(rig.host.snapshot().pad_capture_armed);

        // Even with a Pill origin, pad_capture_armed suppresses paste and routes to Catch Pad!
        let target = paste::Target { window: 0x1234, process_id: 4_242 };
        let notified = Arc::clone(&rig.notified);
        rig.host
            .start_take_with_origin(
                Arc::new(move || { notified.fetch_add(1, Ordering::SeqCst); }),
                Origin::Pill { target },
            )
            .expect("start");
        let listening = rig.host.dictation.view();
        assert!(!listening.will_paste, "pad capture must report will_paste=false");
        rig.wait_for("live", |v| !v.live_text.is_empty());
        rig.host.stop_take();
        let done = rig.wait_for("result", |v| v.phase == DictationPhase::Result);
        let take = done.last_result.expect("take");
        assert!(!take.inserted, "external paste must be suppressed");
        assert_eq!(take.routed_to_pad, Some(true));
        assert_eq!(rig.host.current_settings().note, "first catch pad idea");

        // Second take appends with newline separator cleanly.
        take_once(&rig);
        assert_eq!(rig.host.current_settings().note, "first catch pad idea\nfirst catch pad idea");

        // Exceeding MAX_NOTE_BYTES rejects cleanly without corrupting existing note.
        let near_max = "x".repeat(crate::settings::MAX_NOTE_BYTES - 5);
        rig.host
            .set_settings(serde_json::from_value(json!({ "note": near_max })).unwrap())
            .unwrap();
        assert_eq!(rig.host.append_to_pad("overflowing text"), Err("note_too_large".into()));
        assert_eq!(rig.host.current_settings().note.len(), crate::settings::MAX_NOTE_BYTES - 5);
    }

    #[test]
    fn clearing_activity_wipes_in_memory_take_and_wingsuit_and_invalidates_inflight() {
        let rig = Rig::new("clear-activity", &[], FakeSource::new(), true);
        take_once(&rig);
        assert!(rig.host.snapshot().last_result.is_some());
        assert!(rig.host.snapshot().last_take_preview.is_some());

        rig.host.purge_history().expect("purge");
        let after_purge = rig.host.snapshot();
        assert!(after_purge.last_result.is_none());
        assert!(after_purge.last_take_preview.is_none());
        assert!(after_purge.last_take_id.is_none());
        assert!(after_purge.last_take_at.is_none());
        assert!(after_purge.recent_takes.is_empty());

        // Clearing all activity also clears Wingsuit recent tasks and undo depth.
        rig.host.wingsuit.accept_disclosure().unwrap();
        rig.host.wingsuit.set_mode(automater_wingsuit_core::ExecutionMode::Drive).unwrap();
        let _ = rig.host.wingsuit.run_utterance("scroll down").unwrap();
        assert!(!rig.host.snapshot().wingsuit.recent_tasks.is_empty());
        assert_eq!(rig.host.snapshot().wingsuit.undo_depth, 1);

        rig.host.clear_all_activity().expect("clear all");
        let after_clear = rig.host.snapshot();
        assert!(after_clear.last_result.is_none());
        assert!(after_clear.wingsuit.recent_tasks.is_empty());
        assert_eq!(after_clear.wingsuit.undo_depth, 0);

        // An in-flight take whose activity_generation was invalidated by purge/clear
        // must never repopulate `last_result` or on-disk history when it finishes.
        assert_eq!(rig.start(), Ok(()));
        rig.wait_for("live words", |view| !view.live_text.is_empty());
        rig.host.purge_history().expect("purge in-flight");
        rig.host.stop_take();
        rig.wait_for("in-flight settled", |view| {
            view.phase == DictationPhase::Idle && !rig.host.dictation.is_busy()
        });
        assert!(rig.host.snapshot().last_result.is_none());
        assert!(rig.history().is_empty());
    }

    #[test]
    fn private_mode_suppresses_disk_history_clipboard_reads_and_pad_writes() {
        let (_, final_clip, writes, reads) =
            paste::mock_clipboard::with(Some("super-secret-clipboard"), false, || {
                let rig = Rig::new(
                    "private-mode-suppression",
                    &[("FAKE_VOICE_TRANSCRIPT", "check my link")],
                    FakeSource::new(),
                    true,
                );
                rig.host
                    .dictionary
                    .upsert(crate::dictionary::Edit {
                        id: None,
                        spoken: "my link".into(),
                        preferred: "URL={{clipboard}}".into(),
                        kind: Some(crate::dictionary::EntryKind::Snippet),
                    })
                    .expect("snippet");
                rig.host.set_pad_capture_armed(true);
                rig.host.set_private_mode(true);
                assert!(rig.host.snapshot().private_mode);

                take_once(&rig);

                // In-memory result exists with PrivateMode warning, NOT persisted to disk ledger or Pad!
                let snap = rig.host.snapshot();
                let take = snap.last_result.expect("in-memory result");
                assert_eq!(
                    take.snippet_warning,
                    Some(crate::dictionary::SnippetWarning::PrivateMode)
                );
                assert!(!take.text.contains("super-secret-clipboard"));
                assert_eq!(take.routed_to_pad, None);
                assert!(rig.history().is_empty(), "private take must NEVER write to disk ledger");
                assert!(
                    rig.host.current_settings().note.is_empty(),
                    "private take must NEVER persist to Catch Pad settings.note"
                );
                assert!(
                    snap.last_latency.is_some(),
                    "pure local latency timings recorded in memory"
                );
                // Clearing activity wipes last_latency too.
                rig.host.purge_history().expect("purge");
                assert!(rig.host.snapshot().last_latency.is_none());
            });
        assert_eq!(final_clip.as_deref(), Some("super-secret-clipboard"));
        assert_eq!(reads, 0, "private mode must NEVER read OS clipboard");
        assert_eq!(writes, 0);
    }

    #[test]
    fn take_latency_records_local_timings_cold_model_and_hints_and_clears_on_purge() {
        let cold = build_take_latency(12, Some(180), 2_600, 15, 2_700, false, false);
        assert!(cold.cold_model);
        assert_eq!(cold.hint.as_deref(), Some("Cold speech model warm-up"));

        let fallback_paste = build_take_latency(10, Some(150), 300, 20, 340, true, false);
        assert!(!fallback_paste.cold_model);
        assert_eq!(fallback_paste.hint.as_deref(), Some("Paste fell back to clipboard"));

        let cpu_fb = build_take_latency(10, None, 400, 5, 420, false, true);
        assert!(!cpu_fb.cold_model);
        assert_eq!(cpu_fb.hint.as_deref(), Some("CPU fallback active"));

        let fast = build_take_latency(8, Some(110), 220, 4, 240, false, false);
        assert!(!fast.cold_model);
        assert_eq!(fast.hint, None);

        // Live fake worker take populates MiniState.lastLatency and clears on clear_all_activity.
        let rig = Rig::new("take-latency-e2e", &[], FakeSource::new(), true);
        take_once(&rig);
        let snap = rig.host.snapshot();
        let latency = snap.last_latency.as_ref().expect("latency recorded");
        assert!(latency.first_partial_ms.is_some());
        let json = serde_json::to_value(&snap).expect("json");
        assert!(json["lastLatency"]["micOpenMs"].is_u64());
        assert!(json["lastLatency"]["transcribeMs"].is_u64());
        assert!(json["lastLatency"]["totalMs"].is_u64());

        rig.host.clear_all_activity().expect("clear");
        assert!(rig.host.snapshot().last_latency.is_none());
    }

    #[test]
    fn per_app_voice_profile_drives_effective_lens_during_dictation() {
        let rig = Rig::new(
            "per-app-lens-dictation",
            &[("FAKE_VOICE_TRANSCRIPT", "first item, second item")],
            FakeSource::new(),
            true,
        );
        // Global lens is Raw; save Bullets profile specifically for `notion`.
        rig.host.set_app_voice_profile("Notion.exe", Some(VoiceLens::Bullets)).expect("save profile");
        rig.host.set_active_app_for_test(paste::classify_app("notion"));
        assert_eq!(rig.host.effective_lens(), VoiceLens::Bullets);
        assert_eq!(rig.host.snapshot().effective_lens, VoiceLens::Bullets);

        take_once(&rig);
        let take = rig.host.dictation.view().last_result.expect("take");
        assert_eq!(take.lens, Some(VoiceLens::Bullets));
        assert_eq!(take.text, "- First item\n- Second item");

        // Clearing profile falls back cleanly to global settings.voice_lens (Raw).
        rig.host.set_app_voice_profile("notion", None).expect("clear profile");
        assert_eq!(rig.host.effective_lens(), VoiceLens::Raw);
        assert_eq!(rig.host.snapshot().effective_lens, VoiceLens::Raw);
    }

    #[test]
    fn dictation_lifecycle_plays_start_stop_and_error_alert_cues_when_enabled() {
        use crate::speech::{tests::FakeSink, AlertCue, Speech, ALERT_CUE_RATE};

        let mut rig = Rig::new("dictation-alert-cues", &[], FakeSource::new(), true);
        let sink = Arc::new(FakeSink::default());
        let speech_engine = Arc::new(Engine::start(crate::engine::EngineConfig {
            locate: Box::new(|| None),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        }));
        rig.host.speech = Arc::new(Speech::start(
            speech_engine,
            Arc::clone(&sink) as Arc<dyn crate::speech::AudioSink>,
            rig.host.dictation.busy_flag(),
        ));

        take_once(&rig);
        let played = sink.wait_for(2);
        let start_sig = (
            (ALERT_CUE_RATE as usize * AlertCue::DictationStart.duration_ms()) / 1_000,
            ALERT_CUE_RATE,
            AlertCue::DictationStart.volume(),
        );
        let stop_sig = (
            (ALERT_CUE_RATE as usize * AlertCue::DictationStop.duration_ms()) / 1_000,
            ALERT_CUE_RATE,
            AlertCue::DictationStop.volume(),
        );
        assert_eq!(played[0], start_sig);
        assert_eq!(played[1], stop_sig);

        // When audioAlerts is disabled, taking dictation plays no additional cues.
        rig.host
            .set_settings(serde_json::from_value(json!({ "audioAlerts": false })).expect("patch"))
            .expect("disable alerts");
        take_once(&rig);
        thread::sleep(Duration::from_millis(80));
        assert_eq!(sink.played().len(), 2);

        // Re-enabled + missing models failure plays AlertCue::Error.
        let mut fail_rig = Rig::new("dictation-alert-error", &[], FakeSource::new(), false);
        let fail_sink = Arc::new(FakeSink::default());
        let fail_engine = Arc::new(Engine::start(crate::engine::EngineConfig {
            locate: Box::new(|| None),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        }));
        fail_rig.host.speech = Arc::new(Speech::start(
            fail_engine,
            Arc::clone(&fail_sink) as Arc<dyn crate::speech::AudioSink>,
            fail_rig.host.dictation.busy_flag(),
        ));
        assert_eq!(fail_rig.start(), Err("models_missing".into()));
        let err_played = fail_sink.wait_for(1);
        assert_eq!(
            err_played,
            [(
                (ALERT_CUE_RATE as usize * AlertCue::Error.duration_ms()) / 1_000,
                ALERT_CUE_RATE,
                AlertCue::Error.volume(),
            )]
        );
    }
}
