// SPDX-License-Identifier: MPL-2.0
//! `MiniState`, the one snapshot the webview renders (shapes mirror
//! `src/contracts/ipc.ts`), and the host that builds it.

use crate::{
    answers::{AnswerServer, Ask, IsAdded},
    calibration::{Calibration, ChoiceKey},
    capture::{AudioSource, CpalSource},
    chats::{ChatsStore, ChatsSummary},
    activity::{ActivityStore, AgentLine},
    dictation::{Dictation, Notify, Origin, Prewarm, TakeSetup, Warmup},
    downloads::{DownloadSetup, Downloader, Downloads, Fetch, NoFetch},
    engine::{self, Engine},
    format_lens,
    hooks_installer,
    hotkey::{self, Hotkey, KeyEvent, NoRegistrar, Press},
    model_speeds::{self, ModelSpeedRow, ModelSpeedsPoller, NoPublicFeedHttp, PublicFeedHttp, PublicNewsPoller},
    paste::{self, ActiveAppContext},
    paths,
    presence::{self, CorePresenceSnapshot, LitePresence, Presence, Ranked},
    settings::{self, DefaultHotkeyAction, Settings, SettingsPatch, VoiceLens},
    usage::{self, MiniUsage, UsagePoller},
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
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Receiver,
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant, SystemTime},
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<u64>,
    pub engine: String,
    pub model: String,
    pub inserted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dictionary_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_triggered: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_warning: Option<crate::dictionary::SnippetWarning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lens: Option<VoiceLens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routed_to_pad: Option<bool>,
}

/// Registration status for Mini's four global summon shortcuts so the UI
/// never advertises chords owned by another app.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutStatus {
    pub wingsuit: bool,
    pub search: bool,
    pub pad: bool,
    pub clipboard: bool,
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
    /// Claude's questions in this project can be answered in Mini.
    pub answers_on: bool,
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
    /// Whether Codex asks Mini too; `None` without Codex on this computer.
    pub codex_answers: Option<bool>,
    pub voice_model: VoiceModelState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mic {
    pub id: String,
    pub label: String,
}

/// One lightweight cached AI News headline for Mini's Concept C Ambient Ticker.
/// Read-only from local Automater Lite/shared cache files when present; never
/// triggers network requests or fails if Lite is not installed.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TickerNewsItem {
    pub title: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_label: Option<String>,
}

/// Live agent/Wingsuit talk-back speech caption (mirrors or supplements `bar.agent`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpeechCaption {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::speak::NoticeKind>,
}

/// Host outcome of handling the master global hotkey according to `settings.default_hotkey_action`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HotkeyDispatch {
    None,
    Dictate,
    ControlStart,
    ControlStop,
    Search,
}

const NEWS_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const LITE_PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const EXTERNAL_TARGET_TTL: Duration = Duration::from_secs(15);
const MAX_NEWS_FILE_BYTES: u64 = 512 * 1024;
const MAX_TICKER_HEADLINES: usize = 12;
const RECENT_TAKES_SNAPSHOT_LIMIT: usize = 5;

#[derive(Default)]
struct TickerCache {
    last_take_revision: Option<u64>,
    last_take_preview: Option<String>,
    last_take_id: Option<String>,
    last_take_at: Option<String>,
    recent_takes_revision: Option<u64>,
    recent_takes: Vec<Take>,
    news_headlines: Vec<TickerNewsItem>,
    news_checked_at: Option<SystemTime>,
}

