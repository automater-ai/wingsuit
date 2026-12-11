// SPDX-License-Identifier: MPL-2.0
//! `MiniState`, the one snapshot the webview renders (shapes mirror
//! `src/contracts/ipc.ts`), and the host that builds it.

use crate::{
    calibration::{Calibration, ChoiceKey},
    capture::{AudioSource, CpalSource},
    chats::{ChatsStore, ChatsSummary},
    activity::{ActivityStore, AgentLine},
    dictation::{Dictation, Notify, Origin, Prewarm, TakeSetup, Warmup},
    downloads::{DownloadSetup, Downloader, Downloads, Fetch, NoFetch},
    engine::{self, Engine},
    hooks_installer,
    hotkey::{self, Hotkey, KeyEvent, NoRegistrar, Press},
    paths,
    presence::{self, Presence, Ranked},
    settings::{self, Settings, SettingsPatch},
    usage::{self, MiniUsage, UsageHttp, UsagePoller},
    speak::{self, OnSpeak, SpeakServer},
    speech::{CpalSink, Line, NoSink, Speech, TEST_LINE},
};
use automater_dictation::owner_lock::{
    read_lock, AppIdentity, DictationOwner, OwnerSeat, SharedPaths, DICTATION_OWNER_LOCK_FILE,
};
use automater_voice_models::{
    default_voice_model_catalog,
    download::{entry_total_bytes, resolve_voice_model_ready},
    resolve_default_voice_models_dir,
    resolve_models_dir, voice_model_mirror_url, VoiceModelCatalogCapabilities, VoiceModelCatalogEntry,
    VoiceModelCatalogFile, DEFAULT_STT_MODEL_ID, KOKORO_TTS_MODEL_ID, STREAMING_STT_MODEL_ID,
    VOICE_MODELS_POINTER_FILE,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{mpsc::Receiver, Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

pub const MINI_APP: AppIdentity = AppIdentity {
    app_id: "ai.automater.mini",
    owner_label: "Automater Mini",
};

/// Copied from `KOKORO_VOICE_IDS` in crates/automater-voice/src/lib.rs; the
/// speaker id is the index, and the worker falls back to index 3
/// (`settings::DEFAULT_VOICE`).
pub const KOKORO_VOICE_IDS: [&str; 28] = [
    "af_alloy", "af_aoede", "af_bella", "af_heart", "af_jessica", "af_kore",
    "af_nicole", "af_nova", "af_river", "af_sarah", "af_sky",
    "am_adam", "am_echo", "am_eric", "am_fenrir", "am_liam", "am_michael",
    "am_onyx", "am_puck", "am_santa", "bf_alice", "bf_emma", "bf_isabella",
    "bf_lily", "bm_daniel", "bm_fable", "bm_george", "bm_lewis",
];

const SILERO_VAD_MODEL_ID: &str = "silero-vad-v5";
/// Same sidecar Lite writes after a verified download.
const DOWNLOAD_HASH_SUFFIX: &str = ".sha256";
/// How long Mini leaves a free seat to Lite or Desktop before it takes it back.
const YIELD_WAIT: Duration = Duration::from_secs(10);

/// The three first-run models, with the names and purposes the window shows.
pub(crate) const FIRST_RUN_MODELS: [(&str, &str, &str); 3] = [
    (DEFAULT_STT_MODEL_ID, "Parakeet TDT 0.6b v3", "Turns your speech into text"),
    (STREAMING_STT_MODEL_ID, "Streaming Zipformer", "Shows live words while you speak"),
    (SILERO_VAD_MODEL_ID, "Silero VAD", "Hears where speech starts and stops"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DictationPhase {
    Idle,
    Listening,
    Transcribing,
    Result,
    Error,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Take {
    pub id: String,
    pub text: String,
    pub at: String,
    pub engine: String,
    pub model: String,
    pub inserted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<bool>,
}

/// The OS Mini runs on, so the window can name OS-specific settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Linux
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    This,
    Foreign,
    None,
    Ambiguous,
}

/// Whether the hotkey is heard: `shared` is heard while another app reacts
/// to the same keys (Windows), `refused` is the system's no to the saved
/// combination, `standby` is any other silence (another app owns dictation,
/// or nothing tried yet).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyState {
    Armed,
    Shared,
    Refused,
    Standby,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerState {
    pub owner: Owner,
    pub owner_label: Option<String>,
    pub can_take_over: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileState {
    Missing,
    Downloading,
    Paused,
    Ready,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFileState {
    pub id: String,
    pub name: String,
    pub purpose: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub state: FileState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsState {
    pub ready: bool,
    pub models_dir: String,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub paused: bool,
    pub files: Vec<ModelFileState>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointState {
    pub listening: bool,
    pub address: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookProject {
    pub path: String,
    pub name: String,
    pub hooks_installed: u32,
}

/// Kokoro, the voice talk back speaks with.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelState {
    pub state: FileState,
    pub total_bytes: u64,
    pub done_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TalkBackState {
    pub enabled: bool,
    pub voice: String,
    pub voices: Vec<String>,
    pub endpoint: EndpointState,
    pub projects: Vec<HookProject>,
    pub voice_model: VoiceModelState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mic {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniState {
    pub version: String,
    pub official: bool,
    pub updates_available: bool,
    pub phase: DictationPhase,
    pub live_text: String,
    /// The not-yet-final tail of the live words, drawn after `live_text`.
    pub live_tentative: String,
    /// The running take will paste where the user was typing (a hotkey take
    /// on Windows); otherwise it stays in the window.
    pub will_paste: bool,
    pub elapsed_ms: u64,
    pub last_result: Option<Take>,
    pub error_message: Option<String>,
    pub owner: OwnerState,
    pub models: ModelsState,
    pub settings: Settings,
    pub dictionary: Vec<crate::dictionary::Entry>,
    pub correction_learning_supported: bool,
    pub talk_back: TalkBackState,
    pub mics: Vec<Mic>,
    pub platform: Platform,
    pub hotkey_state: HotkeyState,
    /// Set while the window is the bar (`bar.rs`).
    pub bar: Option<crate::bar::BarState>,
    pub activity_revision: u64,
    pub usage: MiniUsage,
    pub chats: ChatsSummary,
}

/// Everything behind the commands. Base paths come in from the caller, so
/// tests run against temp dirs only.
pub struct MiniHost {
    pub app_data_dir: PathBuf,
    pub shared: SharedPaths,
    pub default_models_dir: PathBuf,
    pub version: String,
    pub settings: Arc<Mutex<Settings>>,
    pub dictionary: Arc<crate::dictionary::Dictionary>,
    corrections: Arc<crate::corrections::Learning>,
    /// Held while the hotkey is armed, and for the length of a take from the
    /// window (Lite's listener and in-app take rules); taken over only when
    /// the user asks.
    pub seat: Arc<OwnerSeat>,
    pub hotkey: Hotkey,
    /// Serializes arming, Take over and Settings changes. Never held by the
    /// event-loop thread, which registering waits for.
    arming: Mutex<()>,
    /// Lite and Desktop outrank Mini: whom it stands aside for.
    rank: Mutex<Rank>,
    /// What the presence files and the wait are read against (a test sets its own).
    pub clock: Box<dyn Fn() -> SystemTime + Send + Sync>,
    pub engine: Arc<Engine>,
    /// The worker binary the engine starts, looked up again at each call
    /// (none in a test host until the test names one): a saved `auto`
    /// choice holds for that binary only.
    pub worker_binary: Box<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    pub audio: Arc<dyn AudioSource>,
    /// The input devices as last listed (listing can be slow, so snapshots
    /// read this copy).
    pub mics: Arc<Mutex<Vec<Mic>>>,
    pub dictation: Dictation,
    /// `auto`'s choice, saved in the app data dir.
    pub calibration: Arc<Calibration>,
    /// Both models loaded before the press while the hotkey is armed.
    pub warmup: Arc<Warmup>,
    pub downloads: Downloads,
    /// Kokoro's download, apart from the first-run one.
    pub voice_download: Downloads,
    pub fetch: Arc<dyn Fetch>,
    /// `~/.automater`, where the speak endpoint file goes.
    pub automater_home: PathBuf,
    /// 45733 for the real host; a test host lets the system pick.
    pub speak_port: u16,
    /// The speak endpoint, while talk back is on.
    speak: Mutex<Option<SpeakServer>>,
    /// Talk back's queue and playback, with its own worker so a line being
    /// made never holds up a take.
    pub speech: Arc<Speech>,
    pub activity: Arc<ActivityStore>,
    /// The program the Claude Code hooks run (`automater-mini hook`); none
    /// in a test host until the test names one.
    pub mini_exe: Option<PathBuf>,
    /// What the bar's driver says for `MiniState.bar`.
    pub bar: crate::bar::BarCell,
    /// User home for provider sign-in files. Tests pass a temp dir.
    pub home: PathBuf,
    pub usage_http: Arc<dyn UsageHttp>,
    usage: Mutex<UsagePoller>,
    pub chats: Arc<ChatsStore>,
}

/// Lite and Desktop outrank Mini (decided 2026-11-13): what the seat poll
/// remembers between looks.
#[derive(Default)]
struct Rank {
    /// The user's Take over: Mini stands aside for no one for the rest of this run.
    kept: bool,
    /// Since when Mini has left the seat free, and for which app.
    waiting: Option<(SystemTime, Ranked)>,
    /// Apps that left it free for [`YIELD_WAIT`]: not stood aside for again
    /// while they stay up, unless another app holds the seat in between.
    declined: Vec<Presence>,
}

/// [`YIELD_WAIT`] has passed since `since` (a clock turned back counts as passed).
fn waited(since: SystemTime, now: SystemTime) -> bool {
    now.duration_since(since).map_or(true, |waited| waited >= YIELD_WAIT)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MiniHost {
    pub fn new(
        app_data_dir: PathBuf,
        shared: SharedPaths,
        default_models_dir: PathBuf,
        version: String,
    ) -> Self {
        let settings = crate::settings::load(&crate::settings::settings_path(&app_data_dir));
        // With no environment the home rule falls back to the app data dir.
        let automater_home = paths::resolve_automater_home(&app_data_dir, paths::Os::current(), |_| None);
        let dictation = Dictation::default();
        let calibration = Arc::new(Calibration::load(&app_data_dir));
        let speech = Arc::new(Speech::start(Arc::new(Engine::start(no_worker())), Arc::new(NoSink), dictation.busy_flag()));
        let activity = Arc::new(ActivityStore::new(app_data_dir.clone()));
        let dictionary = Arc::new(crate::dictionary::Dictionary::load(&app_data_dir));
        let corrections = Arc::new(crate::corrections::Learning::new(settings.correction_learning));
        let home = app_data_dir.clone();
        let chats = Arc::new(ChatsStore::for_test_dir(&app_data_dir));
        Self {
            app_data_dir,
            shared,
            default_models_dir,
            version,
            settings: Arc::new(Mutex::new(settings)),
            dictionary,
            corrections,
            seat: Arc::new(OwnerSeat::new(MINI_APP)),
            hotkey: Hotkey::new(Box::new(NoRegistrar)),
            arming: Mutex::new(()),
            rank: Mutex::default(),
            clock: Box::new(SystemTime::now),
            // No worker until the real host names one (tests bring a fake).
            engine: Arc::new(Engine::start(no_worker())),
            worker_binary: Box::new(|| None),
            audio: Arc::new(CpalSource),
            mics: Arc::new(Mutex::new(Vec::new())),
            dictation,
            calibration,
            warmup: Arc::default(),
            downloads: Downloads::default(),
            voice_download: Downloads::default(),
            // No network until the real host says so.
            fetch: Arc::new(NoFetch),
            automater_home,
            speak_port: 0,
            speak: Mutex::new(None),
            speech,
            activity,
            mini_exe: None,
            bar: Arc::default(),
            home,
            usage_http: Arc::new(usage::NoHttp),
            usage: Mutex::new(UsagePoller::default()),
            chats,
        }
    }

    /// Lists the input devices again (the take thread and app start do this).
    pub fn refresh_mics(&self) {
        let mics = self.audio.devices();
        if let Ok(mut current) = self.mics.lock() {
            *current = mics;
        }
    }

    /// The real host: Lite's shared dirs and default models dir for this
    /// user, and the bundled speech worker.
    pub fn for_app_data_dir(app_data_dir: PathBuf, resource_dir: Option<PathBuf>, version: String) -> Self {
        let shared =
            paths::resolve_shared_state_paths(&app_data_dir, paths::Os::current(), paths::process_env);
        let default_models_dir = resolve_default_voice_models_dir(&app_data_dir);
        let automater_home = paths::resolve_automater_home(&app_data_dir, paths::Os::current(), paths::process_env);
        let home = paths::user_home(paths::Os::current(), &paths::process_env).unwrap_or_else(|| app_data_dir.clone());
        let mut host = Self::new(app_data_dir, shared, default_models_dir, version);
        host.automater_home = automater_home;
        host.home = home;
        host.chats = Arc::new(ChatsStore::for_process());
        host.usage_http = Arc::new(usage::ReqwestHttp::new());
        host.speak_port = speak::PREFERRED_PORT;
        host.engine = Arc::new(Engine::start(bundled_worker(resource_dir.clone())));
        host.speech = Arc::new(Speech::start(
            Arc::new(Engine::start(bundled_worker(resource_dir.clone()))),
            Arc::new(CpalSink),
            host.dictation.busy_flag(),
        ));
        host.fetch = Arc::new(Downloader);
        host.mini_exe = hooks_installer::mini_executable();
        host.worker_binary = Box::new(move || bundled_worker_path(resource_dir.as_deref()));
        host
    }

    /// Writes Mini's Claude Code hooks into `project` and remembers it.
    pub fn add_hook_project(&self, project: &Path) -> Result<(), String> {
        let exe = self.mini_exe.as_deref().ok_or("hooks_not_installed")?;
        hooks_installer::install(project, exe)?;
        let path = project.to_string_lossy().into_owned();
        self.update_settings(|settings| {
            if !settings.talk_back_projects.contains(&path) {
                settings.talk_back_projects.push(path);
            }
        })
    }

    /// Remove: takes Mini's hooks out of a saved project and forgets it. A
    /// path Mini did not save is refused and left untouched.
    pub fn remove_hook_project(&self, path: &str) -> Result<(), String> {
        if !self.current_settings().talk_back_projects.iter().any(|saved| saved == path) {
            return Err("hooks_not_installed".into());
        }
        let exe = self.mini_exe.as_deref().ok_or("hooks_not_installed")?;
        hooks_installer::remove(Path::new(path), exe)?;
        self.update_settings(|settings| settings.talk_back_projects.retain(|saved| saved != path))
    }

    /// Each saved project, with how many of the three hooks it has on disk.
    fn hook_projects(&self, settings: &Settings) -> Vec<HookProject> {
        settings
            .talk_back_projects
            .iter()
            .map(|path| HookProject {
                path: path.clone(),
                name: Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone()),
                hooks_installed: self.mini_exe.as_deref().map_or(0, |exe| hooks_installer::installed(Path::new(path), exe)),
            })
            .collect()
    }

    /// Kokoro, when it is not in the models dir yet (Lite's copy counts):
    /// the progress shows on the Agents card.
    fn start_voice_download(&self, notify: Notify) {
        let models_dir = self.models_dir(&self.current_settings());
        let Some(entry) = voice_entry().filter(|_| !voice_ready(&models_dir)) else { return };
        // The run reports through the card; nobody waits for its answer.
        drop(self.voice_download.start(DownloadSetup {
            models: vec![entry],
            fetch: Arc::clone(&self.fetch),
            models_dir,
            shared: self.shared.clone(),
            notify,
        }));
    }

    /// Test speak: "This is how your agents will sound." in the chosen voice.
    /// Without the voice it answers `voice_missing`, and with talk back on it
    /// tries the download again.
    pub fn talk_back_test(&self, notify: Notify) -> Result<(), String> {
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        if !voice_ready(&models_dir) {
            if settings.talk_back_enabled {
                self.start_voice_download(notify);
            }
            return Err("voice_missing".into());
        }
        self.speech.say(Line {
            text: TEST_LINE.into(),
            voice: settings.talk_back_voice,
            volume: 1.0,
            model_dir: models_dir.join(KOKORO_TTS_MODEL_ID),
        });
        Ok(())
    }

    /// Start (FirstRun board): the missing models, one after another. The
    /// receiver answers when the run ends; `None` while one is running.
    pub fn start_downloads(&self, notify: Notify) -> Option<Receiver<Result<(), String>>> {
        self.downloads.start(DownloadSetup {
            models: FIRST_RUN_MODELS.iter().filter_map(|(id, _, _)| first_run_entry(id)).collect(),
            fetch: Arc::clone(&self.fetch),
            models_dir: self.models_dir(&self.current_settings()),
            shared: self.shared.clone(),
            notify,
        })
    }

    /// Both speech models are installed (read from disk); Silero is not needed.
    pub fn models_ready(&self) -> bool {
        models_state(&self.models_dir(&self.current_settings())).ready
    }

    /// The mic control: starts a take with the current settings.
    pub fn start_take(&self, notify: Notify) -> Result<(), String> {
        self.begin_take(notify, Origin::Window)
    }

    fn begin_take(&self, notify: Notify, origin: Origin) -> Result<(), String> {
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        self.dictation.start(TakeSetup {
            engine: Arc::clone(&self.engine),
            audio: Arc::clone(&self.audio),
            mics: Arc::clone(&self.mics),
            seat: Arc::clone(&self.seat),
            seat_held: Arc::clone(&self.hotkey.armed),
            shared: self.shared.clone(),
            activity: Arc::clone(&self.activity),
            activity_generation: self.activity.take_generation(),
            dictionary: Arc::clone(&self.dictionary),
            correction_session: self.corrections.next_take(),
            models_ready: models_state(&models_dir).ready,
            choice_key: self.choice_key(&models_dir),
            models_dir,
            provider: settings.engine_provider,
            calibration: Arc::clone(&self.calibration),
            warmup: Arc::clone(&self.warmup),
            mic_device_id: settings.mic_device_id,
            origin,
            notify,
        })
    }

    pub fn stop_take(&self) {
        self.dictation.stop();
    }

    pub fn cancel_take(&self) {
        self.dictation.cancel();
    }

    /// One key change from the hotkey worker, in the order the keys came.
    pub fn on_key(&self, key: KeyEvent, notify: Notify) {
        let mode = self.current_settings().hotkey_mode;
        match hotkey::press_action(mode, key.state, self.dictation.view().phase) {
            Some(Press::Start) => {
                if let Err(code) = self.begin_take(Arc::clone(&notify), Origin::Hotkey { target: key.target }) {
                    eprintln!("[mini] hotkey: no take: {code}");
                    self.dictation.show_refusal(&code);
                    notify();
                }
            }
            Some(Press::Stop) => self.stop_take(),
            None => {}
        }
    }

    /// The 2 s owner poll, and start-up: arms the hotkey while the seat is
    /// free or Mini's, disarms it (and stops the heartbeat) while another live
    /// app owns it, stands aside while Lite or Desktop runs, and keeps the
    /// engine warm while armed. True when it armed or disarmed.
    pub fn poll_seat(&self) -> bool {
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        let owner = self.seat.owner_at(&self.shared);
        let armed = self.hotkey.is_armed();
        let outranked = self.outranked_by(owner.as_ref().ok().copied());
        let acted = match (owner, outranked) {
            (Ok(DictationOwner::ThisApp | DictationOwner::None), Some(app)) => self.stand_aside(app),
            (Ok(DictationOwner::ThisApp), None) if armed => {
                // Another app may have taken (or let go of) the same keys.
                self.hotkey.recheck_shared();
                false
            }
            (Ok(DictationOwner::ThisApp | DictationOwner::None), None) => self.arm_hotkey().is_ok(),
            _ if armed => {
                self.hotkey.disarm();
                self.seat.stop_heartbeat();
                eprintln!("[mini] hotkey: another app owns dictation; the hotkey is off");
                self.release_engine();
                true
            }
            _ => {
                // Standing by: an earlier refusal no longer describes the hotkey.
                self.hotkey.disarm();
                self.release_engine();
                false
            }
        };
        self.keep_warm();
        acted
    }

    /// The higher-ranked app Mini stands aside for now, if any. Another live
    /// app holding the seat clears what Mini declined; a free seat left alone
    /// for [`YIELD_WAIT`] declines the apps that left it.
    fn outranked_by(&self, owner: Option<DictationOwner>) -> Option<Ranked> {
        let mut rank = lock(&self.rank);
        match owner {
            _ if rank.kept => return None,
            Some(DictationOwner::Foreign) => {
                // Whoever Mini waited for took the seat, and may want it again after.
                rank.waiting = None;
                rank.declined.clear();
                return None;
            }
            Some(DictationOwner::ThisApp | DictationOwner::None) => {}
            _ => return None,
        }
        let now = (self.clock)();
        let heartbeat = self.shared.read_path(presence::DESKTOP_HEARTBEAT_FILE);
        let up = presence::read(&self.automater_home, &heartbeat, now);
        // Gone, or back as a new process: stood aside for again.
        rank.declined.retain(|presence| up.contains(presence));
        let wanted: Vec<Presence> = up.into_iter().filter(|presence| !rank.declined.contains(presence)).collect();
        let Some(first) = wanted.first().map(|presence| presence.app) else {
            rank.waiting = None;
            return None;
        };
        match rank.waiting {
            Some((since, _)) if owner == Some(DictationOwner::None) && waited(since, now) => {
                eprintln!("[mini] hotkey: {} left the seat free; Mini takes it", first.label());
                rank.declined.extend(wanted);
                rank.waiting = None;
                None
            }
            _ => Some(first),
        }
    }

    /// Lite or Desktop runs: the hotkey goes off, the seat and the engine go
    /// back, and Mini waits for `app` to take the seat. A running take
    /// finishes first; the next poll stands aside then. True when it disarmed.
    fn stand_aside(&self, app: Ranked) -> bool {
        if self.dictation.is_busy() {
            return false;
        }
        let armed = self.hotkey.is_armed();
        self.hotkey.disarm();
        self.release_seat_between_takes();
        self.release_engine();
        let mut rank = lock(&self.rank);
        let since = rank.waiting.map_or_else(|| (self.clock)(), |(since, _)| since);
        rank.waiting = Some((since, app));
        if armed {
            eprintln!("[mini] hotkey: {} runs; the hotkey is off", app.label());
        }
        armed
    }

    /// The seat as the window shows it: while Mini leaves a free seat to Lite
    /// or Desktop, the standing-by board names that app.
    pub fn owner_state(&self) -> OwnerState {
        let state = owner_state(&self.seat, &self.shared);
        match lock(&self.rank).waiting {
            Some((_, app)) if state.owner == Owner::None => OwnerState {
                owner: Owner::Foreign,
                owner_label: Some(app.label().to_string()),
                can_take_over: true,
            },
            _ => state,
        }
    }

    /// Another app owns dictation: the worker's memory goes back at once. A
    /// take still running keeps it until it ends; the next poll stops it then.
    fn release_engine(&self) {
        if !self.dictation.is_busy() && self.engine.worker().is_some() {
            self.engine.stop();
        }
    }

    /// While the hotkey is armed the worker is never stopped for being idle
    /// and, with the models ready, is pre-warmed in the background (again
    /// after a restart, or a change of models folder or provider); disarmed,
    /// the idle stop is back and the next arm warms again. The poll and Take
    /// over call this, and never wait for the pre-warm.
    fn keep_warm(&self) {
        self.engine.keep_up(self.hotkey.is_armed());
        if !self.hotkey.is_armed() {
            self.warmup.forget();
            return;
        }
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        // A running take uses the engine as it is; the next poll looks again.
        if self.dictation.is_busy() || !models_state(&models_dir).ready {
            return;
        }
        self.warmup.start(Prewarm {
            engine: Arc::clone(&self.engine),
            choice_key: self.choice_key(&models_dir),
            models_dir,
            provider: settings.engine_provider,
            calibration: Arc::clone(&self.calibration),
            armed: Arc::clone(&self.hotkey.armed),
            gate: self.dictation.gate(),
        });
    }

    /// What a saved `auto` choice must have been measured with: this models
    /// folder and the worker binary as it is now.
    fn choice_key(&self, models_dir: &Path) -> ChoiceKey {
        ChoiceKey::new(models_dir, (self.worker_binary)().as_deref())
    }

    /// The hotkey line of the Voice and Settings tabs.
    pub fn hotkey_state(&self) -> HotkeyState {
        self.hotkey.status(hotkey::parse(&self.current_settings().hotkey).ok())
    }

    /// Claims a free or stale seat (or keeps Mini's), then registers the
    /// hotkey; a refused combination gives the seat back. Callers hold `arming`.
    fn arm_hotkey(&self) -> Result<(), String> {
        let shortcut = hotkey::parse(&self.current_settings().hotkey)?;
        if !self.hotkey.may_retry(shortcut) {
            return Err("hotkey_unavailable".into());
        }
        match self.seat.claim_at(&self.shared, hotkey::ARM_REASON) {
            Ok(DictationOwner::ThisApp) => {}
            Ok(_) => return Err("owner_foreign".into()),
            Err(error) => {
                eprintln!("[mini] hotkey: the seat could not be claimed: {error}");
                return Err("seat_unavailable".into());
            }
        }
        self.hotkey.arm(shortcut).inspect_err(|_| self.release_seat_between_takes())
    }

    /// Gives the seat back unless a take is using it (the take does, at its end).
    fn release_seat_between_takes(&self) {
        if self.dictation.is_busy() {
            return;
        }
        if let Err(error) = self.seat.release_at(&self.shared) {
            eprintln!("[mini] hotkey: the seat could not be released: {error}");
        }
    }

    /// Take over (the HandledByLite board): writes Mini's lock whoever holds
    /// the seat, as Lite's manual takeover does, heartbeats it, arms the
    /// hotkey. Mini then stands aside for no one for the rest of this run.
    pub fn take_over(&self) -> Result<(), String> {
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        self.seat.take_over_at(&self.shared, hotkey::TAKE_OVER_REASON).map_err(|error| {
            eprintln!("[mini] hotkey: take over failed: {error}");
            "seat_unavailable".to_string()
        })?;
        *lock(&self.rank) = Rank { kept: true, ..Rank::default() };
        let armed = self.hotkey.arm(hotkey::parse(&self.current_settings().hotkey)?);
        self.keep_warm();
        armed
    }

    /// Settings from the window. A new hotkey applies at once when one is
    /// armed; a combination the system refuses keeps the old one and saves
    /// nothing (`hotkey_unavailable`).
    pub fn set_settings(&self, patch: SettingsPatch) -> Result<(), String> {
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.current_settings();
        let next = settings::apply(&current, patch)?;
        let rebound = next.hotkey != current.hotkey;
        let provider_changed = next.engine_provider != current.engine_provider;
        if rebound {
            self.hotkey.rebind(hotkey::parse(&next.hotkey)?)?;
        }
        let saved = settings::save(&settings::settings_path(&self.app_data_dir), &next);
        if let Err(error) = saved {
            if rebound {
                if let Ok(old) = hotkey::parse(&current.hotkey) {
                    let _ = self.hotkey.rebind(old);
                }
            }
            return Err(format!("settings_not_saved: {error}"));
        }
        self.corrections.set_enabled(next.correction_learning);
        let picks_changed = next.usage_providers != current.usage_providers;
        *self.settings.lock().map_err(|_| "settings_unavailable".to_string())? = next;
        // Away from `auto` and back measures again: the saved choice goes too.
        if provider_changed {
            self.calibration.forget();
        }
        drop(_arming);
        if picks_changed {
            lock(&self.usage).mark_due();
        }
        Ok(())
    }

    /// Re-read Lite's snapshot or check the picked providers. True when the
    /// published usage changed. A take that is listening or transcribing waits.
    /// HTTP runs with `self.usage` released so [`Self::snapshot`] is not blocked.
    pub fn poll_usage(&self, force: bool) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        let now = (self.clock)();
        let lite_running = presence::read(
            &self.automater_home,
            &self.shared.read_path(presence::DESKTOP_HEARTBEAT_FILE),
            now,
        )
        .iter()
        .any(|row| row.app == Ranked::Lite);
        let picks = self.current_settings().usage_providers;
        let last = {
            let poller = lock(&self.usage);
            if !force && !poller.due(now, &picks) {
                return false;
            }
            poller.snapshot()
        };
        let next = usage::refresh(
            &self.home,
            paths::Os::current(),
            &self.shared.read_path(paths::USAGE_SNAPSHOT_FILE),
            &picks,
            self.usage_http.as_ref(),
            &self.version,
            now,
            &last.readings,
            lite_running,
        );
        lock(&self.usage).store(now, next)
    }

    /// Incrementally refresh the shared local Core-5 chat index when due.
    /// Skips while a dictation take is listening or transcribing so disk I/O
    /// never contends with microphone capture or STT.
    pub fn poll_chats(&self, force: bool) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        self.chats.refresh(force).unwrap_or(false)
    }

    /// Talk back on or off, saved. On opens the speak endpoint first, so a
    /// switch that cannot listen stays off (`talkback_port_unavailable`), then
    /// fetches the voice when it is missing; off closes the endpoint, removes
    /// Mini's endpoint file and pauses the voice download.
    pub fn set_talk_back_enabled(&self, enabled: bool, notify: Notify) -> Result<(), String> {
        if enabled {
            self.open_speak()?;
        }
        let saved = self.update_settings(|settings| settings.talk_back_enabled = enabled);
        if !enabled || saved.is_err() {
            self.stop_talk_back();
        } else {
            self.start_voice_download(notify);
        }
        saved
    }

    /// Start-up: with talk back left on the endpoint listens again, and a
    /// voice download cut short goes on.
    pub fn resume_talk_back(&self, notify: Notify) {
        if self.current_settings().talk_back_enabled {
            match self.open_speak() {
                Ok(()) => self.start_voice_download(notify),
                Err(code) => eprintln!("[mini] talk back: not listening: {code}"),
            }
        }
    }

    /// Off and quit: closes the port, removes Mini's endpoint file, drops the
    /// lines still waiting and pauses the voice download (its partial stays).
    pub fn stop_talk_back(&self) {
        lock(&self.speak).take();
        self.speech.clear();
        self.voice_download.pause();
    }

    fn open_speak(&self) -> Result<(), String> {
        let mut speak = lock(&self.speak);
        if speak.is_none() {
            *speak = Some(SpeakServer::start(&self.automater_home, self.speak_port, self.on_speak())?);
        }
        Ok(())
    }

    /// What the endpoint does with a line: queues it in the line's voice
    /// when that is a Kokoro voice, else the chosen one; declines while talk
    /// back is off or the voice is not downloaded.
    fn on_speak(&self) -> OnSpeak {
        let (settings, shared, default_models_dir, speech, activity) = (
            Arc::clone(&self.settings),
            self.shared.clone(),
            self.default_models_dir.clone(),
            Arc::clone(&self.speech),
            Arc::clone(&self.activity),
        );
        Arc::new(move |line| {
            let current = lock(&settings).clone();
            if !current.talk_back_enabled {
                return Err("disabled");
            }
            let models_dir = models_dir_for(&current, &shared, &default_models_dir);
            if !voice_ready(&models_dir) {
                return Err("voice_missing");
            }
            speech.say_agent(Line {
                text: line.text,
                voice: line.voice.filter(|voice| settings::voice_is_valid(voice)).unwrap_or(current.talk_back_voice),
                volume: line.volume.unwrap_or(1.0),
                model_dir: models_dir.join(KOKORO_TTS_MODEL_ID),
            }, activity.agent_generation(), line.kind);
            Ok(())
        })
    }

    pub fn observe_agent_playback(&self, notify: impl Fn(&AgentLine, u64) + Send + Sync + 'static) {
        let activity = Arc::clone(&self.activity);
        self.speech.on_played(Arc::new(move |line, duration_ms, generation| {
            if generation != activity.agent_generation() {
                return;
            }
            let now = time::OffsetDateTime::now_utc();
            let id = speak::random_hex(16).unwrap_or_else(|_| now.unix_timestamp_nanos().to_string());
            let entry = AgentLine {
                id,
                text: line.text,
                at: now.format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
                voice: line.voice,
                duration_ms,
                volume: line.volume,
            };
            if activity.append_agent(generation, &entry).is_err() {
                eprintln!("[mini] talk back: the line was not saved to activity");
            }
            if generation == activity.agent_generation() {
                notify(&entry, generation);
            }
        }));
    }

    pub fn replay_agent(&self, id: &str) -> Result<(), String> {
        let entry = self.activity.recent_agents(200).into_iter().find(|line| line.id == id)
            .ok_or("activity_line_missing")?;
        let models_dir = self.models_dir(&self.current_settings());
        if !voice_ready(&models_dir) {
            return Err("voice_missing".into());
        }
        self.speech.say(Line {
            text: entry.text,
            voice: entry.voice,
            volume: entry.volume,
            model_dir: models_dir.join(KOKORO_TTS_MODEL_ID),
        });
        Ok(())
    }

    /// The Kokoro voice agents speak with (`invalid_voice` for any other id).
    pub fn set_talk_back_voice(&self, voice: &str) -> Result<(), String> {
        if !settings::voice_is_valid(voice) {
            return Err("invalid_voice".into());
        }
        self.update_settings(|settings| settings.talk_back_voice = voice.to_string())
    }

    /// Saves a change the Settings patch cannot make, serialized with
    /// [`MiniHost::set_settings`] so neither overwrites the other.
    fn update_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = self.current_settings();
        change(&mut next);
        settings::save(&settings::settings_path(&self.app_data_dir), &next)
            .map_err(|error| format!("settings_not_saved: {error}"))?;
        *self.settings.lock().map_err(|_| "settings_unavailable".to_string())? = next;
        Ok(())
    }

    pub fn current_settings(&self) -> Settings {
        self.settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default()
    }

    pub fn models_dir(&self, settings: &Settings) -> PathBuf {
        models_dir_for(settings, &self.shared, &self.default_models_dir)
    }

    /// Read from disk, with the progress of Mini's own download.
    fn voice_model_state(&self, settings: &Settings) -> VoiceModelState {
        let total_bytes = voice_entry().map(|entry| entry_total_bytes(&entry)).unwrap_or(0);
        if voice_ready(&self.models_dir(settings)) {
            return VoiceModelState { state: FileState::Ready, total_bytes, done_bytes: total_bytes };
        }
        match self.voice_download.progress_of(KOKORO_TTS_MODEL_ID) {
            Some((state, done)) if state != FileState::Ready => {
                VoiceModelState { state, total_bytes, done_bytes: done.min(total_bytes) }
            }
            _ => VoiceModelState { state: FileState::Missing, total_bytes, done_bytes: 0 },
        }
    }

    fn endpoint_state(&self) -> EndpointState {
        let address = lock(&self.speak).as_ref().map(SpeakServer::address);
        EndpointState { listening: address.is_some(), address }
    }

    pub fn snapshot(&self) -> MiniState {
        let settings = self.current_settings();
        let take = self.dictation.view();
        MiniState {
            version: self.version.clone(),
            official: cfg!(feature = "official"),
            updates_available: cfg!(all(windows, feature = "private-updater")),
            phase: take.phase,
            live_text: take.live_text,
            live_tentative: take.live_tentative,
            will_paste: take.will_paste,
            elapsed_ms: take.elapsed_ms,
            last_result: take.last_result,
            error_message: take.error_message,
            owner: self.owner_state(),
            models: self.downloads.overlay(models_state(&self.models_dir(&settings))),
            talk_back: TalkBackState {
                voice_model: self.voice_model_state(&settings),
                projects: self.hook_projects(&settings),
                ..talk_back_state(&settings, self.endpoint_state())
            },
            hotkey_state: self.hotkey.status(hotkey::parse(&settings.hotkey).ok()),
            settings,
            dictionary: self.dictionary.entries(),
            correction_learning_supported: crate::corrections::supported(),
            mics: self.mics.lock().map(|mics| mics.clone()).unwrap_or_default(),
            platform: Platform::current(),
            bar: lock(&self.bar).clone(),
            activity_revision: self.activity.revision(),
            usage: lock(&self.usage).snapshot(),
            chats: self.chats.summary(),
        }
    }
}

fn no_worker() -> engine::EngineConfig {
    engine::EngineConfig { locate: Box::new(|| None), idle_stop: engine::IDLE_STOP, reply_timeout: engine::REPLY_TIMEOUT }
}

/// The bundled `automater-voice --serve`, looked up at every start.
fn bundled_worker(resource_dir: Option<PathBuf>) -> engine::EngineConfig {
    engine::EngineConfig {
        locate: Box::new(move || bundled_worker_path(resource_dir.as_deref()).map(engine::WorkerCommand::serve)),
        idle_stop: engine::IDLE_STOP,
        reply_timeout: engine::REPLY_TIMEOUT,
    }
}

/// Where the bundled worker is now, in [`engine::locate_worker`]'s order.
fn bundled_worker_path(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    engine::locate_worker(std::env::var_os(engine::WORKER_ENV), exe_dir, resource_dir)
}

/// An explicit `modelsDir` setting wins; otherwise the shared
/// `voice-models.json` pointer, then the default dir, as Lite resolves it.
pub fn models_dir_for(settings: &Settings, shared: &SharedPaths, default_models_dir: &Path) -> PathBuf {
    match settings.models_dir.as_deref() {
        Some(dir) => PathBuf::from(dir),
        None => resolve_models_dir(&shared.read_path(VOICE_MODELS_POINTER_FILE), default_models_dir),
    }
}

/// The Kokoro voice model's catalog entry (an archive).
pub(crate) fn voice_entry() -> Option<VoiceModelCatalogEntry> {
    default_voice_model_catalog().into_iter().find(|entry| entry.id == KOKORO_TTS_MODEL_ID)
}

/// Kokoro is installed in `models_dir` (Lite's probe of the unpacked files),
/// whoever downloaded it.
pub fn voice_ready(models_dir: &Path) -> bool {
    voice_entry().is_some_and(|entry| resolve_voice_model_ready(&entry, models_dir).unwrap_or(false))
}

pub fn owner_state(seat: &OwnerSeat, shared: &SharedPaths) -> OwnerState {
    match seat.owner_at(shared) {
        Ok(DictationOwner::ThisApp) => OwnerState {
            owner: Owner::This,
            owner_label: Some(MINI_APP.owner_label.to_string()),
            can_take_over: false,
        },
        Ok(DictationOwner::Foreign) => OwnerState {
            owner: Owner::Foreign,
            owner_label: read_lock(&shared.read_path(DICTATION_OWNER_LOCK_FILE))
                .map(|lock| lock.owner_label.unwrap_or(lock.app_id)),
            can_take_over: true,
        },
        Ok(DictationOwner::None) => OwnerState {
            owner: Owner::None,
            owner_label: None,
            can_take_over: false,
        },
        Ok(DictationOwner::Ambiguous) | Err(_) => OwnerState {
            owner: Owner::Ambiguous,
            owner_label: None,
            can_take_over: true,
        },
    }
}

/// The 2 s owner poll's memory: what the window last saw of the seat.
#[derive(Default)]
pub struct OwnerWatch(Option<OwnerState>);

impl OwnerWatch {
    /// True when `now` differs from the last look; the first look only records.
    pub fn changed(&mut self, now: OwnerState) -> bool {
        let changed = self.0.as_ref().is_some_and(|last| *last != now);
        self.0 = Some(now);
        changed
    }
}

/// Silero VAD is not in the shared Rust catalog yet; this mirrors Desktop's
/// entry (apps/desktop/electron/services/voice/model-catalog.ts,
/// `silero-vad-v5`), mirror first like the shared entries, with Desktop's URL
/// as the fallback.
fn silero_vad_entry() -> VoiceModelCatalogEntry {
    let (name, sha256) = ("silero_vad.onnx", "1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3");
    VoiceModelCatalogEntry {
        id: SILERO_VAD_MODEL_ID.to_string(),
        label: "Silero VAD v5".to_string(),
        engine: "sherpa-onnx".to_string(),
        format: "onnx".to_string(),
        architecture: SILERO_VAD_MODEL_ID.to_string(),
        languages: vec!["multilingual".to_string()],
        capabilities: VoiceModelCatalogCapabilities {
            streaming: true,
            partial_transcripts: Some(false),
            final_transcript_events: Some(false),
            cloud_streaming: None,
            vad: Some(true),
            timestamps: None,
        },
        files: vec![VoiceModelCatalogFile {
            name: name.to_string(),
            url: voice_model_mirror_url(sha256, name),
            fallback_url: Some("https://huggingface.co/runanywhere/silero-vad-v5/resolve/main/silero_vad.onnx".to_string()),
            sha256: sha256.to_string(),
            size_bytes: 2_327_524,
            quant: None,
            relative_path: Some(name.to_string()),
        }],
        archive: None,
        recommended: None,
        size_bytes: Some(2_327_524),
    }
}

/// The catalog entry of a first-run model.
pub(crate) fn first_run_entry(model_id: &str) -> Option<VoiceModelCatalogEntry> {
    if model_id == SILERO_VAD_MODEL_ID {
        return Some(silero_vad_entry());
    }
    default_voice_model_catalog()
        .into_iter()
        .filter(|entry| entry.engine != "cloud")
        .find(|entry| entry.id == model_id)
}

/// `(relative path, sha256, size)` of every file a first-run model needs.
fn model_files(model_id: &str) -> Vec<(String, String, u64)> {
    first_run_entry(model_id)
        .map(|entry| {
            entry
                .files
                .into_iter()
                .map(|file| {
                    let path = file.relative_path.unwrap_or(file.name);
                    (path, file.sha256, file.size_bytes)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Lite's installed rule (`resolve_voice_model_ready` in Lite's host
/// `voice.rs`): every file at
/// `<models dir>/<model id>/<relative path>` exists beside a `.sha256`
/// sidecar holding the catalog hash.
fn model_is_ready(models_dir: &Path, model_id: &str, files: &[(String, String, u64)]) -> bool {
    !files.is_empty()
        && files.iter().all(|(path, sha256, _)| {
            let target = models_dir.join(model_id).join(path);
            let sidecar = PathBuf::from(format!("{}{DOWNLOAD_HASH_SUFFIX}", target.display()));
            target.exists()
                && fs::read_to_string(&sidecar).is_ok_and(|marker| marker.trim() == sha256)
        })
}

pub fn models_state(models_dir: &Path) -> ModelsState {
    let files: Vec<ModelFileState> = FIRST_RUN_MODELS
        .iter()
        .map(|(id, name, purpose)| {
            let files = model_files(id);
            let total_bytes = files.iter().map(|(_, _, size)| size).sum();
            let ready = model_is_ready(models_dir, id, &files);
            ModelFileState {
                id: id.to_string(),
                name: name.to_string(),
                purpose: purpose.to_string(),
                total_bytes,
                done_bytes: if ready { total_bytes } else { 0 },
                state: if ready { FileState::Ready } else { FileState::Missing },
            }
        })
        .collect();
    ModelsState {
        // The speech worker never reads Mini's Silero folder, so dictation
        // needs only the two speech models; Silero downloads with them but
        // never holds dictation back.
        ready: files
            .iter()
            .all(|file| file.id == SILERO_VAD_MODEL_ID || file.state == FileState::Ready),
        models_dir: models_dir.display().to_string(),
        total_bytes: files.iter().map(|file| file.total_bytes).sum(),
        done_bytes: files.iter().map(|file| file.done_bytes).sum(),
        paused: false,
        files,
    }
}

pub fn talk_back_state(settings: &Settings, endpoint: EndpointState) -> TalkBackState {
    TalkBackState {
        enabled: settings.talk_back_enabled,
        voice: settings.talk_back_voice.clone(),
        voices: KOKORO_VOICE_IDS.iter().map(|id| id.to_string()).collect(),
        endpoint,
        projects: Vec::new(),
        voice_model: VoiceModelState { state: FileState::Missing, total_bytes: 0, done_bytes: 0 },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        hotkey::tests::FakeRegistrar,
        paths::tests::Scratch,
        presence::tests::{write_desktop, write_lite},
    };

    fn shared_in(dir: &Path) -> SharedPaths {
        SharedPaths {
            write_dir: dir.to_path_buf(),
            read_dirs: vec![dir.to_path_buf()],
        }
    }

    /// Puts a model's files and hash sidecars where the ready rule looks.
    pub(crate) fn install(models_dir: &Path, model_id: &str) {
        for (path, sha256, _) in model_files(model_id) {
            let target = models_dir.join(model_id).join(&path);
            fs::create_dir_all(target.parent().expect("parent")).expect("model dir");
            fs::write(&target, b"model").expect("model file");
            fs::write(format!("{}{DOWNLOAD_HASH_SUFFIX}", target.display()), sha256).expect("sidecar");
        }
    }

    #[test]
    fn models_status_reads_what_is_on_disk() {
        let scratch = Scratch::new("models-status");
        let empty = models_state(&scratch.0);
        assert!(!empty.ready);
        assert_eq!(
            empty.files.iter().map(|file| file.id.as_str()).collect::<Vec<_>>(),
            ["parakeet-tdt-0.6b-v3", "streaming-zipformer-en-20m", "silero-vad-v5"]
        );
        assert_eq!(
            empty.files.iter().map(|file| file.total_bytes).collect::<Vec<_>>(),
            [670_478_772, 43_649_301, 2_327_524]
        );
        assert_eq!(empty.total_bytes, 716_455_597);
        assert_eq!(empty.done_bytes, 0);
        assert!(empty.files.iter().all(|file| file.state == FileState::Missing));

        install(&scratch.0, STREAMING_STT_MODEL_ID);
        install(&scratch.0, SILERO_VAD_MODEL_ID);
        let partial = models_state(&scratch.0);
        assert!(!partial.ready);
        assert_eq!(partial.files[1].state, FileState::Ready);
        assert_eq!(partial.files[1].done_bytes, 43_649_301);
        assert_eq!(partial.done_bytes, 43_649_301 + 2_327_524);

        // A file without its hash sidecar, or with the wrong hash, is not installed.
        install(&scratch.0, DEFAULT_STT_MODEL_ID);
        let tokens = scratch.0.join(DEFAULT_STT_MODEL_ID).join("tokens.txt.sha256");
        fs::write(&tokens, "not-the-hash").expect("bad sidecar");
        assert_eq!(models_state(&scratch.0).files[0].state, FileState::Missing);
        install(&scratch.0, DEFAULT_STT_MODEL_ID);
        let ready = models_state(&scratch.0);
        assert!(ready.ready);
        assert_eq!(ready.done_bytes, ready.total_bytes);
        assert_eq!(ready.models_dir, scratch.0.display().to_string());
    }

    #[test]
    fn the_two_speech_models_are_enough_and_silero_never_holds_dictation_back() {
        // What Lite leaves in the shared folder: Parakeet and Zipformer, no Silero.
        let scratch = Scratch::new("models-without-silero");
        install(&scratch.0, DEFAULT_STT_MODEL_ID);
        install(&scratch.0, STREAMING_STT_MODEL_ID);
        let models = models_state(&scratch.0);
        assert!(models.ready);
        assert_eq!(models.files.len(), 3, "Silero stays in the list");
        assert_eq!(models.files[2].state, FileState::Missing);
        assert_eq!(models.done_bytes, models.total_bytes - 2_327_524);

        // Silero alone with one speech model is still not enough.
        let scratch = Scratch::new("models-silero-only");
        install(&scratch.0, DEFAULT_STT_MODEL_ID);
        install(&scratch.0, SILERO_VAD_MODEL_ID);
        assert!(!models_state(&scratch.0).ready);
    }

    #[test]
    fn the_pointer_redirects_the_models_dir_and_the_setting_wins_over_it() {
        let scratch = Scratch::new("models-pointer");
        let shared = scratch.0.join("shared");
        let redirected = scratch.0.join("redirected");
        fs::create_dir_all(&shared).expect("shared");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&shared),
            scratch.0.join("default-models"),
            "0.1.0".to_string(),
        );
        let mut settings = Settings::default();
        assert_eq!(host.models_dir(&settings), scratch.0.join("default-models"));
        fs::write(
            shared.join(VOICE_MODELS_POINTER_FILE),
            serde_json::json!({ "version": 1, "modelsDir": redirected.display().to_string() }).to_string(),
        )
        .expect("pointer");
        assert_eq!(host.models_dir(&settings), redirected);
        settings.models_dir = Some(scratch.0.join("chosen").display().to_string());
        assert_eq!(host.models_dir(&settings), scratch.0.join("chosen"));
    }

    #[test]
    fn owner_state_with_no_lock_is_none() {
        let scratch = Scratch::new("owner-none");
        let seat = OwnerSeat::new(MINI_APP);
        assert_eq!(
            owner_state(&seat, &shared_in(&scratch.0)),
            OwnerState { owner: Owner::None, owner_label: None, can_take_over: false }
        );
        assert!(!scratch.0.join(DICTATION_OWNER_LOCK_FILE).exists());
    }

    #[test]
    fn owner_state_names_a_live_foreign_owner_and_leaves_its_lock_alone() {
        let scratch = Scratch::new("owner-foreign");
        let now = "2999-01-01T00:00:00Z";
        let lock = serde_json::json!({
            "version": 1,
            "appId": "example.other-app",
            "ownerLabel": "Automater Lite",
            // A live pid (this test process) under another app id.
            "pid": std::process::id(),
            "startedAt": now,
            "heartbeatAt": now,
            "staleTimeoutMs": 30_000,
            "takeoverReason": null
        });
        let lock_path = scratch.0.join(DICTATION_OWNER_LOCK_FILE);
        let raw = serde_json::to_vec_pretty(&lock).expect("lock json");
        fs::write(&lock_path, &raw).expect("write lock");

        let seat = OwnerSeat::new(MINI_APP);
        assert_eq!(
            owner_state(&seat, &shared_in(&scratch.0)),
            OwnerState {
                owner: Owner::Foreign,
                owner_label: Some("Automater Lite".to_string()),
                can_take_over: true,
            }
        );
        assert!(!seat.heartbeat_active());
        assert_eq!(fs::read(&lock_path).expect("lock"), raw);
    }

    #[test]
    fn the_owner_poll_notices_another_app_claiming_and_releasing_the_seat() {
        let scratch = Scratch::new("owner-poll");
        let seat = OwnerSeat::new(MINI_APP);
        let shared = shared_in(&scratch.0);
        let mut watch = OwnerWatch::default();
        assert!(!watch.changed(owner_state(&seat, &shared)), "the first look only records");
        assert!(!watch.changed(owner_state(&seat, &shared)));
        let now = "2999-01-01T00:00:00Z";
        let lock = serde_json::json!({
            "version": 1, "appId": "example.other-app", "ownerLabel": "Automater Lite",
            "pid": std::process::id(), "startedAt": now, "heartbeatAt": now,
            "staleTimeoutMs": 30_000, "takeoverReason": null
        });
        let lock_path = scratch.0.join(DICTATION_OWNER_LOCK_FILE);
        let raw = serde_json::to_vec(&lock).expect("lock");
        fs::write(&lock_path, &raw).expect("lock");
        assert!(watch.changed(owner_state(&seat, &shared)), "Lite claimed the seat");
        assert!(!watch.changed(owner_state(&seat, &shared)));
        assert_eq!(fs::read(&lock_path).expect("lock"), raw, "the poll only reads");
        assert!(!seat.heartbeat_active());
        fs::remove_file(&lock_path).expect("release");
        assert!(watch.changed(owner_state(&seat, &shared)), "Lite released it");
        assert!(!lock_path.exists());
    }

    /// A host whose hotkey registers with a fake, never the system.
    fn hotkey_host(scratch: &Scratch, fake: FakeRegistrar) -> MiniHost {
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        host.hotkey = Hotkey::new(Box::new(fake));
        host
    }

    fn shortcut(hotkey: &str) -> String {
        hotkey::parse(hotkey).expect("shortcut").into_string()
    }

    /// Another app's lock under a live pid (this process), or a dead one.
    pub(crate) fn foreign_lock(shared: &Path, pid: u32) -> Vec<u8> {
        fs::create_dir_all(shared).expect("shared");
        let now = time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .expect("now");
        let raw = serde_json::to_vec(&serde_json::json!({
            "version": 1, "appId": "example.other-app", "ownerLabel": "Automater Lite",
            "pid": pid, "startedAt": now, "heartbeatAt": now,
            "staleTimeoutMs": 30_000, "takeoverReason": null
        }))
        .expect("lock");
        fs::write(shared.join(DICTATION_OWNER_LOCK_FILE), &raw).expect("lock");
        raw
    }

    fn lock_json(shared: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("lock")).expect("lock json")
    }

    #[test]
    fn the_hotkey_arms_on_a_free_seat_and_holds_it_while_armed() {
        let scratch = Scratch::new("hotkey-free");
        let fake = FakeRegistrar::default();
        let registered = Arc::clone(&fake.registered);
        let host = hotkey_host(&scratch, fake);
        let shared = scratch.0.join("shared");
        assert!(host.poll_seat(), "start-up arms on a free seat");
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut("Ctrl+Alt+Shift+Space")]);
        assert!(host.hotkey.is_armed() && host.seat.heartbeat_active());
        let lock = lock_json(&shared);
        assert_eq!((lock["appId"].as_str(), lock["takeoverReason"].as_str()), (Some(MINI_APP.app_id), Some("hotkey")));
        assert_eq!(owner_state(&host.seat, &host.shared).owner, Owner::This);
        assert!(!host.poll_seat(), "an armed hotkey on Mini's seat stays as it is");
        assert_eq!(registered.lock().expect("registered").len(), 1);
    }

    #[test]
    fn a_live_owner_keeps_the_seat_and_mini_stands_by_until_it_is_free_or_stale() {
        let scratch = Scratch::new("hotkey-foreign");
        let fake = FakeRegistrar::default();
        let registered = Arc::clone(&fake.registered);
        let host = hotkey_host(&scratch, fake);
        let shared = scratch.0.join("shared");
        let raw = foreign_lock(&shared, std::process::id());
        assert!(!host.poll_seat(), "start-up on a held seat arms nothing");
        assert!(registered.lock().expect("registered").is_empty());
        assert_eq!(fs::read(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("lock"), raw);

        fs::remove_file(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("release");
        assert!(host.poll_seat(), "a free seat arms the hotkey");
        assert!(host.hotkey.is_armed());

        // Lite takes over: the poll turns the hotkey off and stops the heartbeat.
        let raw = foreign_lock(&shared, std::process::id());
        assert!(host.poll_seat());
        assert!(registered.lock().expect("registered").is_empty());
        assert!(!host.hotkey.is_armed() && !host.seat.heartbeat_active());
        assert_eq!(fs::read(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("lock"), raw, "Lite's lock stays Lite's");
        assert!(!host.poll_seat());

        // A dead owner's lock is stale: Mini claims the seat and arms again.
        foreign_lock(&shared, 4_294_967_294);
        assert!(host.poll_seat());
        assert!(host.hotkey.is_armed());
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
    }

    #[test]
    fn take_over_writes_minis_lock_as_lite_does_and_arms_the_hotkey() {
        let scratch = Scratch::new("hotkey-take-over");
        let fake = FakeRegistrar::default();
        let registered = Arc::clone(&fake.registered);
        let host = hotkey_host(&scratch, fake);
        let shared = scratch.0.join("shared");
        foreign_lock(&shared, std::process::id());
        assert!(!host.poll_seat());
        assert_eq!(host.take_over(), Ok(()));
        let lock = lock_json(&shared);
        assert_eq!(lock["appId"], MINI_APP.app_id);
        assert_eq!(lock["pid"], std::process::id());
        assert_eq!(lock["takeoverReason"], "manual-takeover");
        assert!(host.seat.heartbeat_active() && host.hotkey.is_armed());
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut("Ctrl+Alt+Shift+Space")]);
        assert_eq!(owner_state(&host.seat, &host.shared).owner, Owner::This);
        assert!(!host.poll_seat());
    }

    #[test]
    fn a_refused_hotkey_gives_the_seat_back_and_a_settings_change_applies_at_once() {
        let scratch = Scratch::new("hotkey-refused");
        let fake = FakeRegistrar::default();
        let (registered, attempts, refuse) =
            (Arc::clone(&fake.registered), Arc::clone(&fake.attempts), Arc::clone(&fake.refuse));
        refuse.lock().expect("refuse").push(shortcut("Ctrl+Alt+Shift+Space"));
        let host = hotkey_host(&scratch, fake);
        let lock_path = scratch.0.join("shared").join(DICTATION_OWNER_LOCK_FILE);
        assert!(!host.poll_seat());
        assert!(!lock_path.exists(), "no seat without a hotkey");
        assert!(!host.poll_seat());
        assert_eq!(attempts.lock().expect("attempts").len(), 1, "the poll waits before it tries a refused combination again");

        let patch = |json: serde_json::Value| serde_json::from_value::<SettingsPatch>(json).expect("patch");
        assert_eq!(host.set_settings(patch(serde_json::json!({ "hotkey": "Ctrl+Shift+D" }))), Ok(()));
        assert!(host.poll_seat(), "the new combination arms");
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut("Ctrl+Shift+D")]);

        assert_eq!(
            host.set_settings(patch(serde_json::json!({ "hotkey": "Ctrl+Alt+Shift+Space" }))),
            Err("hotkey_unavailable".into())
        );
        assert_eq!(host.current_settings().hotkey, "Ctrl+Shift+D", "the old one stays");
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut("Ctrl+Shift+D")]);
        // A chord of modifiers only: Windows hears it, elsewhere it is refused.
        let modifier_chord = host.set_settings(patch(serde_json::json!({ "hotkey": "Ctrl+Super" })));
        assert_eq!(modifier_chord, if cfg!(windows) { Ok(()) } else { Err("invalid_hotkey".into()) });
        assert_eq!(host.set_settings(patch(serde_json::json!({ "hotkey": "Alt+F9", "hotkeyMode": "hold" }))), Ok(()));
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut("Alt+F9")]);
        let saved = crate::settings::load(&crate::settings::settings_path(&host.app_data_dir));
        assert_eq!((saved.hotkey.as_str(), saved.hotkey_mode), ("Alt+F9", crate::settings::HotkeyMode::Hold));
        assert!(lock_path.exists() && host.hotkey.is_armed());
    }

    #[test]
    fn the_snapshot_says_whether_the_hotkey_is_heard() {
        let scratch = Scratch::new("hotkey-state");
        let fake = FakeRegistrar::default();
        let (attempts, refuse) = (Arc::clone(&fake.attempts), Arc::clone(&fake.refuse));
        refuse.lock().expect("refuse").push(shortcut("Ctrl+Alt+Shift+Space"));
        let host = hotkey_host(&scratch, fake);
        let shared = scratch.0.join("shared");
        let heard = |host: &MiniHost| serde_json::to_value(host.snapshot()).expect("state")["hotkeyState"].clone();
        assert_eq!(heard(&host), "standby", "nothing tried yet");
        assert!(!host.poll_seat());
        assert_eq!(heard(&host), "refused");
        assert_eq!(host.hotkey_state(), HotkeyState::Refused);

        // Another app takes the seat: Mini stands by, whatever was refused.
        foreign_lock(&shared, std::process::id());
        assert!(!host.poll_seat());
        assert_eq!(heard(&host), "standby");
        // The seat comes free: the combination is tried again at once.
        fs::remove_file(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("release");
        assert!(!host.poll_seat());
        assert_eq!(attempts.lock().expect("attempts").len(), 2);
        assert_eq!(heard(&host), "refused");

        // A new combination: standby until the poll arms it.
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "hotkey": "Ctrl+Shift+D" })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        assert_eq!(heard(&host), "standby");
        assert!(host.poll_seat());
        assert_eq!(heard(&host), "armed");
    }

    #[test]
    fn the_poll_reports_a_hotkey_another_app_shares() {
        let scratch = Scratch::new("hotkey-shared");
        let fake = FakeRegistrar::default();
        let (others, asked) = (Arc::clone(&fake.others), Arc::clone(&fake.asked));
        others.lock().expect("others").push(shortcut("Ctrl+Alt+Shift+Space"));
        let host = hotkey_host(&scratch, fake);
        assert!(host.poll_seat());
        assert_eq!(serde_json::to_value(host.snapshot()).expect("state")["hotkeyState"], "shared");
        assert!(!host.poll_seat(), "a shared hotkey stays armed");
        assert_eq!(asked.lock().expect("asked").len(), 1, "the poll asks again only after 30 s");
        // Lite takes the seat: Mini stands by, nothing shared.
        foreign_lock(&scratch.0.join("shared"), std::process::id());
        assert!(host.poll_seat());
        assert_eq!(host.hotkey_state(), HotkeyState::Standby);
    }

    /// A clock the test moves by hand, starting now.
    fn hand_clock(host: &mut MiniHost) -> Arc<Mutex<SystemTime>> {
        let now = Arc::new(Mutex::new(SystemTime::now()));
        let clock = Arc::clone(&now);
        host.clock = Box::new(move || *lock(&clock));
        now
    }

    fn advance(clock: &Mutex<SystemTime>, seconds: u64) -> SystemTime {
        let mut now = lock(clock);
        *now += Duration::from_secs(seconds);
        *now
    }

    fn standing_by_for(label: &str) -> OwnerState {
        OwnerState { owner: Owner::Foreign, owner_label: Some(label.to_string()), can_take_over: true }
    }

    #[test]
    fn lite_starting_while_mini_holds_the_seat_gets_it_and_mini_stands_by() {
        let scratch = Scratch::new("rank-lite-starts");
        let fake = FakeRegistrar::default();
        let registered = Arc::clone(&fake.registered);
        let mut host = hotkey_host(&scratch, fake);
        let clock = hand_clock(&mut host);
        let lock_path = scratch.0.join("shared").join(DICTATION_OWNER_LOCK_FILE);
        assert!(host.poll_seat(), "armed on a free seat");

        // Lite starts: its endpoint file appears; the seat is still Mini's.
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 0));
        assert!(host.poll_seat(), "Mini stands aside");
        assert!(registered.lock().expect("registered").is_empty());
        assert!(!host.hotkey.is_armed() && !host.seat.heartbeat_active());
        assert!(!lock_path.exists(), "the seat is free for Lite");
        assert_eq!(host.owner_state(), standing_by_for("Automater Lite"));
        let state = serde_json::to_value(host.snapshot()).expect("state");
        assert_eq!((state["hotkeyState"].as_str(), state["owner"]["owner"].as_str()), (Some("standby"), Some("foreign")));
        advance(&clock, 2);
        assert!(!host.poll_seat(), "waiting");
        assert!(!lock_path.exists());

        // Lite claims it within its 2 s monitor: Mini stands by as before.
        let raw = foreign_lock(&scratch.0.join("shared"), std::process::id());
        advance(&clock, 2);
        assert!(!host.poll_seat());
        assert_eq!(host.owner_state(), standing_by_for("Automater Lite"));
        advance(&clock, 30);
        assert!(!host.poll_seat(), "long past the wait, Lite's seat stays Lite's");
        assert!(!host.hotkey.is_armed());
        assert_eq!(fs::read(&lock_path).expect("lock"), raw);
    }

    #[test]
    fn a_running_app_that_leaves_the_seat_free_gets_it_back_after_ten_seconds_once() {
        let scratch = Scratch::new("rank-never-claims");
        let mut host = hotkey_host(&scratch, FakeRegistrar::default());
        let clock = hand_clock(&mut host);
        let shared = scratch.0.join("shared");
        assert!(host.poll_seat());
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 0));
        assert!(host.poll_seat(), "stood aside");
        advance(&clock, 8);
        assert!(!host.poll_seat());
        assert!(!host.hotkey.is_armed() && !shared.join(DICTATION_OWNER_LOCK_FILE).exists());

        // Ten seconds and nobody took it: Lite does not want dictation now.
        advance(&clock, 2);
        assert!(host.poll_seat(), "Mini claims it again");
        assert!(host.hotkey.is_armed() && host.seat.heartbeat_active());
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
        assert_eq!(host.owner_state().owner, Owner::This);
        for _ in 0..5 {
            advance(&clock, 2);
            assert!(!host.poll_seat(), "never again for the same Lite");
            assert!(host.hotkey.is_armed());
        }
    }

    #[test]
    fn an_app_that_goes_and_comes_back_or_holds_the_seat_is_stood_aside_for_again() {
        let scratch = Scratch::new("rank-comes-back");
        let mut host = hotkey_host(&scratch, FakeRegistrar::default());
        let clock = hand_clock(&mut host);
        let shared = scratch.0.join("shared");
        let lite = host.automater_home.join(crate::presence::LITE_ENDPOINT_FILE);
        let declined = |host: &MiniHost, clock: &Mutex<SystemTime>| {
            assert!(!host.poll_seat(), "waiting");
            advance(clock, 10);
            assert!(host.poll_seat(), "claimed again");
            advance(clock, 2);
            assert!(!host.poll_seat());
            assert!(host.hotkey.is_armed());
        };
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 0));
        declined(&host, &clock);

        // Lite quits, then starts again: Mini stands aside again.
        fs::remove_file(&lite).expect("quit");
        advance(&clock, 2);
        assert!(!host.poll_seat());
        assert!(host.hotkey.is_armed());
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 2));
        assert!(host.poll_seat(), "stood aside again");
        assert!(!host.hotkey.is_armed() && !shared.join(DICTATION_OWNER_LOCK_FILE).exists());
        advance(&clock, 2);
        declined(&host, &clock);

        // A new Lite process the poll never saw go: a new pid is a new presence.
        if cfg!(unix) {
            write_lite(&host.automater_home, 1, advance(&clock, 2));
            assert!(host.poll_seat(), "stood aside for the new process");
            advance(&clock, 2);
            declined(&host, &clock);
        }

        // Lite takes the seat by hand, then lets it go while it keeps running.
        foreign_lock(&shared, std::process::id());
        assert!(host.poll_seat(), "Lite's Take over");
        assert!(!host.hotkey.is_armed());
        fs::remove_file(shared.join(DICTATION_OWNER_LOCK_FILE)).expect("let go");
        advance(&clock, 2);
        assert!(!host.poll_seat(), "waits for it again");
        assert_eq!(host.owner_state(), standing_by_for("Automater Lite"));
        advance(&clock, 10);
        assert!(host.poll_seat());
        assert!(host.hotkey.is_armed());
    }

    #[test]
    fn start_up_waits_ten_seconds_for_a_running_app_and_core_alone_never_counts() {
        // Desktop runs and the seat is free: Mini waits before it arms.
        let scratch = Scratch::new("rank-start-up");
        let fake = FakeRegistrar::default();
        let registered = Arc::clone(&fake.registered);
        let mut host = hotkey_host(&scratch, fake);
        let clock = hand_clock(&mut host);
        let shared = scratch.0.join("shared");
        write_desktop(&shared, advance(&clock, 0));
        assert!(!host.poll_seat());
        assert!(registered.lock().expect("registered").is_empty());
        assert!(!shared.join(DICTATION_OWNER_LOCK_FILE).exists());
        assert_eq!(host.owner_state(), standing_by_for("Automater Desktop"));
        assert_eq!(host.hotkey_state(), HotkeyState::Standby);
        // Desktop keeps beating, and never claims.
        write_desktop(&shared, advance(&clock, 8));
        assert!(!host.poll_seat());
        write_desktop(&shared, advance(&clock, 2));
        assert!(host.poll_seat(), "armed after ten seconds");
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
        write_desktop(&shared, advance(&clock, 2));
        assert!(!host.poll_seat(), "and stays armed");

        // Lite runs and holds the seat: Mini stands by as it always did.
        let scratch = Scratch::new("rank-start-up-held");
        let mut host = hotkey_host(&scratch, FakeRegistrar::default());
        let clock = hand_clock(&mut host);
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 0));
        let raw = foreign_lock(&scratch.0.join("shared"), std::process::id());
        assert!(!host.poll_seat());
        assert_eq!(host.owner_state(), owner_state(&host.seat, &host.shared));
        advance(&clock, 12);
        assert!(!host.poll_seat());
        assert_eq!(fs::read(scratch.0.join("shared").join(DICTATION_OWNER_LOCK_FILE)).expect("lock"), raw);

        // Core alone: its tray state says `lite` under a live lease, and Mini arms at once.
        let scratch = Scratch::new("rank-start-up-core");
        let host = hotkey_host(&scratch, FakeRegistrar::default());
        let shared = scratch.0.join("shared");
        fs::create_dir_all(&shared).expect("shared");
        let now_ms = SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("now").as_millis() as u64;
        let tray = serde_json::json!({ "owner": "lite", "generation": 1, "updatedAtMs": now_ms, "leaseExpiresAtMs": now_ms + 7_000 });
        fs::write(shared.join("tray-owner-state.json"), tray.to_string()).expect("tray state");
        assert!(host.poll_seat());
        assert!(host.hotkey.is_armed());
    }

    #[test]
    fn take_over_holds_for_the_rest_of_the_run() {
        let scratch = Scratch::new("rank-take-over");
        let mut host = hotkey_host(&scratch, FakeRegistrar::default());
        let clock = hand_clock(&mut host);
        let shared = scratch.0.join("shared");
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 0));
        assert!(!host.poll_seat(), "waiting for Lite");
        assert_eq!(host.owner_state(), standing_by_for("Automater Lite"));

        assert_eq!(host.take_over(), Ok(()));
        assert!(host.hotkey.is_armed());
        assert_eq!(lock_json(&shared)["takeoverReason"], "manual-takeover");
        for _ in 0..3 {
            advance(&clock, 4);
            assert!(!host.poll_seat());
        }
        // Lite starts again, and Desktop joins: Mini keeps the seat.
        fs::remove_file(host.automater_home.join(crate::presence::LITE_ENDPOINT_FILE)).expect("quit");
        assert!(!host.poll_seat());
        write_lite(&host.automater_home, std::process::id(), advance(&clock, 2));
        write_desktop(&shared, advance(&clock, 0));
        assert!(!host.poll_seat());
        assert!(host.hotkey.is_armed());
        assert_eq!(host.owner_state().owner, Owner::This);
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
    }

    #[test]
    fn talk_back_switch_and_voice_are_saved_and_a_strange_voice_is_refused() {
        let scratch = Scratch::new("talk-back-settings");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        assert_eq!(host.set_talk_back_voice("bf_emma"), Ok(()));
        assert_eq!(host.set_talk_back_voice("robot"), Err("invalid_voice".into()));
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));
        let saved = crate::settings::load(&crate::settings::settings_path(&host.app_data_dir));
        assert!(saved.talk_back_enabled);
        assert_eq!(saved.talk_back_voice, "bf_emma");
        let state = serde_json::to_value(host.snapshot()).expect("state");
        assert_eq!((state["talkBack"]["enabled"].as_bool(), state["talkBack"]["voice"].as_str()), (Some(true), Some("bf_emma")));
        assert_eq!(state["settings"]["talkBackVoice"], "bf_emma");
        // A Settings change keeps the talk-back fields.
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "hudEnabled": true })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        assert!(crate::settings::load(&crate::settings::settings_path(&host.app_data_dir)).talk_back_enabled);
    }

    #[test]
    fn talk_back_on_opens_the_endpoint_and_off_closes_it_and_removes_the_file() {
        use crate::speak::tests::post;
        let scratch = Scratch::new("talk-back-endpoint");
        let host = || {
            MiniHost::new(
                scratch.0.join("app-data"),
                shared_in(&scratch.0.join("shared")),
                scratch.0.join("models"),
                "0.1.0".to_string(),
            )
        };
        let first = host();
        assert!(first.automater_home.starts_with(&scratch.0), "a test host never writes the real home");
        let file = speak::endpoint_path(&first.automater_home);
        assert_eq!(first.set_talk_back_enabled(true, quiet()), Ok(()));
        let state = serde_json::to_value(first.snapshot()).expect("state");
        assert_eq!(state["talkBack"]["endpoint"]["listening"], true);
        let address = state["talkBack"]["endpoint"]["address"].as_str().expect("address").to_string();
        assert!(address.starts_with("127.0.0.1:"));
        let document: serde_json::Value = serde_json::from_slice(&fs::read(&file).expect("endpoint file")).expect("json");
        assert_eq!(document["url"], format!("http://{address}"));
        let token = document["token"].as_str().expect("token").to_string();

        // No Kokoro in the models dir: the endpoint declines, and the hook walks on.
        let (status, answer) = post(&address, "/speak", Some(&token), r#"{"text":"Work complete!"}"#);
        assert_eq!((status, answer["reason"].as_str()), (200, Some("voice_missing")));

        assert_eq!(first.set_talk_back_enabled(false, quiet()), Ok(()));
        assert!(!file.exists(), "off removes Mini's endpoint file");
        assert_eq!(serde_json::to_value(first.snapshot()).expect("state")["talkBack"]["endpoint"], serde_json::json!({ "listening": false, "address": null }));
        assert!(std::net::TcpStream::connect(&address).is_err());

        // Left on at quit: the next start listens again.
        assert_eq!(first.set_talk_back_enabled(true, quiet()), Ok(()));
        first.stop_talk_back();
        assert!(!file.exists(), "quit removes it too");
        let second = host();
        second.resume_talk_back(quiet());
        assert_eq!(second.snapshot().talk_back.endpoint.listening, true);
        assert!(file.exists());
    }

    pub(crate) fn quiet() -> Notify {
        Arc::new(|| {})
    }

    /// What the Kokoro readiness probe looks for.
    pub(crate) fn install_voice(models_dir: &Path) {
        let dir = models_dir.join(KOKORO_TTS_MODEL_ID);
        fs::create_dir_all(dir.join("espeak-ng-data")).expect("voice dir");
        for file in ["voices.bin", "tokens.txt", "model.onnx"] {
            fs::write(dir.join(file), b"voice").expect("voice file");
        }
    }

    #[test]
    fn a_line_from_the_hook_and_test_speak_play_in_their_voices() {
        use crate::{engine::tests::fake_engine, speak::tests::post, speech::tests::FakeSink};
        let scratch = Scratch::new("talk-back-speak");
        let log = scratch.0.join("engine.jsonl");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let sink = Arc::new(FakeSink::default());
        let worker = fake_engine(&[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))], engine::IDLE_STOP, engine::REPLY_TIMEOUT);
        host.speech = Arc::new(Speech::start(Arc::new(worker), Arc::clone(&sink) as _, host.dictation.busy_flag()));
        let (notify, completed) = std::sync::mpsc::channel();
        host.observe_agent_playback(move |line, _| notify.send(line.id.clone()).expect("playback event"));
        assert_eq!(host.talk_back_test(quiet()), Err("voice_missing".into()));
        install_voice(&scratch.0.join("models"));
        assert_eq!(host.set_talk_back_voice("am_onyx"), Ok(()));
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));

        let address = host.snapshot().talk_back.endpoint.address.expect("listening");
        let document: serde_json::Value =
            serde_json::from_slice(&fs::read(speak::endpoint_path(&host.automater_home)).expect("file")).expect("json");
        let token = document["token"].as_str().expect("token");
        let (status, _) = post(&address, "/speak", Some(token), r#"{"text":"All done!","volume":0.4}"#);
        assert_eq!(status, 202);
        let (status, _) = post(&address, "/speak", Some(token), r#"{"text":"Subagent complete","voice":"bf_lily"}"#);
        assert_eq!(status, 202);
        assert_eq!(host.talk_back_test(quiet()), Ok(()));
        let played = sink.wait_for(3);
        assert_eq!(played, [(900, 24_000, 0.4), (1_700, 24_000, 1.0), (100 * TEST_LINE.len(), 24_000, 1.0)]);
        let voices: Vec<String> = fs::read_to_string(&log)
            .expect("log")
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("line")["voice"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(voices, ["am_onyx", "bf_lily", "am_onyx"]);
        let model_dir = scratch.0.join("models").join(KOKORO_TTS_MODEL_ID);
        assert!(fs::read_to_string(&log).expect("log").contains(&*serde_json::to_string(&model_dir).expect("json")));
        let first = completed.recv_timeout(std::time::Duration::from_secs(5)).expect("first recorded line");
        let second = completed.recv_timeout(std::time::Duration::from_secs(5)).expect("second recorded line");
        let activity = host.activity.recent_agents(200);
        assert_eq!(activity.iter().map(|line| (&line.id, line.duration_ms)).collect::<Vec<_>>(), [(&second, 70), (&first, 37)]);
        assert_eq!(host.replay_agent(&first), Ok(()));
        assert_eq!(sink.wait_for(4)[3], (900, 24_000, 0.4));
        assert!(completed.recv_timeout(std::time::Duration::from_millis(150)).is_err());
        assert_eq!(host.activity.recent_agents(200).len(), 2, "Test speak and replay are not recorded");
        host.activity.clear().expect("clear");
        assert_eq!(host.replay_agent(&first), Err("activity_line_missing".into()));
    }

    #[test]
    fn talk_back_on_fetches_a_missing_voice_off_pauses_it_and_a_shared_one_is_used() {
        use crate::downloads::tests::FakeFetch;
        use std::time::{Duration, Instant};
        let host_with = |scratch: &Scratch, fetch: &Arc<FakeFetch>| {
            let mut host = MiniHost::new(
                scratch.0.join("app-data"),
                shared_in(&scratch.0.join("shared")),
                scratch.0.join("models"),
                "0.1.0".to_string(),
            );
            host.fetch = Arc::clone(fetch) as Arc<dyn Fetch>;
            host
        };
        let wait = |host: &MiniHost, what: &str, done: &dyn Fn(&VoiceModelState) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let model = host.snapshot().talk_back.voice_model;
                if done(&model) {
                    return model;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {model:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        let scratch = Scratch::new("voice-download");
        let fetch = Arc::new(FakeFetch::new(60, Duration::from_millis(3)));
        let host = host_with(&scratch, &fetch);
        assert_eq!(host.snapshot().talk_back.voice_model.state, FileState::Missing);
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));
        let downloading = wait(&host, "progress", &|model| model.state == FileState::Downloading && model.done_bytes > 0);
        assert_eq!(downloading.total_bytes, 349_886_476);
        assert!(downloading.done_bytes < downloading.total_bytes);
        let ready = wait(&host, "the voice", &|model| model.state == FileState::Ready);
        assert_eq!(ready.done_bytes, ready.total_bytes);
        assert!(voice_ready(&scratch.0.join("models")));

        // Off in the middle: the download pauses and keeps its partial.
        let scratch = Scratch::new("voice-download-off");
        let fetch = Arc::new(FakeFetch::new(400, Duration::from_millis(5)));
        let host = host_with(&scratch, &fetch);
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));
        wait(&host, "progress", &|model| model.done_bytes > 0);
        assert_eq!(host.set_talk_back_enabled(false, quiet()), Ok(()));
        let paused = wait(&host, "the pause", &|model| model.state == FileState::Paused);
        assert!(paused.done_bytes > 0 && paused.done_bytes < paused.total_bytes);

        // Lite already downloaded Kokoro into the shared folder: nothing downloads.
        let scratch = Scratch::new("voice-download-shared");
        install_voice(&scratch.0.join("models"));
        let fetch = Arc::new(FakeFetch::new(4, Duration::from_millis(1)));
        let host = host_with(&scratch, &fetch);
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));
        std::thread::sleep(Duration::from_millis(100));
        assert!(fetch.calls().is_empty());
        assert_eq!(host.snapshot().talk_back.voice_model.state, FileState::Ready);
    }

    #[test]
    fn a_project_gets_minis_hooks_shows_them_and_remove_takes_them_out() {
        let scratch = Scratch::new("hook-projects");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let project = scratch.0.join("shop-frontend");
        fs::create_dir_all(&project).expect("project");
        assert_eq!(host.add_hook_project(&project), Err("hooks_not_installed".into()), "no executable to point at");
        host.mini_exe = Some(scratch.0.join("bin").join("automater-mini"));
        assert_eq!(host.add_hook_project(&project), Ok(()));
        assert_eq!(host.add_hook_project(&project), Ok(()), "twice is once");
        let path = project.to_string_lossy().into_owned();
        let state = serde_json::to_value(host.snapshot()).expect("state");
        assert_eq!(state["talkBack"]["projects"], serde_json::json!([{ "path": path, "name": "shop-frontend", "hooksInstalled": 3 }]));
        assert_eq!(state["settings"]["talkBackProjects"], serde_json::json!([path]));

        // Someone took one hook out by hand: the count follows the file.
        let settings_file = hooks_installer::settings_path(&project);
        let mut file: serde_json::Value = serde_json::from_slice(&fs::read(&settings_file).expect("file")).expect("json");
        file["hooks"].as_object_mut().expect("hooks").remove("Notification");
        fs::write(&settings_file, file.to_string()).expect("edit");
        assert_eq!(host.snapshot().talk_back.projects[0].hooks_installed, 2);

        let elsewhere = scratch.0.join("not-saved");
        fs::create_dir_all(elsewhere.join(".claude")).expect("other");
        fs::write(hooks_installer::settings_path(&elsewhere), "{}").expect("other");
        assert_eq!(host.remove_hook_project(&elsewhere.to_string_lossy()), Err("hooks_not_installed".into()));
        assert_eq!(fs::read(hooks_installer::settings_path(&elsewhere)).expect("other"), b"{}");

        assert_eq!(host.remove_hook_project(&path), Ok(()));
        assert!(host.snapshot().talk_back.projects.is_empty());
        assert_eq!(hooks_installer::installed(&project, host.mini_exe.as_deref().expect("exe")), 0);
        assert!(crate::settings::load(&crate::settings::settings_path(&host.app_data_dir)).talk_back_projects.is_empty());
    }

    #[test]
    fn the_mic_list_comes_from_the_audio_source_when_refreshed() {
        let scratch = Scratch::new("mics");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        host.audio = Arc::new(crate::capture::tests::FakeSource::new());
        assert!(host.snapshot().mics.is_empty(), "a snapshot never lists devices itself");
        host.refresh_mics();
        let state = serde_json::to_value(host.snapshot()).expect("state json");
        assert_eq!(state["mics"], serde_json::json!([{ "id": "Fake USB mic", "label": "Fake USB mic" }]));
    }

    #[test]
    fn a_fresh_host_snapshot_is_idle_with_talk_back_off() {
        let scratch = Scratch::new("snapshot");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let state = serde_json::to_value(host.snapshot()).expect("state json");
        assert_eq!(state["version"], "0.1.0");
        assert_eq!(state["phase"], "idle");
        assert_eq!(state["owner"]["owner"], "none");
        assert_eq!(state["models"]["ready"], false);
        assert_eq!(state["models"]["files"][0]["state"], "missing");
        assert_eq!(state["settings"]["hotkey"], "Ctrl+Alt+Shift+Space");
        assert_eq!(state["talkBack"]["enabled"], false);
        assert_eq!(state["talkBack"]["voice"], "af_heart");
        assert_eq!(state["talkBack"]["voices"].as_array().map(Vec::len), Some(28));
        assert_eq!(state["talkBack"]["endpoint"]["listening"], false);
        assert_eq!(state["mics"], serde_json::json!([]));
        assert_eq!(state["liveTentative"], "");
        assert_eq!(state["hotkeyState"], "standby");
        assert!(["windows", "macos", "linux"].contains(&state["platform"].as_str().unwrap_or("")));
        assert!(!scratch.0.join("app-data").exists(), "a snapshot writes nothing");
    }

    struct HoldHttp {
        started: std::sync::mpsc::Sender<()>,
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl UsageHttp for HoldHttp {
        fn get(&self, _url: &str, _headers: &[(&str, String)]) -> Result<usage::HttpReply, String> {
            let _ = self.started.send(());
            if let Some(rx) = self.release.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = rx.recv();
            }
            Ok(usage::HttpReply {
                status: 200,
                body: serde_json::json!({
                    "five_hour": { "utilization": 42.5, "resets_at": "2026-07-16T01:00:00.000Z" },
                    "seven_day": { "utilization": 61, "resets_at": "2026-07-21T00:00:00.000Z" }
                })
                .to_string(),
                retry_after: None,
            })
        }
    }

    fn write_claude_creds(home: &Path) {
        let path = home.join(".claude").join(".credentials.json");
        fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"secret-claude-token","refreshToken":"secret-refresh"}}"#,
        )
        .expect("creds");
    }

    #[test]
    fn snapshot_does_not_wait_while_usage_http_runs() {
        let scratch = Scratch::new("usage-lock");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        write_claude_creds(&host.home);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        host.usage_http = Arc::new(HoldHttp { started: started_tx, release: Mutex::new(Some(release_rx)) });
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "usageProviders": ["claude"] })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                host.poll_usage(true);
            });
            started_rx.recv_timeout(Duration::from_secs(2)).expect("http started");
            let began = std::time::Instant::now();
            let _ = host.snapshot();
            assert!(
                began.elapsed() < Duration::from_millis(400),
                "snapshot waited on usage HTTP"
            );
            let _ = release_tx.send(());
        });
    }

    #[test]
    fn set_settings_does_not_run_usage_http_inline() {
        let scratch = Scratch::new("usage-set-settings");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        write_claude_creds(&host.home);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        host.usage_http = Arc::new(HoldHttp { started: started_tx, release: Mutex::new(Some(release_rx)) });
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "usageProviders": ["claude"] })).expect("patch");
        let began = std::time::Instant::now();
        assert_eq!(host.set_settings(patch), Ok(()));
        assert!(began.elapsed() < Duration::from_millis(400));
        assert!(
            started_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "set_settings started usage HTTP"
        );
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(host.poll_usage(false), "picking marks the poll due");
            });
            started_rx.recv_timeout(Duration::from_secs(2)).expect("poll after pick");
            let _ = release_tx.send(());
        });
    }
}