#[derive(Default)]
struct LitePresenceCache {
    value: LitePresence,
    desktop: LitePresence,
    core: CorePresenceSnapshot,
    checked_at: Option<SystemTime>,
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
    pub wingsuit: crate::wingsuit::WingsuitSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_take_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_take_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_take_at: Option<String>,
    pub recent_takes: Vec<Take>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub news_headlines: Vec<TickerNewsItem>,
    pub model_speeds: Vec<ModelSpeedRow>,
    pub lite_presence: LitePresence,
    pub desktop_presence: LitePresence,
    pub core_presence: CorePresenceSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_app: Option<ActiveAppContext>,
    pub pad_capture_armed: bool,
    pub private_mode: bool,
    pub effective_lens: VoiceLens,
    pub last_latency: Option<crate::dictation::TakeLatency>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_speech: Option<AgentSpeechCaption>,
    pub shortcut_status: ShortcutStatus,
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
    /// Where a waiting AI finds Mini, while a project lets Mini answer.
    answers: Mutex<Option<AnswerServer>>,
    /// One change of the projects at a time: they share Codex's file.
    changing_projects: Mutex<()>,
    /// The newest question the person has heard about.
    asks_heard: AtomicU64,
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
    /// Where Codex keeps its hook file. Tests pass a temp dir.
    pub codex_home: PathBuf,
    usage: Mutex<UsagePoller>,
    pub official: bool,
    pub public_feed_http: Arc<dyn PublicFeedHttp>,
    model_speeds: Mutex<ModelSpeedsPoller>,
    public_news: Mutex<PublicNewsPoller>,
    pub chats: Arc<ChatsStore>,
    pub wingsuit: Arc<crate::wingsuit::MiniWingsuit>,
    pub wingsuit_voice: crate::wingsuit_voice::WingsuitVoice,
    pub wingsuit_live: crate::wingsuit_live::WingsuitLiveBridge,
    ticker: Mutex<TickerCache>,
    lite_presence: Mutex<LitePresenceCache>,
    probe_os_lite: bool,
    last_external_target: Mutex<Option<(paste::Target, Instant)>>,
    active_app: Mutex<Option<ActiveAppContext>>,
    pad_capture_armed: Arc<AtomicBool>,
    private_mode: AtomicBool,
    agent_speech: Mutex<Option<AgentSpeechCaption>>,
    shortcut_status: Mutex<ShortcutStatus>,
    on_wingsuit_voice_route: Mutex<Option<Arc<dyn Fn(String) + Send + Sync>>>,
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
        let wingsuit = Arc::new(crate::wingsuit::MiniWingsuit::new(&app_data_dir, &shared.write_dir));
        Self::new_with_wingsuit(app_data_dir, shared, default_models_dir, version, wingsuit)
    }

    fn new_with_wingsuit(
        app_data_dir: PathBuf,
        shared: SharedPaths,
        default_models_dir: PathBuf,
        version: String,
        wingsuit: Arc<crate::wingsuit::MiniWingsuit>,
    ) -> Self {
        let mut settings = crate::settings::load(&crate::settings::settings_path(&app_data_dir));
        // A saved TypeSafe key enables Jev at startup unless the user opted out.
        if !settings.jev_enabled && !settings.jev_manually_disabled && wingsuit.has_jev_key() {
            settings.jev_enabled = true;
        }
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
        wingsuit.set_jev_enabled(settings.jev_enabled);
        let always_own_shortcut = settings.always_own_shortcut;
        if always_own_shortcut {
            wingsuit.set_always_own_seat(true);
            let _ = automater_wingsuit_core::write_shortcut_owner_preference(
                &shared.write_dir,
                "mini",
            );
        }
        let initial_rank = Rank {
            kept: always_own_shortcut,
            ..Rank::default()
        };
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
            rank: Mutex::new(initial_rank),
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
            answers: Mutex::new(None),
            changing_projects: Mutex::new(()),
            asks_heard: AtomicU64::new(0),
            speech,
            activity,
            mini_exe: None,
            bar: Arc::default(),
            codex_home: paths::codex_home(&home, |_| None),
            home,
            usage: Mutex::new(UsagePoller::default()),
            official: cfg!(feature = "official"),
            public_feed_http: Arc::new(NoPublicFeedHttp),
            model_speeds: Mutex::new(ModelSpeedsPoller::default()),
            public_news: Mutex::new(PublicNewsPoller::default()),
            chats,
            wingsuit,
            wingsuit_voice: crate::wingsuit_voice::WingsuitVoice::default(),
            wingsuit_live: crate::wingsuit_live::WingsuitLiveBridge::default(),
            ticker: Mutex::default(),
            lite_presence: Mutex::default(),
            probe_os_lite: false,
            last_external_target: Mutex::new(None),
            active_app: Mutex::new(None),
            pad_capture_armed: Arc::new(AtomicBool::new(false)),
            private_mode: AtomicBool::new(false),
            agent_speech: Mutex::new(None),
            shortcut_status: Mutex::new(ShortcutStatus::default()),
            on_wingsuit_voice_route: Mutex::new(None),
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
        automater_wingsuit_core::session::configure(&shared.write_dir, "mini");
        let mut host = Self::new(app_data_dir, shared, default_models_dir, version);
        host.automater_home = automater_home;
        host.codex_home = paths::codex_home(&home, paths::process_env);
        host.home = home;
        host.chats = Arc::new(ChatsStore::for_process());
        #[cfg(feature = "official")]
        {
            host.public_feed_http = Arc::new(model_speeds::ReqwestPublicFeedHttp::new());
        }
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
        host.probe_os_lite = true;
        host
    }

    /// Writes Mini's Claude Code hooks into `project` and remembers it. From
    /// then on Mini can answer there, and Codex asks Mini too; what fails
    /// after the project is saved is said and can be tried again.
    pub fn add_hook_project(&self, project: &Path) -> Result<(), String> {
        let _one = lock(&self.changing_projects);
        let exe = self.mini_exe.as_deref().ok_or("hooks_not_installed")?;
        hooks_installer::install(project, exe)?;
        let path = project.to_string_lossy().into_owned();
        self.update_settings(|settings| {
            if !settings.talk_back_projects.contains(&path) {
                settings.talk_back_projects.push(path);
            }
        })?;
        self.open_answers()?;
        hooks_installer::install_codex(&self.codex_home, exe).map_err(codex_not_changed)
    }

    /// Remove: takes Mini's hooks out of a saved project and forgets it. A
    /// path Mini did not save is refused and left untouched.
    pub fn remove_hook_project(&self, path: &str) -> Result<(), String> {
        let _one = lock(&self.changing_projects);
        if !self.current_settings().talk_back_projects.iter().any(|saved| saved == path) {
            return Err("hooks_not_installed".into());
        }
        let exe = self.mini_exe.as_deref().ok_or("hooks_not_installed")?;
        hooks_installer::remove(Path::new(path), exe)?;
        self.update_settings(|settings| settings.talk_back_projects.retain(|saved| saved != path))?;
        if self.is_asked() {
            self.wingsuit.answers.keep_added(&self.is_added());
            return Ok(());
        }
        self.stop_answers();
        hooks_installer::remove_codex(&self.codex_home, exe).map_err(codex_not_changed)
    }

    /// "Turn on answers" for a saved project: one added by an earlier Mini
    /// has the voice hooks only, and Codex may have come later.
    pub fn turn_on_answers(&self, path: &str) -> Result<(), String> {
        if !self.current_settings().talk_back_projects.iter().any(|saved| saved == path) {
            return Err("hooks_not_installed".into());
        }
        self.add_hook_project(Path::new(path))
    }

    /// Start-up: the hooks find Mini again. No project is changed.
    pub fn resume_answers(&self) {
        if self.is_asked() {
            if let Err(code) = self.open_answers() {
                eprintln!("[mini] answers: not listening: {code}");
            }
        }
    }

    /// Without a project and at quit: whoever still waits asks the person itself.
    pub fn stop_answers(&self) {
        // It ends without the lock, which every look at the state needs.
        let server = lock(&self.answers).take();
        drop(server);
    }

    fn open_answers(&self) -> Result<(), String> {
        let mut answers = lock(&self.answers);
        if answers.is_none() {
            *answers = Some(AnswerServer::start(&self.automater_home, Arc::clone(&self.wingsuit.answers), self.is_added())?);
        }
        Ok(())
    }

    /// Whether Claude lets Mini answer in one of the saved projects.
    fn is_asked(&self) -> bool {
        self.mini_exe.as_deref().is_some_and(|exe| {
            self.current_settings().talk_back_projects.iter().any(|path| hooks_installer::answers_installed(Path::new(path), exe))
        })
    }

    /// A folder counts when it is a saved project with answers on, or in one.
    fn is_added(&self) -> IsAdded {
        let (settings, exe) = (Arc::clone(&self.settings), self.mini_exe.clone());
        Arc::new(move |dirs| {
            let dirs: Vec<PathBuf> = dirs.iter().filter_map(|dir| fs::canonicalize(dir).ok()).collect();
            let projects = lock(&settings).talk_back_projects.clone();
            projects.iter().map(Path::new).any(|project| {
                fs::canonicalize(project).is_ok_and(|root| dirs.iter().any(|dir| dir.starts_with(&root)))
                    && exe.as_deref().is_some_and(|exe| hooks_installer::answers_installed(project, exe))
            })
        })
    }

    /// Whether one of these questions is new to the person's ear.
    fn is_news(&self, asks: &[Ask]) -> bool {
        let newest = asks.iter().map(|ask| ask.seq).max().unwrap_or(0);
        self.asks_heard.fetch_max(newest, Ordering::SeqCst) < newest
    }

    /// Whether Codex's questions reach Mini; `None` without Codex.
    fn codex_answers(&self) -> Option<bool> {
        let exe = self.mini_exe.as_deref().filter(|_| self.codex_home.is_dir())?;
        Some(lock(&self.answers).is_some() && hooks_installer::codex_installed(&self.codex_home, exe))
    }

    /// Each saved project, with how many of the three voice hooks it has on
    /// disk and whether its questions reach Mini.
    fn hook_projects(&self, settings: &Settings) -> Vec<HookProject> {
        let listening = lock(&self.answers).is_some();
        settings
            .talk_back_projects
            .iter()
            .map(|path| HookProject {
                path: path.clone(),
                name: Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone()),
                hooks_installed: self.mini_exe.as_deref().map_or(0, |exe| hooks_installer::installed(Path::new(path), exe)),
                answers_on: listening && self.mini_exe.as_deref().is_some_and(|exe| hooks_installer::answers_installed(Path::new(path), exe)),
            })
            .collect()
    }

    /// Kokoro, when it is not in the models dir yet (Lite's copy counts):
    /// the progress shows on the Agents card.
    fn start_voice_download(&self, notify: Notify) {
        let models_dir = self.models_dir(&self.current_settings());
        let Some(entry) = voice_entry()
            .filter(|_| !voice_ready(&models_dir))
            .map(|entry| apply_edition_voice_urls(entry, self.official))
        else {
            return;
        };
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
        let official = self.official;
        self.downloads.start(DownloadSetup {
            models: FIRST_RUN_MODELS
                .iter()
                .filter_map(|(id, _, _)| first_run_entry(id).map(|e| apply_edition_voice_urls(e, official)))
                .collect(),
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
    #[cfg(test)]
    pub fn start_take(&self, notify: Notify) -> Result<(), String> {
        self.begin_take(notify, Origin::Window)
    }

    /// Starts a take with an explicit [`Origin`] (used by the floating pill to
    /// paste back into the cached external window).
    pub fn start_take_with_origin(&self, notify: Notify, origin: Origin) -> Result<(), String> {
        self.begin_take(notify, origin)
    }

    /// Host-owned switch: when armed, hotkey, pill, and pad takes append to Catch Pad
    /// instead of pasting externally.
    pub fn set_pad_capture_armed(&self, armed: bool) {
        self.pad_capture_armed.store(armed, Ordering::SeqCst);
    }

    pub fn pad_capture_armed(&self) -> bool {
        self.pad_capture_armed.load(Ordering::SeqCst)
    }

    /// Ephemeral Private Dictation Mode (Incognito): never persisted to disk.
    pub fn set_private_mode(&self, enabled: bool) {
        self.private_mode.store(enabled, Ordering::SeqCst);
    }

    pub fn private_mode(&self) -> bool {
        self.private_mode.load(Ordering::SeqCst)
    }

    /// Saves or clears a per-application Voice Format Lens override (`process`
    /// normalized to lowercase trimmed key `<= 64` chars; capped at 64 profiles).
    pub fn set_app_voice_profile(
        &self,
        process: &str,
        lens: Option<VoiceLens>,
    ) -> Result<(), String> {
        let key = settings::normalize_app_profile_key(process)
            .ok_or_else(|| "invalid_app_voice_profile".to_string())?;
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = self.current_settings();
        match lens {
            Some(chosen) => {
                if !next.app_voice_profiles.contains_key(&key)
                    && next.app_voice_profiles.len() >= settings::MAX_APP_VOICE_PROFILES
                {
                    return Err("too_many_app_voice_profiles".into());
                }
                next.app_voice_profiles.insert(key, chosen);
            }
            None => {
                next.app_voice_profiles.remove(&key);
            }
        }
        settings::save(&settings::settings_path(&self.app_data_dir), &next)
            .map_err(|error| format!("settings_not_saved: {error}"))?;
        *self
            .settings
            .lock()
            .map_err(|_| "settings_unavailable".to_string())? = next;
        Ok(())
    }

    /// Resolves the effective Voice Format Lens for the current foreground app:
    /// saved per-app profile if `app_context_enabled` and matched, else global `settings.voice_lens`.
    pub fn effective_lens(&self) -> VoiceLens {
        let settings = self.current_settings();
        let active_app = lock(&self.active_app).clone();
        effective_lens_for(&settings, active_app.as_ref())
    }

    #[cfg(test)]
    pub fn set_active_app_for_test(&self, app: Option<ActiveAppContext>) {
        *lock(&self.active_app) = app;
    }

    pub fn active_app_process(&self) -> Option<String> {
        if !self.current_settings().app_context_enabled {
            return None;
        }
        lock(&self.active_app).as_ref().map(|a| a.process.clone())
    }

    pub fn set_shortcut_status(&self, status: ShortcutStatus) {
        *lock(&self.shortcut_status) = status;
    }

    pub fn wingsuit_is_active(&self) -> bool {
        self.wingsuit_live.is_running()
            || self.wingsuit_voice.is_busy()
            || self.wingsuit.is_active()
    }

    /// Atomically appends a finalized take's text to `settings.note`, respecting
    /// `settings::MAX_NOTE_BYTES` UTF-8 limit cleanly.
    #[cfg(test)]
    pub fn append_to_pad(&self, text: &str) -> Result<(), String> {
        append_note_to_settings(&self.settings, &self.app_data_dir, text)
    }

    /// Clears dictation history on disk and every in-memory dictation projection,
    /// bumping `activity_generation` so in-flight takes cannot repopulate `last_result`.
    pub fn purge_history(&self) -> std::io::Result<()> {
        let result = self.activity.clear_takes();
        self.dictation.clear_last_result();
        self.clear_ticker_takes_cache();
        result
    }

    /// Clears dictation + agent ledgers, in-memory projections, AND Wingsuit recent
    /// tasks + undo depth.
    pub fn clear_all_activity(&self) -> std::io::Result<()> {
        let result = self.activity.clear();
        self.dictation.clear_last_result();
        self.clear_ticker_takes_cache();
        *lock(&self.agent_speech) = None;
        self.wingsuit.clear_recent_activity();
        result
    }

    fn clear_ticker_takes_cache(&self) {
        let mut cache = lock(&self.ticker);
        cache.last_take_revision = None;
        cache.last_take_preview = None;
        cache.last_take_id = None;
        cache.last_take_at = None;
        cache.recent_takes_revision = None;
        cache.recent_takes.clear();
    }

    /// Last usable external foreground window observed within [`EXTERNAL_TARGET_TTL`] (15 s)
    /// and still live. Expired or dead targets are evicted immediately.
    pub fn fresh_external_target(&self) -> Option<paste::Target> {
        self.fresh_external_target_at(Instant::now())
    }

    pub fn fresh_external_target_at(&self, now: Instant) -> Option<paste::Target> {
        let mut slot = lock(&self.last_external_target);
        let (target, observed_at) = (*slot)?;
        if now.saturating_duration_since(observed_at) > EXTERNAL_TARGET_TTL
            || !paste::is_target_live(target)
        {
            *slot = None;
            return None;
        }
        Some(target)
    }

    /// Captures and records the current foreground window immediately (e.g.
    /// right before summoning Mini via a global shortcut).
    pub fn capture_foreground_now(&self) -> bool {
        self.record_foreground(paste::observe_foreground(), Instant::now())
    }

    /// Records a foreground observation at `now`:
    /// - `External(t)` refreshes the timestamped cache and app context.
    /// - `SelfApp` retains the cached external target ONLY while within 15 s TTL.
    /// - `Unavailable` IMMEDIATELY clears the cached target so stale apps never receive pastes.
    /// `true`: the page has something new to show.
    pub fn record_foreground(&self, obs: paste::ForegroundObservation, now: Instant) -> bool {
        let moved = match obs {
            paste::ForegroundObservation::External(target) => self.wingsuit.saw_app(target),
            _ => self.wingsuit.saw_no_app(),
        };
        self.record_app_context(obs, now) || moved
    }

    fn record_app_context(&self, obs: paste::ForegroundObservation, now: Instant) -> bool {
        match obs {
            paste::ForegroundObservation::External(target) if paste::is_usable(&target) => {
                *lock(&self.last_external_target) = Some((target, now));
                let next = if self.current_settings().app_context_enabled {
                    paste::foreground_process_name(target).and_then(|name| paste::classify_app(&name))
                } else {
                    None
                };
                let mut slot = lock(&self.active_app);
                if *slot != next {
                    *slot = next;
                    true
                } else {
                    false
                }
            }
            paste::ForegroundObservation::SelfApp => {
                // Keep cached target ONLY while fresh; evict once TTL expires.
                let expired = {
                    let mut cached = lock(&self.last_external_target);
                    if let Some((_, ts)) = *cached {
                        if now.saturating_duration_since(ts) > EXTERNAL_TARGET_TTL {
                            *cached = None;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if expired {
                    let mut slot = lock(&self.active_app);
                    if slot.is_some() {
                        *slot = None;
                        return true;
                    }
                }
                false
            }
            paste::ForegroundObservation::External(_) | paste::ForegroundObservation::Unavailable => {
                *lock(&self.last_external_target) = None;
                let mut slot = lock(&self.active_app);
                if slot.is_some() {
                    *slot = None;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Retroactively reformats the latest take with `lens` from its preserved
    /// `dictionary_text` (falling back to `raw_text` then `text`) so spoken
    /// snippets and dictionary corrections are NEVER wiped. Preview-first:
    /// touches clipboard/paste ONLY when `repaste == true`.
    pub fn reformat_last_take(&self, lens: VoiceLens, repaste: bool) -> Result<(), String> {
        self.update_settings(|settings| settings.voice_lens = lens)?;
        let mem_take = self.dictation.view().last_result;
        let expected_mem_id = mem_take.as_ref().map(|t| t.id.clone());
        let latest = mem_take.or_else(|| self.activity.recent_takes(1).into_iter().next());
        if let Some(mut take) = latest {
            let source = take
                .dictionary_text
                .clone()
                .or_else(|| take.raw_text.clone())
                .unwrap_or_else(|| take.text.clone());
            let formatted = format_lens::apply_lens(&source, lens);
            if take.raw_text.is_none() {
                take.raw_text = Some(source.clone());
            }
            take.dictionary_text = Some(source);
            take.text = formatted.clone();
            take.lens = Some(lens);
            if !self.private_mode() {
                if let Err(err) = self.activity.update_take(&take) {
                    eprintln!("[mini] reformat: failed to persist take {}: {err}", take.id);
                    return Err("activity_update_failed".into());
                }
            }
            self.dictation
                .update_last_result_if_matches(expected_mem_id.as_deref(), take);
            if repaste {
                let target = self.fresh_external_target().or_else(|| {
                    match paste::observe_foreground() {
                        paste::ForegroundObservation::External(t) => Some(t),
                        _ => None,
                    }
                });
                let _ = paste::paste_or_copy(target, &formatted);
            }
        }
        Ok(())
    }

    /// Reverts the latest spoken snippet expansion back to its `raw_text`,
    /// clears `snippet_triggered` / `snippet_warning`, and updates ledger by `id`.
    /// No-ops cleanly if `snippet_triggered.is_none()`. Preview-first: touches
    /// clipboard/paste ONLY when `repaste == true`.
    pub fn undo_last_snippet(&self, repaste: bool) -> Result<(), String> {
        let mem_take = self.dictation.view().last_result;
        let expected_mem_id = mem_take.as_ref().map(|t| t.id.clone());
        let latest = mem_take.or_else(|| self.activity.recent_takes(1).into_iter().next());
        if let Some(mut take) = latest {
            if take.snippet_triggered.is_none() {
                return Ok(());
            }
            if let Some(raw) = take.raw_text.clone() {
                take.text = raw.clone();
                take.dictionary_text = Some(raw.clone());
                take.snippet_triggered = None;
                take.snippet_warning = None;
                take.lens = Some(VoiceLens::Raw);
                if !self.private_mode() {
                    if let Err(err) = self.activity.update_take(&take) {
                        eprintln!("[mini] undo_snippet: failed to persist take {}: {err}", take.id);
                        return Err("activity_update_failed".into());
                    }
                }
                self.dictation
                    .update_last_result_if_matches(expected_mem_id.as_deref(), take);
                if repaste {
                    let target = self.fresh_external_target().or_else(|| {
                        match paste::observe_foreground() {
                            paste::ForegroundObservation::External(t) => Some(t),
                            _ => None,
                        }
                    });
                    let _ = paste::paste_or_copy(target, &raw);
                }
            }
        }
        Ok(())
    }

    fn begin_take(&self, notify: Notify, origin: Origin) -> Result<(), String> {
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        let private_mode = self.private_mode();
        let effective_lens = self.effective_lens();
        let route_to_pad =
            !private_mode && (matches!(origin, Origin::Pad) || self.pad_capture_armed());
        let on_pad_append = if route_to_pad {
            let settings_cell = Arc::clone(&self.settings);
            let app_data_dir = self.app_data_dir.clone();
            Some(Arc::new(move |text: &str| -> Result<(), String> {
                append_note_to_settings(&settings_cell, &app_data_dir, text)
            }) as crate::dictation::PadAppend)
        } else {
            None
        };
        let on_alert_cue = if settings.audio_alerts {
            let speech = Arc::clone(&self.speech);
            Some(Arc::new(move |cue| speech.play_alert_cue(cue)) as crate::dictation::OnAlertCue)
        } else {
            None
        };
        let on_wingsuit_route = if !route_to_pad
            && !private_mode
            && settings.smart_voice_routing != crate::settings::SmartVoiceRouting::Off
        {
            let wingsuit = Arc::clone(&self.wingsuit);
            let routing = settings.smart_voice_routing;
            let active_app = self.active_app_process();
            lock(&self.on_wingsuit_voice_route).clone().map(|dispatch| {
                Arc::new(move |spoken: &str| -> bool {
                    if let Some(cmd) =
                        wingsuit.resolve_smart_voice_command(spoken, routing, active_app.as_deref())
                    {
                        dispatch(cmd);
                        true
                    } else {
                        false
                    }
                }) as crate::dictation::OnWingsuitRoute
            })
        } else {
            None
        };
        let audio_alerts = settings.audio_alerts;
        let result = self.dictation.start(TakeSetup {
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
            voice_lens: effective_lens,
            origin,
            private_mode,
            route_to_pad,
            on_pad_append,
            on_alert_cue,
            on_wingsuit_route,
            notify,
        });
        if result.is_err() && audio_alerts {
            self.speech.play_alert_cue(crate::speech::AlertCue::Error);
        }
        result
    }

    pub fn stop_take(&self) {
        self.dictation.stop();
    }

    pub fn cancel_take(&self) {
        self.dictation.cancel();
    }

    /// Starts dedicated Wingsuit voice capture (works even when Automater Lite
    /// owns the global system dictation hotkey). Pass `prewarm_screen = false`
    /// when dictating directly into the Search box so no screen frame is captured.
    pub fn start_wingsuit_voice(
        &self,
        hands_free: bool,
        notify: crate::wingsuit_voice::VoiceNotify,
        on_final: crate::wingsuit_voice::VoiceFinal,
    ) -> Result<(), String> {
        self.start_wingsuit_voice_with_prewarm(hands_free, true, notify, on_final)
    }

    pub fn start_wingsuit_voice_with_prewarm(
        &self,
        hands_free: bool,
        prewarm_screen: bool,
        notify: crate::wingsuit_voice::VoiceNotify,
        on_final: crate::wingsuit_voice::VoiceFinal,
    ) -> Result<(), String> {
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        let wingsuit_listen = Arc::clone(&self.wingsuit);
        let wingsuit_early = Arc::clone(&self.wingsuit);
        self.wingsuit_voice.start(crate::wingsuit_voice::VoiceSetup {
            engine: Arc::clone(&self.engine),
            audio: Arc::clone(&self.audio),
            mics: Arc::clone(&self.mics),
            dictionary: Arc::clone(&self.dictionary),
            models_ready: models_state(&models_dir).ready,
            choice_key: self.choice_key(&models_dir),
            models_dir,
            provider: settings.engine_provider,
            calibration: Arc::clone(&self.calibration),
            mic_device_id: settings.mic_device_id,
            hands_free,
            notify,
            on_listen_start: prewarm_screen.then(|| {
                Arc::new(move || {
                    if wingsuit_listen.disclosure_accepted()
                        && wingsuit_listen.target_scope() != crate::wingsuit::TargetScopeKind::AiFleet
                    {
                        wingsuit_listen.prewarm_frame();
                    }
                }) as crate::wingsuit_voice::VoiceNotify
            }),
            on_early_speech: prewarm_screen.then(|| {
                Arc::new(move || {
                    wingsuit_early.prewarm_frame();
                }) as crate::wingsuit_voice::VoiceNotify
            }),
            on_final,
        })
    }

    pub fn stop_wingsuit_voice(&self) {
        self.wingsuit_voice.stop();
    }

    pub fn cancel_wingsuit_voice(&self) {
        self.wingsuit_voice.cancel();
    }

    /// Background pre-warm for local Wingsuit STT (`streaming-zipformer` + `parakeet`)
    /// so clicking "Tap to talk" starts listening in <100 ms instead of cold-loading ~6.8 s.
    pub fn prewarm_wingsuit_voice(&self) {
        if automater_wingsuit_core::session::available() { return; }
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        // Pre-warm Kokoro TTS in parallel on its own worker so spoken replies start in ~680ms
        // instead of waiting ~3.5s for cold model load after the AI finishes answering.
        if voice_ready(&models_dir) {
            self.speech
                .prewarm(models_dir.join(KOKORO_TTS_MODEL_ID), settings.talk_back_voice.clone());
        }
        if !models_state(&models_dir).ready {
            return;
        }
        self.engine.keep_up(true);
        // Warm Parakeet first (~190ms warm transcription) so zero-key voice is crisp immediately.
        let final_dir = models_dir.join(automater_voice_models::DEFAULT_STT_MODEL_ID);
        let provider = self
            .calibration
            .provider(settings.engine_provider, &self.choice_key(&models_dir));
        let reply = self.engine.request(serde_json::json!({
            "action": "warm",
            "modelDir": final_dir.to_string_lossy(),
            "provider": provider.as_str(),
        }));
        self.calibration.settle(
            settings.engine_provider,
            &self.choice_key(&models_dir),
            provider,
            reply.as_ref(),
        );
        let stream_dir = models_dir.join(automater_voice_models::STREAMING_STT_MODEL_ID);
        if let Ok(res) = self.engine.request(serde_json::json!({
            "action": "stream-start",
            "modelDir": stream_dir.to_string_lossy(),
        })) {
            if let Some(sid) = res["sessionId"].as_str() {
                let _ = self.engine.request(serde_json::json!({
                    "action": "stream-stop",
                    "sessionId": sid,
                }));
            }
        }
    }

    /// Plays a subtle 40 ms audio acknowledgment blip right when Wingsuit accepts
    /// a voice utterance and starts working (only when spoken replies and audio alerts are enabled).
    pub fn play_wingsuit_ack(&self) {
        if !self.wingsuit.speak_replies_enabled() || !self.current_settings().audio_alerts {
            return;
        }
        self.speech.play_ack_cue();
    }

    /// Plays a subtle synthesized alert earcon when `settings.audio_alerts` is enabled.
    pub fn play_alert_cue(&self, cue: crate::speech::AlertCue) {
        if !self.current_settings().audio_alerts {
            return;
        }
        self.speech.play_alert_cue(cue);
    }

    /// Polls Watchtower with opt-in Jev Seat 3 filtering and plays `AlertCue::NeedsYou`
    /// whenever the number of sessions needing attention increases, and once for each
    /// question a hook still waits with. `force` reads all chat folders again instead of
    /// only what may have changed.
    pub fn poll_watchtower(&self, force: bool) -> bool {
        let asks = self.wingsuit.answers.waiting();
        let before = self.wingsuit.attention_count(&asks);
        let jev_enabled = self.current_settings().jev_enabled;
        let changed = self.wingsuit.poll_watchtower_with_jev(jev_enabled, force);
        if self.is_news(&asks) || self.wingsuit.attention_count(&asks) > before {
            self.play_alert_cue(crate::speech::AlertCue::NeedsYou);
        }
        changed
    }

    /// Speaks a short Wingsuit answer aloud via Mini's local Kokoro voice when
    /// spoken replies are enabled and the voice model is installed.
    /// Splits multi-sentence answers so sentence 1 starts playing immediately.
    pub fn speak_wingsuit_reply(&self, text: &str) {
        if !self.wingsuit.speak_replies_enabled() {
            return;
        }
        let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            return;
        }
        let settings = self.current_settings();
        let models_dir = self.models_dir(&settings);
        if !voice_ready(&models_dir) {
            return;
        }
        let capped: String = cleaned.chars().take(320).collect();
        let model_dir = models_dir.join(KOKORO_TTS_MODEL_ID);
        for chunk in split_speech_sentences(&capped) {
            self.speech.say(Line {
                text: chunk,
                voice: settings.talk_back_voice.clone(),
                volume: 1.0,
                model_dir: model_dir.clone(),
            });
        }
    }

    /// One key change from the hotkey worker, routed by `settings.default_hotkey_action`.
    pub fn handle_hotkey(
        &self,
        key: KeyEvent,
        notify: Notify,
        on_wingsuit_final: Option<crate::wingsuit_voice::VoiceFinal>,
    ) -> HotkeyDispatch {
        let settings = self.current_settings();
        let mode = settings.hotkey_mode;
        match settings.default_hotkey_action {
            DefaultHotkeyAction::Dictate => {
                match hotkey::press_action(mode, key.state, self.dictation.view().phase) {
                    Some(Press::Start) => {
                        if let Err(code) = self.begin_take(Arc::clone(&notify), Origin::Hotkey { target: key.target }) {
                            eprintln!("[mini] hotkey: no take: {code}");
                            self.dictation.show_refusal(&code);
                            notify();
                        }
                        HotkeyDispatch::Dictate
                    }
                    Some(Press::Stop) => {
                        self.stop_take();
                        HotkeyDispatch::Dictate
                    }
                    None => HotkeyDispatch::None,
                }
            }
            DefaultHotkeyAction::Control => {
                let voice_phase = match self.wingsuit_voice.snapshot().phase {
                    crate::wingsuit_voice::WingsuitVoicePhase::Listening => DictationPhase::Listening,
                    crate::wingsuit_voice::WingsuitVoicePhase::Transcribing => DictationPhase::Transcribing,
                    crate::wingsuit_voice::WingsuitVoicePhase::Idle => DictationPhase::Idle,
                };
                match hotkey::press_action(mode, key.state, voice_phase) {
                    Some(Press::Start) => {
                        if let Some(target) = key.target {
                            self.record_foreground(
                                paste::ForegroundObservation::External(target),
                                Instant::now(),
                            );
                        }
                        let on_final = on_wingsuit_final
                            .or_else(|| lock(&self.on_wingsuit_voice_route).clone())
                            .unwrap_or_else(|| Arc::new(|_| {}));
                        if let Err(code) = self.start_wingsuit_voice(false, Arc::clone(&notify), on_final) {
                            eprintln!("[mini] hotkey: no control voice: {code}");
                        }
                        notify();
                        HotkeyDispatch::ControlStart
                    }
                    Some(Press::Stop) => {
                        self.stop_wingsuit_voice();
                        HotkeyDispatch::ControlStop
                    }
                    None => HotkeyDispatch::None,
                }
            }
            DefaultHotkeyAction::Search => {
                match hotkey::press_action(mode, key.state, DictationPhase::Idle) {
                    Some(Press::Start) => {
                        if let Some(target) = key.target {
                            self.record_foreground(
                                paste::ForegroundObservation::External(target),
                                Instant::now(),
                            );
                        }
                        HotkeyDispatch::Search
                    }
                    Some(Press::Stop) | None => HotkeyDispatch::None,
                }
            }
        }
    }

    /// One key change from the hotkey worker, in the order the keys came.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn on_key(&self, key: KeyEvent, notify: Notify) {
        let _ = self.handle_hotkey(key, notify, None);
    }

    /// The 2 s owner poll, and start-up: arms the hotkey while the seat is
    /// free or Mini's, disarms it (and stops the heartbeat) while another live
    /// app owns it, stands aside while Lite or Desktop runs (unless
    /// `always_own_shortcut` or manual `take_over` is active), and keeps the
    /// engine warm while armed. True when it armed or disarmed.
    pub fn poll_seat(&self) -> bool {
        let session_changed = automater_wingsuit_core::session::refresh(self.wingsuit.shares_orders());
        if automater_wingsuit_core::session::microphone_lost() {
            self.cancel_take();
            self.cancel_wingsuit_voice();
            self.wingsuit_live.stop();
        }
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        let always_own = self.current_settings().always_own_shortcut;
        let owner = self.seat.owner_at(&self.shared);
        let armed = self.hotkey.is_armed();
        let outranked = if always_own {
            None
        } else {
            self.outranked_by(owner.as_ref().ok().copied())
        };
        let acted = match (owner, outranked) {
            (Ok(DictationOwner::ThisApp | DictationOwner::None), Some(app)) => self.stand_aside(app),
            (Ok(DictationOwner::ThisApp), None) if armed => {
                // Another app may have taken (or let go of) the same keys.
                self.hotkey.recheck_shared();
                false
            }
            (Ok(DictationOwner::ThisApp | DictationOwner::None), None) => self.arm_hotkey().is_ok(),
            (Ok(DictationOwner::Foreign | DictationOwner::Ambiguous), None) if always_own => {
                // User opted into Mini always owning the shortcut: reclaim from Lite/Desktop
                // automatically across restarts so Lite steps aside immediately.
                self.wingsuit.set_always_own_seat(true);
                match self.seat.take_over_at(&self.shared, hotkey::TAKE_OVER_REASON) {
                    Ok(_) => {
                        *lock(&self.rank) = Rank { kept: true, ..Rank::default() };
                        if armed {
                            self.hotkey.recheck_shared();
                            false
                        } else {
                            hotkey::parse(&self.current_settings().hotkey)
                                .and_then(|shortcut| self.hotkey.arm(shortcut))
                                .is_ok()
                        }
                    }
                    Err(error) => {
                        eprintln!("[mini] hotkey: always-own take over failed: {error}");
                        false
                    }
                }
            }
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
        acted || session_changed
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
        if automater_wingsuit_core::session::available() {
            return OwnerState { owner: Owner::None, owner_label: Some("Automater Core".into()), can_take_over: false };
        }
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
        if automater_wingsuit_core::session::available() {
            self.engine.keep_up(false);
            if !self.wingsuit_voice.is_busy() && !self.dictation.is_busy() {
                self.release_engine();
                self.speech.release_local_worker();
            }
            self.warmup.forget();
            return;
        }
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
    /// hotkey, and claims the Wingsuit seat too. Mini then stands aside for no
    /// one for the rest of this run.
    pub fn take_over(&self) -> Result<(), String> {
        let _arming = self.arming.lock().unwrap_or_else(PoisonError::into_inner);
        self.seat.take_over_at(&self.shared, hotkey::TAKE_OVER_REASON).map_err(|error| {
            eprintln!("[mini] hotkey: take over failed: {error}");
            "seat_unavailable".to_string()
        })?;
        let _ = self.wingsuit.take_over_seat();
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
        let receiver_patched = patch.summary_receiver.is_some();
        let always_own_patched = patch.always_own_shortcut;
        let current = self.current_settings();
        let next = settings::apply(&current, patch)?;
        let rebound = next.hotkey != current.hotkey;
        let provider_changed = next.engine_provider != current.engine_provider;
        if rebound {
            self.hotkey.rebind(hotkey::parse(&next.hotkey)?)?;
        }
        if receiver_patched {
            if let Err(error) = speak::write_receiver_preference(&self.automater_home, &next.summary_receiver) {
                if rebound {
                    if let Ok(old) = hotkey::parse(&current.hotkey) {
                        let _ = self.hotkey.rebind(old);
                    }
                }
                return Err(error);
            }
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
        self.wingsuit.set_jev_enabled(next.jev_enabled);
        let picks_changed = next.usage_providers != current.usage_providers;
        let hotkey_str = next.hotkey.clone();
        *self.settings.lock().map_err(|_| "settings_unavailable".to_string())? = next;
        if let Some(always_own) = always_own_patched {
            let _ = automater_wingsuit_core::write_shortcut_owner_preference(
                &self.shared.write_dir,
                if always_own { "mini" } else { "auto" },
            );
            self.wingsuit.set_always_own_seat(always_own);
            if always_own {
                *lock(&self.rank) = Rank { kept: true, ..Rank::default() };
                if self.seat.take_over_at(&self.shared, hotkey::TAKE_OVER_REASON).is_ok() {
                    if let Ok(shortcut) = hotkey::parse(&hotkey_str) {
                        let _ = self.hotkey.arm(shortcut);
                    }
                }
                self.keep_warm();
            } else {
                lock(&self.rank).kept = false;
            }
        }
        // Away from `auto` and back measures again: the saved choice goes too.
        if provider_changed {
            self.calibration.forget();
        }
        drop(_arming);
        if picks_changed {
            let mut usage = lock(&self.usage);
            usage.mark_due();
            usage::cache_rings(&self.app_data_dir, &[]);
        }
        Ok(())
    }

    /// Saves or clears a Wingsuit BYOK API key. Saving a TypeSafe Jev key
    /// automatically turns the `jevEnabled` feature flag on; clearing it turns
    /// the flag off. Users can still manually toggle `jevEnabled` afterwards.
    pub fn set_wingsuit_api_key(&self, vendor: &str, api_key: &str) -> Result<(), String> {
        self.wingsuit.set_api_key(vendor, api_key)?;
        if matches!(vendor.trim().to_ascii_lowercase().as_str(), "typesafe" | "jev") {
            let enabled = !api_key.trim().is_empty();
            self.update_settings(|s| {
                s.jev_enabled = enabled;
                s.jev_manually_disabled = false;
            })?;
            self.wingsuit.set_jev_enabled(enabled);
        }
        Ok(())
    }

    /// Re-read Automater Lite's shared `usage-snapshot.json` locally (zero
    /// network calls, zero credential reads). True when the published usage
    /// changed. A take that is listening or transcribing waits.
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
        {
            let poller = lock(&self.usage);
            if !force && !poller.due(now, &picks) {
                return false;
            }
        }
        let next = usage::refresh(
            &self.shared.read_path(paths::USAGE_SNAPSHOT_FILE),
            &picks,
            now,
            lite_running,
        );
        let mut poller = lock(&self.usage);
        if self.current_settings().usage_providers != picks {
            return false;
        }
        usage::cache_rings(&self.app_data_dir, &next.readings);
        poller.store(now, next)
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

    /// Refreshes Mini's public live Model Speeds cache (15-min TTL) ONLY when
    /// `official && wingsuit.is_hosted_opted_in()`. Never touches the network in
    /// Community builds, local-only mode, or BYOK modes, and never holds a lock across HTTP.
    pub fn poll_model_speeds(&self, force: bool) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        let hosted_opted_in = self.wingsuit.is_hosted_opted_in();
        if !self.official || !hosted_opted_in {
            return lock(&self.model_speeds).clear();
        }
        let now = (self.clock)();
        let due = force || lock(&self.model_speeds).due(now);
        if !due {
            return false;
        }
        let fetched = model_speeds::fetch_model_speeds(
            self.official,
            !hosted_opted_in,
            self.public_feed_http.as_ref(),
            &self.version,
            now,
        );
        let mut poller = lock(&self.model_speeds);
        if !self.official || !self.wingsuit.is_hosted_opted_in() {
            return poller.clear();
        }
        match fetched {
            Some(rows) => poller.store(now, rows),
            None => false,
        }
    }

    /// Forces a fresh news refresh (Lite's local cache + optional public news
    /// fallback/supplement when `official && is_hosted_opted_in()`).
    pub fn refresh_news(&self) -> bool {
        self.poll_ticker_inner(true, true)
    }

    /// Refreshes Mini's ambient ticker cache (newest dictation preview + read-only
    /// local Automater AI News cache, supplemented by public news ONLY when
    /// `official && wingsuit.is_hosted_opted_in()`). Never blocks dictation and
    /// strictly makes zero network calls in Community builds, local-only mode, or BYOK modes.
    pub fn poll_ticker(&self, force: bool) -> bool {
        self.poll_ticker_inner(force, false)
    }

    fn poll_ticker_inner(&self, force: bool, force_public_news: bool) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        let now = (self.clock)();
        let rev = self.activity.revision();
        let (need_take, need_news) = {
            let cache = lock(&self.ticker);
            let need_take = force || cache.last_take_revision != Some(rev);
            let need_news = force
                || force_public_news
                || cache.news_checked_at.map_or(true, |checked| {
                    now.duration_since(checked).map_or(true, |elapsed| elapsed >= NEWS_REFRESH_INTERVAL)
                });
            (need_take, need_news)
        };
        if !need_take && !need_news {
            return false;
        }

        let latest_take = need_take.then(|| self.activity.recent_takes(1).into_iter().next());
        let headlines = need_news.then(|| {
            let local = self.scan_local_news_cache(now);
            let hosted_opted_in = self.wingsuit.is_hosted_opted_in();
            if !self.official || !hosted_opted_in {
                lock(&self.public_news).clear();
                return local;
            }
            let should_fetch_public = force_public_news;
            if should_fetch_public {
                if let Some(fetched) = model_speeds::fetch_public_news(
                    self.official,
                    !hosted_opted_in,
                    self.public_feed_http.as_ref(),
                    &self.version,
                    now,
                ) {
                    if self.official && self.wingsuit.is_hosted_opted_in() {
                        lock(&self.public_news).store(now, fetched);
                    }
                }
            }
            let public = lock(&self.public_news).snapshot();
            model_speeds::merge_news_headlines(local, public)
        });

        let mut cache = lock(&self.ticker);
        let mut changed = false;
        if let Some(take) = latest_take {
            let next_preview = take.as_ref().map(|t| compact_preview(&t.text, 120));
            let next_id = take.as_ref().map(|t| t.id.clone());
            let next_at = take.as_ref().map(|t| t.at.clone());
            if cache.last_take_preview != next_preview
                || cache.last_take_id != next_id
                || cache.last_take_at != next_at
            {
                cache.last_take_preview = next_preview;
                cache.last_take_id = next_id;
                cache.last_take_at = next_at;
                changed = true;
            }
            cache.last_take_revision = Some(rev);
        }
        if let Some(next_news) = headlines {
            cache.news_checked_at = Some(now);
            if cache.news_headlines != next_news {
                cache.news_headlines = next_news;
                changed = true;
            }
        }
        changed
    }

    /// Lazily refreshes the cached 3-state Automater Lite presence (every 30 s,
    /// never during active dictation). Returns true when the state changed.
    pub fn poll_lite_presence(&self, force: bool) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        let now = (self.clock)();
        let due = {
            let cache = lock(&self.lite_presence);
            force
                || cache.checked_at.map_or(true, |checked| {
                    now.duration_since(checked)
                        .map_or(true, |elapsed| elapsed >= LITE_PRESENCE_REFRESH_INTERVAL)
                })
        };
        if !due {
            return false;
        }
        let wake_shared_dir = self
            .shared
            .read_dirs
            .iter()
            .find(|dir| dir.join(presence::LITE_APP_WAKE_FILE).is_file())
            .map(PathBuf::as_path)
            .unwrap_or(&self.shared.write_dir);
        let next_lite = if self.probe_os_lite {
            presence::detect_lite_install(&self.automater_home, wake_shared_dir, now)
        } else {
            presence::detect_lite_install_with_os(&self.automater_home, wake_shared_dir, now, false)
        };
        let desktop_heartbeat = self.shared.read_path(presence::DESKTOP_HEARTBEAT_FILE);
        let desktop_wake_dir = self
            .shared
            .read_dirs
            .iter()
            .find(|dir| dir.join(presence::DESKTOP_APP_WAKE_FILE).is_file())
            .map(PathBuf::as_path)
            .unwrap_or(&self.shared.write_dir);
        let next_desktop = if self.probe_os_lite {
            presence::detect_desktop_install(desktop_wake_dir, &desktop_heartbeat, now)
        } else {
            presence::detect_desktop_install_with_os(desktop_wake_dir, &desktop_heartbeat, now, false)
        };
        let core_daemon_dir = self
            .shared
            .read_dirs
            .iter()
            .find(|dir| dir.join(presence::CORE_DAEMON_FILE).is_file())
            .map(PathBuf::as_path)
            .unwrap_or(&self.shared.write_dir);
        let next_core = presence::detect_core_presence(core_daemon_dir, wake_shared_dir, self.probe_os_lite);
        let mut cache = lock(&self.lite_presence);
        cache.checked_at = Some(now);
        let mut changed = false;
        if cache.value != next_lite {
            cache.value = next_lite;
            changed = true;
        }
        if cache.desktop != next_desktop {
            cache.desktop = next_desktop;
            changed = true;
        }
        if cache.core != next_core {
            cache.core = next_core;
            changed = true;
        }
        changed
    }

    /// Passively caches the foreground non-Mini window target and its classified
    /// app context (zero screenshots; expires after 15 s and clears immediately
    /// when an unusable/unavailable window takes focus).
    pub fn poll_active_app(&self) -> bool {
        let take_busy = matches!(
            self.dictation.view().phase,
            DictationPhase::Listening | DictationPhase::Transcribing
        );
        if take_busy {
            return false;
        }
        self.capture_foreground_now()
    }

    /// Returns the trusted `https://` URL for a cached ambient news headline by index.
    pub fn ticker_news_url(&self, index: usize) -> Option<String> {
        lock(&self.ticker)
            .news_headlines
            .get(index)
            .and_then(|item| item.url.clone())
            .filter(|url| url.starts_with("https://"))
    }

    fn scan_local_news_cache(&self, now: SystemTime) -> Vec<TickerNewsItem> {
        let candidates = [
            self.shared.read_path("ai-news.json"),
            self.shared.read_path("news-feed.json"),
            self.automater_home.join("ai-news.json"),
            self.automater_home.join("cache").join("ai-news.json"),
            self.automater_home.join("cache").join("news-feed.json"),
        ];
        for path in candidates {
            let Ok(meta) = fs::metadata(&path) else { continue };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_NEWS_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            let parsed = parse_cached_news_headlines(&bytes, now);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        Vec::new()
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
        *lock(&self.agent_speech) = None;
        self.voice_download.pause();
    }

    /// Updates `MiniState.agent_speech` from live speech playback captions.
    pub fn update_agent_speech(&self, caption: &crate::speech::Caption<'_>, generation: u64) {
        if generation != self.activity.agent_generation() {
            return;
        }
        let mut slot = lock(&self.agent_speech);
        match caption {
            crate::speech::Caption::Playing { text, duration_ms, kind } => {
                *slot = Some(AgentSpeechCaption {
                    text: compact_preview(text, 160),
                    duration_ms: Some(*duration_ms),
                    kind: Some(*kind),
                });
            }
            crate::speech::Caption::Finished { .. } => {
                *slot = None;
            }
        }
    }

    /// Immediately silences active/queued talk-back audio, clears `agent_speech`,
    /// and returns any bar `'agent'` content back to `'home'`.
    pub fn stop_talkback(&self) {
        self.speech.clear();
        *lock(&self.agent_speech) = None;
        let mut bar = lock(&self.bar);
        if let Some(state) = bar.as_mut() {
            if state.content == crate::bar::Content::Agent {
                state.content = crate::bar::Content::Home;
                state.stage = crate::bar::BarStage::Press;
                state.countdown = None;
                state.fading = false;
                state.agent = None;
            }
        }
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
            if current.audio_alerts {
                let cue = if line.kind == speak::NoticeKind::NeedsYou {
                    crate::speech::AlertCue::NeedsYou
                } else {
                    crate::speech::AlertCue::Summary
                };
                speech.play_alert_cue(cue);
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

    pub fn observe_wingsuit_voice_route(&self, notify: impl Fn(String) + Send + Sync + 'static) {
        *lock(&self.on_wingsuit_voice_route) = Some(Arc::new(notify));
    }

    pub fn observe_agent_playback(&self, notify: impl Fn(&AgentLine, u64) + Send + Sync + 'static) {
        let activity = Arc::clone(&self.activity);
        self.speech.on_played(Arc::new(move |line, duration_ms, generation| {
            if generation != activity.agent_generation() {
                return;
            }
            let now = automater_std::time::OffsetDateTime::now_utc();
            let id = speak::random_hex(16).unwrap_or_else(|_| now.unix_timestamp_nanos().to_string());
            let entry = AgentLine {
                id,
                text: line.text,
                at: now.format(&automater_std::time::format_description::well_known::Rfc3339).unwrap_or_default(),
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

    /// Persists the user's dragged desktop position for Mini's floating bar.
    pub fn set_window_position(&self, pos: Option<settings::WindowPosition>) -> Result<(), String> {
        if self.current_settings().window_position == pos {
            return Ok(());
        }
        self.update_settings(|settings| settings.window_position = pos)
    }

    /// Atomically persists the user's horizontally resized bar width and resulting desktop position.
    pub fn set_bar_width_and_position(
        &self,
        bar_width: Option<u32>,
        pos: Option<settings::WindowPosition>,
    ) -> Result<(), String> {
        let clamped = bar_width.map(settings::clamp_user_bar_width);
        let cur = self.current_settings();
        if cur.bar_width == clamped && cur.window_position == pos {
            return Ok(());
        }
        self.update_settings(|settings| {
            settings.bar_width = clamped;
            if let Some(wp) = pos {
                settings.window_position = Some(wp);
            }
        })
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
        let mut settings = self.settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default();
        if speak::receiver_path(&self.automater_home).is_file() {
            settings.summary_receiver = speak::read_receiver_preference(&self.automater_home);
        }
        settings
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
        let rev = self.activity.revision();
        let needs_recent = {
            let cache = lock(&self.ticker);
            cache.recent_takes_revision != Some(rev)
        };
        let refreshed_recent = needs_recent.then(|| self.activity.recent_takes(RECENT_TAKES_SNAPSHOT_LIMIT));
        let (last_take_preview, last_take_id, last_take_at, recent_takes, news_headlines) = {
            let mut cache = lock(&self.ticker);
            if let Some(takes) = refreshed_recent {
                let (next_preview, next_id, next_at) = match takes.first() {
                    Some(newest) => (
                        Some(compact_preview(&newest.text, 120)),
                        Some(newest.id.clone()),
                        Some(newest.at.clone()),
                    ),
                    None => (None, None, None),
                };
                cache.recent_takes = takes;
                cache.recent_takes_revision = Some(rev);
                cache.last_take_preview = next_preview;
                cache.last_take_id = next_id;
                cache.last_take_at = next_at;
                cache.last_take_revision = Some(rev);
            }
            let (preview, id, at) = if let Some(ref result) = take.last_result {
                (
                    Some(compact_preview(&result.text, 120)),
                    Some(result.id.clone()),
                    Some(result.at.clone()),
                )
            } else {
                (
                    cache.last_take_preview.clone(),
                    cache.last_take_id.clone(),
                    cache.last_take_at.clone(),
                )
            };
            (preview, id, at, cache.recent_takes.clone(), cache.news_headlines.clone())
        };
        let (lite_presence, desktop_presence, core_presence) = {
            let cache = lock(&self.lite_presence);
            (cache.value, cache.desktop, cache.core.clone())
        };
        let active_app = if settings.app_context_enabled {
            lock(&self.active_app).clone()
        } else {
            None
        };
        let effective_lens = effective_lens_for(&settings, active_app.as_ref());
        let jev_enabled = settings.jev_enabled;
        let wingsuit_snap = self
            .wingsuit
            .snapshot_with_voice_and_jev(self.wingsuit_voice.snapshot(), jev_enabled);
        let model_speeds = if self.official && self.wingsuit.is_hosted_opted_in() {
            lock(&self.model_speeds).snapshot()
        } else {
            Vec::new()
        };
        MiniState {
            version: self.version.clone(),
            official: self.official,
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
                codex_answers: self.codex_answers(),
                ..talk_back_state(&settings, self.endpoint_state())
            },
            hotkey_state: self.hotkey.status(hotkey::parse(&settings.hotkey).ok()),
            settings,
            dictionary: self.dictionary.entries(),
            correction_learning_supported: crate::corrections::supported(),
            mics: self.mics.lock().map(|mics| mics.clone()).unwrap_or_default(),
            platform: Platform::current(),
            bar: lock(&self.bar).clone(),
            activity_revision: rev,
            usage: lock(&self.usage).snapshot(),
            chats: self.chats.summary(),
            wingsuit: wingsuit_snap,
            last_take_preview,
            last_take_id,
            last_take_at,
            recent_takes,
            news_headlines,
            model_speeds,
            lite_presence,
            desktop_presence,
            core_presence,
            active_app,
            pad_capture_armed: self.pad_capture_armed(),
            private_mode: self.private_mode(),
            effective_lens,
            last_latency: take.last_latency,
            agent_speech: lock(&self.agent_speech).clone(),
            shortcut_status: *lock(&self.shortcut_status),
        }
    }
}

fn codex_not_changed(_: String) -> String {
    "codex_hooks_not_changed".into()
}

/// Pure resolver: returns the saved per-app profile lens when `app_context_enabled`
/// is on and the active app matches a saved profile, else `settings.voice_lens`.
pub fn effective_lens_for(
    settings: &Settings,
    active_app: Option<&ActiveAppContext>,
) -> VoiceLens {
    if settings.app_context_enabled {
        if let Some(app) = active_app {
            if let Some(key) = settings::normalize_app_profile_key(&app.process) {
                if let Some(&lens) = settings.app_voice_profiles.get(&key) {
                    return lens;
                }
            }
        }
    }
    settings.voice_lens
}

fn append_note_to_settings(
    settings_cell: &Mutex<Settings>,
    app_data_dir: &Path,
    text: &str,
) -> Result<(), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut current = lock(settings_cell);
    let combined = if current.note.is_empty() {
        trimmed.to_owned()
    } else if current.note.ends_with('\n') {
        format!("{}{}", current.note, trimmed)
    } else {
        format!("{}\n{}", current.note, trimmed)
    };
    if combined.len() > settings::MAX_NOTE_BYTES {
        return Err("note_too_large".into());
    }
    let mut next = current.clone();
    next.note = combined;
    settings::save(&settings::settings_path(app_data_dir), &next)
        .map_err(|error| format!("settings_not_saved: {error}"))?;
    *current = next;
    Ok(())
}

fn compact_preview(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn format_news_age(published_raw: &str, now: SystemTime) -> Option<String> {
    let published = automater_std::time::OffsetDateTime::parse(
        published_raw.trim(),
        &automater_std::time::format_description::well_known::Rfc3339,
    )
    .ok()?;
    let now_dt = automater_std::time::OffsetDateTime::from(now);
    let secs = (now_dt - published).whole_seconds();
    if secs < 60 {
        Some("now".to_string())
    } else if secs < 3600 {
        Some(format!("{}m", secs / 60))
    } else if secs < 86_400 {
        Some(format!("{}h", secs / 3600))
    } else {
        Some(format!("{}d", secs / 86_400))
    }
}

pub(crate) fn parse_cached_news_headlines(bytes: &[u8], now: SystemTime) -> Vec<TickerNewsItem> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let items = val
        .get("articles")
        .and_then(|v| v.as_array())
        .or_else(|| val.get("items").and_then(|v| v.as_array()))
        .or_else(|| val.get("stories").and_then(|v| v.as_array()))
        .or_else(|| {
            val.get("feed")
                .and_then(|f| f.get("items").or_else(|| f.get("stories")))
                .and_then(|v| v.as_array())
        })
        .or_else(|| val.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len().min(MAX_TICKER_HEADLINES));
    for item in items {
        if out.len() >= MAX_TICKER_HEADLINES {
            break;
        }
        let Some(raw_title) = item
            .get("title")
            .or_else(|| item.get("headline"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let title = compact_preview(raw_title, 120);
        if title.is_empty() {
            continue;
        }
        let raw_source = item
            .get("source")
            .or_else(|| item.get("sourceName"))
            .and_then(|v| v.as_str())
            .or_else(|| item.get("author").and_then(|a| a.get("name")).and_then(|v| v.as_str()))
            .or_else(|| {
                item.get("_automater")
                    .and_then(|a| a.get("source_name"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("AI News");
        let source = compact_preview(raw_source, 40);
        let url = item
            .get("url")
            .or_else(|| item.get("external_url"))
            .or_else(|| item.get("link"))
            .and_then(|v| v.as_str())
            .and_then(model_speeds::validate_https_url);
        let age_label = item
            .get("publishedAt")
            .or_else(|| item.get("published_at"))
            .or_else(|| item.get("date_published"))
            .and_then(|v| v.as_str())
            .and_then(|raw| format_news_age(raw, now));
        out.push(TickerNewsItem {
            title,
            source: if source.is_empty() { "AI News".to_string() } else { source },
            url,
            age_label,
        });
    }
    out
}

fn split_speech_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        cur.push(ch);
        let at_end = idx + 1 == chars.len();
        let next_space = chars.get(idx + 1).is_some_and(|c| c.is_whitespace());
        if (matches!(ch, '.' | '!' | '?') && (at_end || next_space)) || at_end {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            cur.clear();
        }
    }
    if out.is_empty() && !text.trim().is_empty() {
        out.push(text.trim().to_string());
    }
    out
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

/// In community builds (`!official`), promote pinned upstream URLs
/// (HuggingFace / GitHub Releases) to primary and drop the Automater CDN
/// mirror so community builds never contact `media.automater.ai`.
pub(crate) fn apply_edition_voice_urls(
    mut entry: VoiceModelCatalogEntry,
    official: bool,
) -> VoiceModelCatalogEntry {
    if official {
        return entry;
    }
    for file in &mut entry.files {
        if let Some(upstream) = file.fallback_url.take() {
            file.url = upstream;
        }
    }
    if let Some(archive) = &mut entry.archive {
        if let Some(upstream) = archive.fallback_url.take() {
            archive.url = upstream;
        }
    }
    entry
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
        codex_answers: None,
        voice_model: VoiceModelState { state: FileState::Missing, total_bytes: 0, done_bytes: 0 },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        answers,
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
        let now = automater_std::time::OffsetDateTime::now_utc()
            .format(&automater_std::time::format_description::well_known::Rfc3339)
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
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut(crate::settings::DEFAULT_HOTKEY)]);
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
        assert_eq!(registered.lock().expect("registered").as_slice(), [shortcut(crate::settings::DEFAULT_HOTKEY)]);
        assert_eq!(owner_state(&host.seat, &host.shared).owner, Owner::This);
        assert!(!host.poll_seat());
    }

    #[test]
    fn a_refused_hotkey_gives_the_seat_back_and_a_settings_change_applies_at_once() {
        let scratch = Scratch::new("hotkey-refused");
        let fake = FakeRegistrar::default();
        let (registered, attempts, refuse) =
            (Arc::clone(&fake.registered), Arc::clone(&fake.attempts), Arc::clone(&fake.refuse));
        refuse.lock().expect("refuse").push(shortcut(crate::settings::DEFAULT_HOTKEY));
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
            host.set_settings(patch(serde_json::json!({ "hotkey": crate::settings::DEFAULT_HOTKEY }))),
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
        refuse.lock().expect("refuse").push(shortcut(crate::settings::DEFAULT_HOTKEY));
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
        others.lock().expect("others").push(shortcut(crate::settings::DEFAULT_HOTKEY));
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
        // Disable alert chimes here so FakeSink assertions track exact Kokoro WAV plays.
        host.set_settings(serde_json::from_value(serde_json::json!({ "audioAlerts": false })).expect("patch")).expect("disable alerts");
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
    fn summary_receiver_syncs_with_receiver_json_and_writes_atomically_on_set_settings() {
        let scratch = Scratch::new("host-summary-receiver");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        assert_eq!(host.snapshot().settings.summary_receiver, "auto");

        // External write to ~/.automater/voice/receiver.json is reflected on snapshot/read.
        speak::write_receiver_preference(&host.automater_home, "lite").expect("external write");
        assert_eq!(host.current_settings().summary_receiver, "lite");
        assert_eq!(host.snapshot().settings.summary_receiver, "lite");

        // Updating via set_settings validates and writes receiver.json atomically.
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "summaryReceiver": "mini" })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        assert_eq!(speak::read_receiver_preference(&host.automater_home), "mini");
        assert_eq!(host.snapshot().settings.summary_receiver, "mini");

        // Invalid summaryReceiver is refused without changing receiver.json.
        let bad = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "summaryReceiver": "invalid" })).expect("patch");
        assert_eq!(host.set_settings(bad), Err("invalid_summary_receiver".into()));
        assert_eq!(speak::read_receiver_preference(&host.automater_home), "mini");
    }

    #[test]
    fn incoming_speak_plays_summary_chime_when_audio_alerts_enabled_and_not_busy() {
        use crate::{engine::tests::fake_engine, speak::tests::post, speech::{AlertCue, ALERT_CUE_RATE, tests::FakeSink}};
        let scratch = Scratch::new("talk-back-chime");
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
        install_voice(&scratch.0.join("models"));
        assert_eq!(host.set_talk_back_enabled(true, quiet()), Ok(()));

        let address = host.snapshot().talk_back.endpoint.address.expect("listening");
        let document: serde_json::Value =
            serde_json::from_slice(&fs::read(speak::endpoint_path(&host.automater_home)).expect("file")).expect("json");
        let token = document["token"].as_str().expect("token");
        let (status, _) = post(&address, "/speak", Some(token), r#"{"text":"All done!"}"#);
        assert_eq!(status, 202);
        let played = sink.wait_for(2);
        let expected_cue = ((ALERT_CUE_RATE as usize * AlertCue::Summary.duration_ms()) / 1_000, ALERT_CUE_RATE, AlertCue::Summary.volume());
        assert!(played.contains(&expected_cue), "expected Summary cue in {played:?}");
        assert!(played.contains(&(900, 24_000, 1.0)), "expected Kokoro line in {played:?}");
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
        assert_eq!(
            state["talkBack"]["projects"],
            serde_json::json!([{ "path": path, "name": "shop-frontend", "hooksInstalled": 3, "answersOn": true }])
        );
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

    /// A host with its own Codex folder and Mini's program named.
    fn answering_host(scratch: &Scratch) -> MiniHost {
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        host.mini_exe = Some(scratch.0.join("bin").join("automater-mini"));
        host.codex_home = scratch.0.join("codex");
        host
    }

    fn project_in(scratch: &Scratch, name: &str) -> PathBuf {
        let project = scratch.0.join(name);
        fs::create_dir_all(&project).expect("project");
        project
    }

    /// Whether answers are on for each project, and whether the way in is open.
    fn answers_of(host: &MiniHost) -> (Vec<bool>, bool) {
        let on = host.snapshot().talk_back.projects.iter().map(|project| project.answers_on).collect();
        (on, answers::endpoint_path(&host.automater_home).exists())
    }

    #[test]
    fn answers_come_with_a_project_and_go_with_the_last_one() {
        let scratch = Scratch::new("answers-projects");
        let host = answering_host(&scratch);
        let (shop, blog) = (project_in(&scratch, "shop"), project_in(&scratch, "blog"));
        assert_eq!(answers_of(&host), (vec![], false));

        assert_eq!(host.add_hook_project(&shop), Ok(()));
        assert_eq!(host.add_hook_project(&blog), Ok(()));
        assert_eq!(answers_of(&host), (vec![true, true], true));
        assert_eq!(host.remove_hook_project(&shop.to_string_lossy()), Ok(()));
        assert_eq!(answers_of(&host), (vec![true], true), "the other project still asks");
        assert_eq!(host.remove_hook_project(&blog.to_string_lossy()), Ok(()));
        assert_eq!(answers_of(&host), (vec![], false));
    }

    #[test]
    fn a_project_of_before_stays_as_it_is_until_the_person_turns_answers_on() {
        let scratch = Scratch::new("answers-older-project");
        let host = answering_host(&scratch);
        let shop = project_in(&scratch, "shop");
        let path = shop.to_string_lossy().into_owned();
        // What an earlier Mini left: the three hooks for the voice.
        host.add_hook_project(&shop).expect("added");
        let file = hooks_installer::settings_path(&shop);
        let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&file).expect("file")).expect("json");
        settings["hooks"].as_object_mut().expect("hooks").remove("PermissionRequest");
        fs::write(&file, settings.to_string()).expect("older");
        host.stop_answers();
        let before = fs::read(&file).expect("file");

        host.resume_answers();
        assert_eq!(answers_of(&host), (vec![false], false));
        assert_eq!(fs::read(&file).expect("file"), before, "starting Mini changes no project");
        assert_eq!(host.turn_on_answers("/not/saved"), Err("hooks_not_installed".into()));

        assert_eq!(host.turn_on_answers(&path), Ok(()));
        assert_eq!(answers_of(&host), (vec![true], true));
        let project = &host.snapshot().talk_back.projects[0];
        assert_eq!((project.path.as_str(), project.hooks_installed), (path.as_str(), 3), "the same project, not a second one");
    }

    #[test]
    fn mini_listens_again_after_a_start_and_lets_go_when_it_quits() {
        let scratch = Scratch::new("answers-restart");
        let host = answering_host(&scratch);
        let shop = project_in(&scratch, "shop");
        host.add_hook_project(&shop).expect("added");
        host.stop_answers();
        assert_eq!(answers_of(&host), (vec![false], false), "nobody would answer");
        drop(host);

        let host = answering_host(&scratch);
        let file = hooks_installer::settings_path(&shop);
        let before = fs::read(&file).expect("file");
        host.resume_answers();
        assert_eq!(answers_of(&host), (vec![true], true));
        assert_eq!(fs::read(&file).expect("file"), before);
        assert!(!host.codex_home.exists());
        drop(host);
        assert!(!answers::endpoint_path(&answering_host(&scratch).automater_home).exists());
    }

    #[test]
    fn codex_asks_mini_as_long_as_a_project_does() {
        let scratch = Scratch::new("answers-codex");
        let host = answering_host(&scratch);
        let (shop, blog) = (project_in(&scratch, "shop"), project_in(&scratch, "blog"));
        let codex = || host.snapshot().talk_back.codex_answers;
        host.add_hook_project(&shop).expect("added");
        assert_eq!(codex(), None, "no Codex here");
        assert!(!host.codex_home.exists(), "and none is made up");

        // Codex comes later: the same button turns it on.
        fs::create_dir_all(&host.codex_home).expect("codex");
        assert_eq!(codex(), Some(false));
        assert_eq!(host.turn_on_answers(&shop.to_string_lossy()), Ok(()));
        assert_eq!(codex(), Some(true));
        host.stop_answers();
        assert_eq!(codex(), Some(false), "nobody would answer");
        host.add_hook_project(&blog).expect("added");
        host.remove_hook_project(&shop.to_string_lossy()).expect("removed");
        assert_eq!(codex(), Some(true), "one project is left");
        host.remove_hook_project(&blog.to_string_lossy()).expect("removed");
        assert_eq!(codex(), Some(false));
        let hooks = fs::read_to_string(hooks_installer::codex_hooks_path(&host.codex_home)).expect("file");
        assert!(!hooks.contains("automater-mini"), "{hooks}");
    }

    #[test]
    fn a_removed_projects_open_question_goes_back_to_its_ai() {
        let scratch = Scratch::new("answers-removed");
        let host = answering_host(&scratch);
        let (shop, blog) = (project_in(&scratch, "shop"), project_in(&scratch, "blog"));
        host.add_hook_project(&shop).expect("added");
        host.add_hook_project(&blog).expect("added");
        let ask = |project: &Path, command: &str| {
            let before = host.wingsuit.answers.waiting().len();
            let mut document = answers::tests::document("Bash", serde_json::json!({ "command": command }));
            document["cwd"] = project.to_string_lossy().into();
            let hook = answers::call(&host.automater_home, serde_json::json!({ "agent": "claude", "hold": 0, "document": document })).expect("Mini");
            let until = Instant::now() + Duration::from_secs(5);
            while host.wingsuit.answers.waiting().len() == before && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            hook
        };
        let (mut of_shop, _of_blog) = (ask(&shop, "npm test"), ask(&blog, "hugo"));
        let texts = || host.wingsuit.answers.waiting().into_iter().map(|ask| ask.text).collect::<Vec<_>>();
        assert_eq!(texts(), ["npm test", "hugo"]);

        host.remove_hook_project(&shop.to_string_lossy()).expect("removed");
        assert_eq!(texts(), ["hugo"], "the other project's question stays");
        let asked = Instant::now();
        assert_eq!(answers::read_line(&mut of_shop), None);
        assert!(asked.elapsed() < Duration::from_secs(2), "Mini hung up");
    }

    #[test]
    fn projects_changed_at_the_same_time_do_not_undo_each_other() {
        let scratch = Scratch::new("answers-at-once");
        let host = answering_host(&scratch);
        fs::create_dir_all(&host.codex_home).expect("codex");
        let (odd, even): (Vec<_>, Vec<_>) = (0..8).map(|at| (at % 2 == 1, project_in(&scratch, &at.to_string()))).partition(|(odd, _)| *odd);
        let at_once = |adds: &[(bool, PathBuf)], removes: &[(bool, PathBuf)]| {
            let host = &host;
            std::thread::scope(|scope| {
                let adds = adds.iter().map(|(_, project)| scope.spawn(move || host.add_hook_project(project))).collect::<Vec<_>>();
                let removes = removes.iter().map(|(_, project)| scope.spawn(move || host.remove_hook_project(&project.to_string_lossy()))).collect::<Vec<_>>();
                adds.into_iter().chain(removes).map(|change| change.join().expect("change")).collect::<Vec<_>>()
            })
        };
        assert_eq!(at_once(&odd, &[]), vec![Ok(()); 4]);
        for round in 0..6 {
            let (adds, removes) = if round % 2 == 0 { (&even, &odd) } else { (&odd, &even) };
            assert_eq!(at_once(adds, removes), vec![Ok(()); 8], "round {round}");
            assert_eq!(answers_of(&host), (vec![true; 4], true), "round {round}");
            assert_eq!(host.snapshot().talk_back.codex_answers, Some(true), "round {round}");
        }
    }

    #[test]
    fn a_codex_file_mini_cannot_change_does_not_keep_claude_from_asking() {
        let scratch = Scratch::new("answers-codex-odd");
        let host = answering_host(&scratch);
        let shop = project_in(&scratch, "shop");
        fs::create_dir_all(&host.codex_home).expect("codex");
        fs::write(hooks_installer::codex_hooks_path(&host.codex_home), "// mine").expect("odd");
        assert_eq!(host.add_hook_project(&shop), Err("codex_hooks_not_changed".into()));
        assert_eq!(answers_of(&host), (vec![true], true));
        assert_eq!(host.snapshot().talk_back.codex_answers, Some(false));
        assert_eq!(host.remove_hook_project(&shop.to_string_lossy()), Err("codex_hooks_not_changed".into()));
        assert_eq!(answers_of(&host), (vec![], false), "the project itself is out");
        assert_eq!(fs::read(hooks_installer::codex_hooks_path(&host.codex_home)).expect("file"), b"// mine");
    }

    #[test]
    fn only_an_added_project_and_what_is_in_it_may_ask() {
        let scratch = Scratch::new("answers-scope");
        let host = answering_host(&scratch);
        let (shop, old) = (project_in(&scratch, "shop"), project_in(&scratch, "shop-old"));
        let (src, voice_only) = (project_in(&scratch, "shop/src"), project_in(&scratch, "voice-only"));
        host.add_hook_project(&shop).expect("added");
        host.add_hook_project(&voice_only).expect("added");
        fs::write(hooks_installer::settings_path(&voice_only), "{}").expect("without the entry");

        let is_added = host.is_added();
        assert!(is_added(&[shop.clone()]) && is_added(&[src.clone()]));
        assert!(is_added(&[scratch.0.clone(), src.join("..")]), "one of the folders is enough");
        for elsewhere in [old, voice_only, scratch.0.clone(), src.join("../.."), shop.join("gone"), PathBuf::new()] {
            assert!(!is_added(std::slice::from_ref(&elsewhere)), "{}", elsewhere.display());
        }
        assert!(!is_added(&[]));
        host.remove_hook_project(&shop.to_string_lossy()).expect("removed");
        assert!(!is_added(&[shop]), "it follows the list");
    }

    #[test]
    fn each_new_question_is_heard_once() {
        use crate::answers::{tests::{document, sit}, Outcome};
        let scratch = Scratch::new("answers-heard");
        let host = answering_host(&scratch);
        let desk = &host.wingsuit.answers;
        assert!(!host.is_news(&desk.waiting()));
        let command = || document("Bash", serde_json::json!({ "command": "npm test" }));
        let _first = sit(desk, command(), Outcome::Taken);
        assert!(host.is_news(&desk.waiting()));
        assert!(!host.is_news(&desk.waiting()), "it still waits, and nothing is new");
        let _second = sit(desk, command(), Outcome::Taken);
        assert!(host.is_news(&desk.waiting()));
        assert!(!host.is_news(&desk.waiting()[..1]), "one of them went");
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
        assert_eq!(state["settings"]["hotkey"], crate::settings::DEFAULT_HOTKEY);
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
    fn poll_usage_reads_lite_snapshot_writes_redacted_cache_and_clears_on_deselect() {
        let scratch = Scratch::new("usage-lite-bridge");
        let shared = shared_in(&scratch.0.join("shared"));
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared.clone(),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let clock = hand_clock(&mut host);
        let now_rfc = automater_std::time::OffsetDateTime::from(*lock(&clock))
            .format(&automater_std::time::format_description::well_known::Rfc3339)
            .expect("rfc3339");
        let snap_path = shared.read_path(paths::USAGE_SNAPSHOT_FILE);
        fs::create_dir_all(snap_path.parent().expect("dir")).expect("dir");
        fs::write(
            &snap_path,
            serde_json::json!({
                "version": 1,
                "writtenAt": now_rfc,
                "writer": "lite",
                "providers": [{
                    "provider": "claude",
                    "label": "Claude",
                    "capturedAt": now_rfc,
                    "plan": "Max",
                    "emailMasked": "r***@automater.ai",
                    "windows": [
                        { "id": "five_hour", "label": "5-hour", "usedPercent": 42.5, "resetsAt": null },
                        { "id": "weekly", "label": "Weekly", "usedPercent": 61.0, "resetsAt": null }
                    ]
                }]
            })
            .to_string(),
        )
        .expect("snapshot");

        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "usageProviders": ["claude"] })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        assert!(host.poll_usage(true));
        let path = host.app_data_dir.join("usage-rings.json");
        let cache = fs::read_to_string(&path).expect("MCP receives the completed Lite snapshot");
        assert!(cache.contains("42.5") && !cache.contains("r***@automater.ai"));
        host.set_settings(serde_json::from_value(serde_json::json!({"usageProviders":[]})).unwrap()).unwrap();
        assert!(!path.exists(), "deselecting a provider clears its cached reading");
    }

    #[test]
    fn poll_usage_never_reads_provider_creds_and_reports_needs_lite_without_snapshot() {
        let scratch = Scratch::new("usage-no-creds");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        write_claude_creds(&host.home);
        let patch = serde_json::from_value::<SettingsPatch>(serde_json::json!({ "usageProviders": ["claude"] })).expect("patch");
        assert_eq!(host.set_settings(patch), Ok(()));
        assert!(host.poll_usage(false), "picking marks the poll due");
        let snap = host.snapshot();
        assert_eq!(snap.usage.readings.len(), 1);
        assert_eq!(snap.usage.readings[0].state, usage::UsageState::NeedsLite);
        assert_eq!(snap.usage.readings[0].source, usage::UsageSource::Lite);
    }

    #[test]
    fn poll_ticker_reads_local_cached_news_and_newest_take_without_network() {
        let scratch = Scratch::new("ticker-cache");
        let app_data = scratch.0.join("ai.automater.mini");
        let shared_dir = scratch.0.join("shared");
        fs::create_dir_all(&shared_dir).expect("shared dir");
        fs::write(
            shared_dir.join("ai-news.json"),
            serde_json::json!({
                "feed": {
                    "items": [
                        {
                            "title": "  Claude 4.5 ships faster tool streaming  ",
                            "source": "Anthropic",
                            "url": "https://anthropic.com/news/claude",
                            "publishedAt": "2026-11-11T14:30:00Z"
                        },
                        {
                            "title": "Unsafe link ignored",
                            "source": "Test",
                            "url": "javascript:alert(1)"
                        }
                    ]
                }
            })
            .to_string(),
        )
        .expect("write news cache");

        let mut host = MiniHost::new(
            app_data,
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        host.clock = Box::new(|| {
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_409_200) // 2026-11-11T15:00:00Z
        });
        host.activity
            .append_take(
                0,
                &Take {
                    id: "take-99".to_string(),
                    text: "ship concept c dynamic island pill".to_string(),
                    at: "2026-11-11T14:58:00Z".to_string(),
                    ts: Some(1_794_409_080_000),
                    engine: "local".to_string(),
                    model: "parakeet-tdt-0.6b-v3".to_string(),
                    inserted: true,
                    duration_ms: Some(1200),
                    kept: None,
                    raw_text: None,
                    dictionary_text: None,
                    snippet_triggered: None,
                    snippet_warning: None,
                    lens: None,
                    routed_to_pad: None,
                },
            )
            .expect("append take");

        assert!(host.poll_ticker(true));
        let snap = host.snapshot();
        assert_eq!(snap.last_take_id.as_deref(), Some("take-99"));
        assert_eq!(snap.last_take_preview.as_deref(), Some("ship concept c dynamic island pill"));
        assert_eq!(snap.news_headlines.len(), 2);
        assert_eq!(snap.news_headlines[0].title, "Claude 4.5 ships faster tool streaming");
        assert_eq!(snap.news_headlines[0].source, "Anthropic");
        assert_eq!(snap.news_headlines[0].url.as_deref(), Some("https://anthropic.com/news/claude"));
        assert_eq!(snap.news_headlines[0].age_label.as_deref(), Some("30m"));
        assert_eq!(snap.news_headlines[1].url, None, "non-https URLs must be stripped");
        assert_eq!(host.ticker_news_url(0).as_deref(), Some("https://anthropic.com/news/claude"));
        assert_eq!(host.ticker_news_url(1), None);
        assert_eq!(snap.recent_takes.len(), 1);
        assert_eq!(snap.recent_takes[0].id, "take-99");
        assert_eq!(snap.lite_presence, LitePresence::Absent);
    }

    #[test]
    fn poll_lite_presence_caches_for_30_seconds_and_exposes_state() {
        let scratch = Scratch::new("lite-presence-poll");
        let shared_dir = scratch.0.join("shared");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&shared_dir),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let clock = hand_clock(&mut host);
        assert!(!host.poll_lite_presence(false), "initial absent matches default");
        assert_eq!(host.snapshot().lite_presence, LitePresence::Absent);

        // Install fake Lite binary & wake descriptor; before 30 s elapsed, cache holds.
        let fake_exe = scratch.0.join("automater-lite");
        fs::write(&fake_exe, b"bin").expect("exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake_exe, fs::Permissions::from_mode(0o755)).expect("exec");
        }
        let wake = shared_dir.join(presence::LITE_APP_WAKE_FILE);
        fs::create_dir_all(wake.parent().expect("dir")).expect("dir");
        fs::write(&wake, serde_json::json!({ "executable": fake_exe }).to_string()).expect("wake");
        advance(&clock, 10);
        assert!(!host.poll_lite_presence(false), "throttled within 30 s");
        assert_eq!(host.snapshot().lite_presence, LitePresence::Absent);

        advance(&clock, 25);
        assert!(host.poll_lite_presence(false), "refreshed after 30 s");
        assert_eq!(host.snapshot().lite_presence, LitePresence::Installed);
    }

    #[test]
    fn external_target_cache_expires_after_15s_and_evicts_immediately_on_unavailable_foreground() {
        let scratch = Scratch::new("external-target-ttl");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        // Use PID 1 on Linux (alive init process) or a non-self PID on other platforms.
        let live_pid = if cfg!(target_os = "linux") { 1 } else { 4_242 };
        let slack = paste::Target { window: 0x1111, process_id: live_pid };
        let t0 = Instant::now();

        host.record_foreground(paste::ForegroundObservation::External(slack), t0);
        // While Mini itself is foreground within 15s, cached target stays valid.
        host.record_foreground(paste::ForegroundObservation::SelfApp, t0 + Duration::from_secs(5));
        #[cfg(target_os = "linux")]
        assert_eq!(host.fresh_external_target_at(t0 + Duration::from_secs(5)), Some(slack));

        // After 15s TTL, target expires cleanly.
        assert_eq!(host.fresh_external_target_at(t0 + Duration::from_secs(16)), None);

        // Re-observe Slack, then observe Unavailable foreground -> immediately evicted!
        host.record_foreground(paste::ForegroundObservation::External(slack), t0);
        host.record_foreground(paste::ForegroundObservation::Unavailable, t0 + Duration::from_secs(1));
        assert_eq!(host.fresh_external_target_at(t0 + Duration::from_secs(1)), None);
    }

    #[test]
    fn shortcut_status_and_pad_capture_armed_are_exposed_in_snapshot() {
        let scratch = Scratch::new("shortcut-status");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        host.set_shortcut_status(ShortcutStatus {
            wingsuit: true,
            search: true,
            pad: false,
            clipboard: false,
        });
        host.set_pad_capture_armed(true);
        let json = serde_json::to_value(host.snapshot()).expect("json");
        assert_eq!(json["padCaptureArmed"], true);
        assert_eq!(
            json["shortcutStatus"],
            serde_json::json!({
                "wingsuit": true,
                "search": true,
                "pad": false,
                "clipboard": false
            })
        );
    }

    #[test]
    fn app_voice_profiles_and_private_mode_resolution_work_in_mini_host() {
        let scratch = Scratch::new("host-app-profiles-private");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        assert_eq!(host.effective_lens(), VoiceLens::Raw);
        assert!(!host.private_mode());

        // Set global lens Clean, per-app profile for `code` = Code.
        host.set_settings(
            serde_json::from_value(serde_json::json!({ "voiceLens": "clean" })).unwrap(),
        )
        .unwrap();
        host.set_app_voice_profile("  Code.EXE ", Some(VoiceLens::Code))
            .unwrap();
        assert_eq!(host.effective_lens(), VoiceLens::Clean, "no active app falls back to global");

        host.set_active_app_for_test(paste::classify_app("code"));
        assert_eq!(host.effective_lens(), VoiceLens::Code);
        assert_eq!(host.snapshot().effective_lens, VoiceLens::Code);

        // Switching app context off disables per-app profile override cleanly.
        host.set_settings(
            serde_json::from_value(serde_json::json!({ "appContextEnabled": false })).unwrap(),
        )
        .unwrap();
        assert_eq!(host.effective_lens(), VoiceLens::Clean);

        // Re-enable app context and remove profile -> falls back to global Clean.
        host.set_settings(
            serde_json::from_value(serde_json::json!({ "appContextEnabled": true })).unwrap(),
        )
        .unwrap();
        assert_eq!(host.effective_lens(), VoiceLens::Code);
        host.set_app_voice_profile("code", None).unwrap();
        assert_eq!(host.effective_lens(), VoiceLens::Clean);

        // Private mode is strictly ephemeral (never written to settings.json).
        host.set_private_mode(true);
        assert!(host.snapshot().private_mode);
        let raw_settings = fs::read_to_string(settings::settings_path(&host.app_data_dir)).unwrap();
        assert!(!raw_settings.contains("privateMode"));
        let reloaded_host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        assert!(!reloaded_host.private_mode());
    }

    #[test]
    fn saving_typesafe_key_auto_enables_jev_flag_and_clearing_disables_it() {
        let scratch = Scratch::new("host-jev-autoflag");
        // Share only this test's in-memory keyring across simulated restarts.
        let store = Arc::new(crate::wingsuit::InMemoryWingsuitStore::default());
        let load_host = || {
            let app_data = scratch.0.join("app-data");
            let shared = shared_in(&scratch.0.join("shared"));
            let wingsuit = crate::wingsuit::MiniWingsuit::new_in_dir_with_store(
                &app_data,
                &shared.write_dir,
                store.clone(),
            );
            MiniHost::new_with_wingsuit(
                app_data,
                shared,
                scratch.0.join("models"),
                "0.1.0".to_string(),
                Arc::new(wingsuit),
            )
        };
        let host = load_host();
        assert!(!host.current_settings().jev_enabled);
        assert!(!host.wingsuit.has_jev_key());

        // Saving a non-empty TypeSafe key flips the feature flag on and persists it.
        host.set_wingsuit_api_key("typesafe", "ts_test_key_12345").unwrap();
        assert!(host.current_settings().jev_enabled);
        assert!(host.wingsuit.has_jev_key());
        assert!(host.snapshot().wingsuit.jev_enabled);

        // User can still manually toggle Jev off without losing their saved key,
        // and reloading respects that explicit opt-out.
        host.set_settings(serde_json::from_value(serde_json::json!({ "jevEnabled": false })).unwrap())
            .unwrap();
        assert!(!host.current_settings().jev_enabled);
        assert!(host.current_settings().jev_manually_disabled);
        assert!(host.wingsuit.has_jev_key());

        let reloaded_opted_out = load_host();
        assert!(reloaded_opted_out.wingsuit.has_jev_key());
        assert!(!reloaded_opted_out.current_settings().jev_enabled);

        // Saving a key for another vendor does not touch jevEnabled.
        host.set_wingsuit_api_key("gemini", "AIza_test_key").unwrap();
        assert!(!host.current_settings().jev_enabled);

        // Re-saving TypeSafe key clears manual opt-out and turns Jev back on.
        host.set_wingsuit_api_key("jev", "ts_test_key_67890").unwrap();
        assert!(host.current_settings().jev_enabled);
        assert!(!host.current_settings().jev_manually_disabled);

        // Existing settings.json with default `jevEnabled: false` (no explicit disable)
        // still auto-enables Jev on boot once a key is present.
        let path = settings::settings_path(&scratch.0.join("app-data"));
        std::fs::write(&path, serde_json::json!({ "jevEnabled": false }).to_string()).unwrap();
        let reloaded_auto = load_host();
        assert!(reloaded_auto.wingsuit.has_jev_key());
        assert!(reloaded_auto.current_settings().jev_enabled);
        assert!(reloaded_auto.snapshot().wingsuit.jev_enabled);

        // Clearing TypeSafe key turns the feature flag back off.
        host.set_wingsuit_api_key("typesafe", "").unwrap();
        assert!(!host.current_settings().jev_enabled);
    }

    #[test]
    fn always_own_shortcut_persists_across_restarts_and_reclaims_from_lite() {
        let scratch = Scratch::new("always-own-shortcut");
        let shared = scratch.0.join("shared");
        let host = hotkey_host(&scratch, FakeRegistrar::default());
        write_lite(&host.automater_home, std::process::id(), SystemTime::now());
        foreign_lock(&shared, std::process::id());
        // Default behavior: yields to live foreign Lite lock.
        assert!(!host.poll_seat());
        assert!(!host.hotkey.is_armed());

        // Enabling alwaysOwnShortcut takes over immediately, writes shortcut-owner.json,
        // and claims both dictation-owner.lock and wingsuit-owner.lock.
        let enable: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "alwaysOwnShortcut": true })).unwrap();
        host.set_settings(enable).unwrap();
        assert!(host.current_settings().always_own_shortcut);
        assert!(host.hotkey.is_armed());
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
        assert!(automater_wingsuit_core::mini_is_preferred_shortcut_owner(&shared));
        assert_eq!(host.wingsuit.snapshot().owner, automater_wingsuit_core::WingsuitOwner::ThisApp);

        // Simulate Mini restart while Lite reclaimed dictation-owner.lock in between:
        // on startup poll_seat(), Mini automatically reclaims without manual Take over.
        drop(host);
        foreign_lock(&shared, std::process::id());
        let restarted = hotkey_host(&scratch, FakeRegistrar::default());
        assert!(restarted.current_settings().always_own_shortcut);
        assert!(restarted.poll_seat());
        assert!(restarted.hotkey.is_armed());
        assert_eq!(lock_json(&shared)["appId"], MINI_APP.app_id);
        assert_eq!(restarted.owner_state().owner, Owner::This);

        // Turning it off resets shortcut-owner.json back to "auto".
        let disable: SettingsPatch =
            serde_json::from_value(serde_json::json!({ "alwaysOwnShortcut": false })).unwrap();
        restarted.set_settings(disable).unwrap();
        assert!(!automater_wingsuit_core::mini_is_preferred_shortcut_owner(&shared));
    }

    #[test]
    fn stop_talkback_clears_speech_caption_and_resets_bar_agent_to_home() {
        let scratch = Scratch::new("host-stop-talkback");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        // Simulate active speech caption and bar showing Agent content.
        host.update_agent_speech(
            &crate::speech::Caption::Playing {
                text: "Deploying build now.",
                duration_ms: 1800,
                kind: crate::speak::NoticeKind::Agent,
            },
            0,
        );
        *lock(&host.bar) = Some(crate::bar::BarState {
            content: crate::bar::Content::Agent,
            stage: crate::bar::BarStage::Press,
            countdown: None,
            fading: false,
            agent: None,
        });
        let before = host.snapshot();
        assert_eq!(
            before.agent_speech.as_ref().map(|c| c.text.as_str()),
            Some("Deploying build now.")
        );
        assert_eq!(before.bar.as_ref().map(|b| b.content), Some(crate::bar::Content::Agent));

        host.stop_talkback();
        let after = host.snapshot();
        assert_eq!(after.agent_speech, None);
        assert_eq!(after.bar.as_ref().map(|b| b.content), Some(crate::bar::Content::Home));
    }

    #[test]
    fn handle_hotkey_routes_dictate_control_and_search_actions() {
        use automater_hotkey::ShortcutState;
        let scratch = Scratch::new("host-default-hotkey-action");
        let host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let key = |state| KeyEvent { state, target: None };

        // Default is Dictate.
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Pressed), quiet(), None),
            HotkeyDispatch::Dictate
        );
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Released), quiet(), None),
            HotkeyDispatch::Dictate
        );

        // Search mode: Press::Start returns Search, Release returns None.
        host.set_settings(
            serde_json::from_value(serde_json::json!({ "defaultHotkeyAction": "search" })).unwrap(),
        )
        .unwrap();
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Pressed), quiet(), None),
            HotkeyDispatch::Search
        );
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Released), quiet(), None),
            HotkeyDispatch::None
        );

        // Control mode in Hold: Pressed -> ControlStart, Released -> ControlStop.
        host.set_settings(
            serde_json::from_value(serde_json::json!({
                "defaultHotkeyAction": "control",
                "hotkeyMode": "hold"
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Pressed), quiet(), None),
            HotkeyDispatch::ControlStart
        );
        assert_eq!(
            host.handle_hotkey(key(ShortcutState::Released), quiet(), None),
            HotkeyDispatch::ControlStop
        );
    }

    #[test]
    fn model_speeds_and_public_news_respect_official_and_local_only_guards() {
        let scratch = Scratch::new("host-public-feeds");
        let mut host = MiniHost::new(
            scratch.0.join("app-data"),
            shared_in(&scratch.0.join("shared")),
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let clock = hand_clock(&mut host);
        let now_ms = (*lock(&clock))
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let speeds_http = Arc::new(model_speeds::tests::FakeFeedHttp::ok(
            serde_json::json!({
                "status": "ready",
                "rows": [{
                    "provider": "anthropic",
                    "model": "claude-sonnet-4-6",
                    "firstTokenMs": 390.0,
                    "tokensPerSecond": 84.5,
                    "measuredAtMs": now_ms - 1000,
                    "samples": 9,
                    "source": "hosted"
                }]
            })
            .to_string()
            .into_bytes(),
        ));
        host.public_feed_http = speeds_http.clone();

        // BYOK provider (`openai:gpt-5`): NOT opted into Automater Fast -> zero HTTP calls even on official builds!
        host.wingsuit.set_provider("openai:gpt-5".into()).unwrap();
        assert!(!host.wingsuit.is_local_only());
        assert!(!host.wingsuit.is_hosted_opted_in());

        // Community build (official == false): zero HTTP calls, empty model_speeds.
        host.official = false;
        assert!(!host.poll_model_speeds(true));
        assert!(speeds_http.calls().is_empty());
        assert!(host.snapshot().model_speeds.is_empty());

        // Official build + BYOK (not opted into Automater Fast): still zero HTTP calls!
        host.official = true;
        assert!(!host.poll_model_speeds(true));
        assert!(speeds_http.calls().is_empty());
        assert!(host.snapshot().model_speeds.is_empty());

        #[cfg(feature = "hosted-optin")]
        {
            // Official build + explicit Automater Fast opt-in: fetches speeds and exposes in snapshot.
            host.wingsuit.set_provider("automater:fast".into()).unwrap();
            assert!(host.wingsuit.is_hosted_opted_in());
            assert!(host.poll_model_speeds(false));
            assert_eq!(speeds_http.calls().len(), 1);
            let snap = host.snapshot();
            assert_eq!(snap.model_speeds.len(), 1);
            assert_eq!(snap.model_speeds[0].usage_provider_id, Some(usage::UsageProviderId::Claude));

            // Within 15-min cache TTL: poll_model_speeds(false) makes no extra call.
            advance(&clock, 60);
            assert!(!host.poll_model_speeds(false));
            assert_eq!(speeds_http.calls().len(), 1);

            // Switching Wingsuit to local-only immediately hides/clears cloud speeds & skips HTTP.
            host.wingsuit.set_provider("fake:demo".into()).unwrap();
            assert!(host.wingsuit.is_local_only());
            assert!(host.snapshot().model_speeds.is_empty());
            assert!(host.poll_model_speeds(true));
            assert_eq!(speeds_http.calls().len(), 1);

            // Public news fallback ONLY when official && opted into Automater Fast.
            host.wingsuit.set_provider("automater:fast".into()).unwrap();
            let news_http = Arc::new(model_speeds::tests::FakeFeedHttp::ok(
                serde_json::json!({
                    "articles": [{
                        "slug": "automater-v13-launch",
                        "title": "Automater v13 launches live model speeds",
                        "publishedAt": "2026-11-24T22:50:00Z"
                    }]
                })
                .to_string()
                .into_bytes(),
            ));
            host.public_feed_http = news_http.clone();
            assert!(host.refresh_news());
            assert_eq!(news_http.calls().len(), 1);
            let news_snap = host.snapshot();
            assert_eq!(news_snap.news_headlines.len(), 1);
            assert_eq!(
                news_snap.news_headlines[0].url.as_deref(),
                Some("https://automater.ai/news/automater-v13-launch/")
            );
        }
    }

    #[test]
    fn community_voice_downloads_use_direct_upstream_without_automater_cdn() {
        let mut entries: Vec<_> = FIRST_RUN_MODELS
            .iter()
            .filter_map(|(id, _, _)| first_run_entry(id))
            .collect();
        entries.push(voice_entry().expect("kokoro entry"));
        assert_eq!(entries.len(), 4);

        for entry in entries {
            let community = apply_edition_voice_urls(entry.clone(), false);
            for file in &community.files {
                assert!(
                    file.url.starts_with("https://huggingface.co/")
                        || file.url.starts_with("https://github.com/"),
                    "community file URL must be direct upstream: {}",
                    file.url
                );
                assert!(!file.url.contains("media.automater.ai"));
                assert!(file.fallback_url.is_none());
            }
            if let Some(archive) = &community.archive {
                assert!(
                    archive.url.starts_with("https://huggingface.co/")
                        || archive.url.starts_with("https://github.com/"),
                    "community archive URL must be direct upstream: {}",
                    archive.url
                );
                assert!(!archive.url.contains("media.automater.ai"));
                assert!(archive.fallback_url.is_none());
            }

            let official = apply_edition_voice_urls(entry, true);
            for file in &official.files {
                assert!(file.url.starts_with("https://media.automater.ai/"));
                assert!(file.fallback_url.as_deref().is_some_and(|u| u.starts_with("https://huggingface.co/")));
            }
            if let Some(archive) = &official.archive {
                assert!(archive.url.starts_with("https://media.automater.ai/"));
                assert!(archive.fallback_url.as_deref().is_some_and(|u| u.starts_with("https://github.com/")));
            }
        }
    }
}
