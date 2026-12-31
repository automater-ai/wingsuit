// SPDX-License-Identifier: MPL-2.0
//! Mini's settings: one JSON file in the app data dir, written atomically
//! (temp file, then rename). A missing or unreadable file yields the defaults
//! and stays untouched until the next save.

use crate::usage::{self, UsageProviderId};
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SETTINGS_FILE: &str = "settings.json";
pub const MAX_NOTE_BYTES: usize = 64 * 1024;
pub const MAX_APP_VOICE_PROFILES: usize = 64;
pub const MAX_APP_PROFILE_KEY_LEN: usize = 64;
/// Default global dictation chord: `Ctrl+Win` on Windows (via low-level key
/// listener, masking Start menu), and `Ctrl+Alt+Shift+Space` on macOS/Linux
/// (where OS global shortcut registrars require a non-modifier key and
/// `Ctrl+Alt+Space` / `Ctrl+Option+Space` conflict with Claude / macOS input).
#[cfg(windows)]
pub const DEFAULT_HOTKEY: &str = "Ctrl+Win";
#[cfg(not(windows))]
pub const DEFAULT_HOTKEY: &str = "Ctrl+Alt+Shift+Space";
pub const DEFAULT_VOICE: &str = "af_heart";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HotkeyMode {
    Toggle,
    Hold,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineProvider {
    Auto,
    Cpu,
    Directml,
    Cuda,
}

impl EngineProvider {
    /// The worker's `provider` field; `auto` lets it benchmark and choose.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Directml => "directml",
            Self::Cuda => "cuda",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

/// The classic list, the overview, or the compact four-row settings menu.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingsVersion {
    V1,
    V2,
    #[default]
    V3,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NavigationStyle {
    #[default]
    Labels,
    Icons,
}

/// Mini's own accent colour. Mint is Mini's product colour; Blue is the
/// accent Mini shipped with before. Following the computer's look overrides it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    #[default]
    Mint,
    Blue,
    Purple,
    Orange,
    Pink,
    Steel,
}

/// Active local Voice Format Lens applied to spoken takes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceLens {
    #[default]
    Raw,
    Clean,
    Bullets,
    Email,
    Code,
}

/// Horizon Drift surface & accent palette preset (`satin-mist` | `matte-charcoal` | `lite-blue` | `deep-navy` default).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorStyle {
    SatinMist,
    MatteCharcoal,
    LiteBlue,
    #[default]
    DeepNavy,
}

/// Floating strip & card corner rounding intensity (`subtle` 15px vs `pronounced` 24px pill).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CornerStyle {
    #[default]
    Subtle,
    Pronounced,
}

/// Frameless top sub-navigation style inside the expanded drawer (`soft-wash` default | `underline` | `minimal-dot`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubnavStyle {
    #[default]
    SoftWash,
    Underline,
    MinimalDot,
}

/// Resting top-left pill style when no specific mode is active (`small-icons` default | `color-bars`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdlePillStyle {
    #[default]
    SmallIcons,
    ColorBars,
}

/// Overall vertical & typography spacing density (`compact` | `balanced` default | `airy`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DensityStyle {
    Compact,
    #[default]
    Balanced,
    Airy,
}

/// Secondary dropdown text size scale (`small` 1.0x | `medium` 1.1x default | `large` 1.2x).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontSizeStyle {
    Small,
    #[default]
    Medium,
    Large,
}

/// Floating bar navigation layout preset selectable in Settings -> General.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarLayout {
    #[default]
    AmbientDock,
    AccordionPill,
    TriIcon,
    DualCapsule,
    JevOmni,
    CommandPills,
    LogoBoss,
    Hybrid,
}

/// Which mode the master global hotkey launches when pressed.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultHotkeyAction {
    Search,
    Control,
    #[default]
    Dictate,
}

/// How dictation voice takes decide whether to paste text or invoke Wingsuit.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SmartVoiceRouting {
    Off,
    #[default]
    WakeWord,
    AutoJev,
}

/// User horizontal bar width clamp bounds (logical CSS px).
pub const MIN_USER_BAR_WIDTH: u32 = 260;
pub const MAX_USER_BAR_WIDTH: u32 = 760;

pub fn clamp_user_bar_width(width: u32) -> u32 {
    width.clamp(MIN_USER_BAR_WIDTH, MAX_USER_BAR_WIDTH)
}

/// Remembered outer desktop position (physical pixels) for Mini's floating bar,
/// persisted whenever the user drags Mini so restarts, tray wakes, and resizes
/// always return to the exact spot the user chose.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPosition {
    pub x: i32,
    pub y: i32,
    #[serde(default = "default_window_width")]
    pub width: u32,
    #[serde(default = "default_window_height")]
    pub height: u32,
}

fn default_window_width() -> u32 {
    444
}

fn default_window_height() -> u32 {
    52
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The layout the settings window shows. A file without the key, or with
    /// a key Mini does not know, reads as the default (`v3`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub settings_version: SettingsVersion,
    #[serde(default, deserialize_with = "stored_choice")]
    pub navigation_style: NavigationStyle,
    pub hotkey: String,
    pub hotkey_mode: HotkeyMode,
    /// When true, Mini always takes precedence for dictation & Wingsuit shortcuts
    /// over Automater Lite/Desktop across restarts and writes `shortcut-owner.json`
    /// (`preferred: "mini"`) so Lite leaves the shortcut alone. Default false.
    pub always_own_shortcut: bool,
    pub mic_device_id: Option<String>,
    pub models_dir: Option<String>,
    pub engine_provider: EngineProvider,
    pub hud_enabled: bool,
    pub autostart: bool,
    pub update_channel: UpdateChannel,
    pub correction_learning: bool,
    /// Follow the computer-owned Automater look. While on, the shared report
    /// Core saves beside the discovery files overrides what Mini DISPLAYS,
    /// never what it saved; a missing or unreadable report keeps Mini's own
    /// dark look. Saved here, so it survives a restart and a layout switch.
    pub follow_core_look: bool,
    /// An older file, or a colour Mini does not know, reads as Mint.
    #[serde(default, deserialize_with = "stored_choice")]
    pub accent: Accent,
    /// Horizon Drift surface palette (`matte-charcoal` | `lite-blue` | `deep-navy`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub color_style: ColorStyle,
    /// Strip & card corner roundness (`subtle` 15px vs `pronounced` 24px pill).
    #[serde(default, deserialize_with = "stored_choice")]
    pub corner_style: CornerStyle,
    /// Frameless top sub-navigation style inside the expanded drawer (`soft-wash` | `underline` | `minimal-dot`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub subnav_style: SubnavStyle,
    /// Resting top-left pill style when no specific mode is active (`small-icons` default | `color-bars`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub idle_pill_style: IdlePillStyle,
    /// Vertical & typography spacing density (`compact` | `balanced` | `airy` default).
    #[serde(default, deserialize_with = "stored_choice")]
    pub density: DensityStyle,
    /// Secondary dropdown text size scale (`small` | `medium` default | `large`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub font_size: FontSizeStyle,
    /// Floating bar navigation layout preset (`ambient-dock` | `tri-icon` | `dual-capsule` | `jev-omni` | `command-pills` | `logo-boss` | `hybrid`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub bar_layout: BarLayout,
    /// One-time V13 migration flag: older settings files lacking this flag (or false)
    /// migrate once to `BarLayout::AmbientDock` on load.
    #[serde(default)]
    pub bar_layout_v13_migrated: bool,
    /// Which mode the master global hotkey launches (`search` | `control` | `dictate`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub default_hotkey_action: DefaultHotkeyAction,
    /// How spoken dictation routes between pasting text and dispatching Wingsuit (`off` | `wake-word` | `auto-jev`).
    #[serde(default, deserialize_with = "stored_choice")]
    pub smart_voice_routing: SmartVoiceRouting,
    /// User-saved horizontal bar width in CSS px (`None` uses 408 standard / 352 minimal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_width: Option<u32>,
    /// Optional stealth look: removes the bar border and fades the idle pill
    /// into the background until hovered. Default off (normal crisp view).
    pub less_prominent: bool,
    /// Compact single-line 32px Windows 11 titlebar bar with scrolling alerts/readouts. Default off.
    pub minimal_mode: bool,
    /// Hide the standalone Automater Lite showcase portal chip on the bar. Default off.
    pub hide_lite_preview: bool,
    /// Active local Voice Format Lens applied to spoken takes. Default 'raw'.
    #[serde(default, deserialize_with = "stored_choice")]
    pub voice_lens: VoiceLens,
    /// Passively adapt the pill chip & suggested lens from the foreground app process name. Default on.
    pub app_context_enabled: bool,
    /// Explicitly saved per-application Voice Format Lens overrides (lowercase process stem -> lens).
    #[serde(default, deserialize_with = "app_voice_profiles_de")]
    pub app_voice_profiles: BTreeMap<String, VoiceLens>,
    /// Opt-in BYOK TypeSafe Jev (jev-1.16.0) decision router, Control veto gate, and Watchtower filter. Default off; auto-activates when a TypeSafe key is added.
    pub jev_enabled: bool,
    /// Set when the user explicitly toggles Jev off while a key is present, so restart auto-activation respects their override.
    #[serde(default, skip_serializing_if = "is_false")]
    pub jev_manually_disabled: bool,
    /// Agents talk back: the local speak endpoint runs while this is on.
    pub talk_back_enabled: bool,
    /// One of the Kokoro voice ids (`state::KOKORO_VOICE_IDS`).
    pub talk_back_voice: String,
    /// Project folders whose Claude Code hooks Mini wrote, in the order added.
    pub talk_back_projects: Vec<String>,
    /// Shared summary receiver preference (`auto` | `mini` | `lite` | `desktop`),
    /// synced with `~/.automater/voice/receiver.json`.
    pub summary_receiver: String,
    /// Subtle synthesized audio earcons for dictation, Watchtower, Wingsuit, and summaries. Default on.
    pub audio_alerts: bool,
    /// Automatically expand the floating Working sheet when agents need attention or run. Default on.
    pub auto_expand_working: bool,
    pub note: String,
    /// Up to six providers whose plan usage Mini shows. Empty until the user picks.
    #[serde(default, deserialize_with = "usage_providers")]
    pub usage_providers: Vec<UsageProviderId>,
    /// Last user-dragged desktop position for Mini's floating bar (physical px).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_position: Option<WindowPosition>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            settings_version: SettingsVersion::default(),
            navigation_style: NavigationStyle::Labels,
            hotkey: DEFAULT_HOTKEY.to_string(),
            hotkey_mode: HotkeyMode::Hold,
            always_own_shortcut: false,
            mic_device_id: None,
            models_dir: None,
            engine_provider: EngineProvider::Auto,
            // The bar shows hotkey takes; the pill is the choice in Settings.
            hud_enabled: false,
            autostart: true,
            update_channel: UpdateChannel::Stable,
            correction_learning: true,
            follow_core_look: false,
            accent: Accent::Mint,
            color_style: ColorStyle::DeepNavy,
            corner_style: CornerStyle::Subtle,
            subnav_style: SubnavStyle::SoftWash,
            idle_pill_style: IdlePillStyle::SmallIcons,
            density: DensityStyle::Balanced,
            font_size: FontSizeStyle::Medium,
            bar_layout: BarLayout::AmbientDock,
            bar_layout_v13_migrated: true,
            default_hotkey_action: DefaultHotkeyAction::Dictate,
            smart_voice_routing: SmartVoiceRouting::WakeWord,
            bar_width: None,
            less_prominent: false,
            minimal_mode: false,
            hide_lite_preview: false,
            voice_lens: VoiceLens::Raw,
            app_context_enabled: true,
            app_voice_profiles: BTreeMap::new(),
            jev_enabled: false,
            jev_manually_disabled: false,
            talk_back_enabled: false,
            talk_back_voice: DEFAULT_VOICE.to_string(),
            talk_back_projects: Vec::new(),
            summary_receiver: crate::speak::ReceiverPreference::Auto.as_str().to_string(),
            audio_alerts: true,
            auto_expand_working: true,
            note: String::new(),
            usage_providers: Vec::new(),
            window_position: None,
        }
    }
}

/// `Partial<Settings>` from the webview: an absent key keeps the value; `null`
/// clears the two nullable ones. Unknown keys are refused, and so are the
/// talk-back keys: their own commands change them.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsPatch {
    /// Which layout the window shows. Absent means "keep the stored one".
    pub settings_version: Option<SettingsVersion>,
    pub navigation_style: Option<NavigationStyle>,
    pub hotkey: Option<String>,
    pub hotkey_mode: Option<HotkeyMode>,
    pub always_own_shortcut: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub mic_device_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub models_dir: Option<Option<String>>,
    pub engine_provider: Option<EngineProvider>,
    pub hud_enabled: Option<bool>,
    pub autostart: Option<bool>,
    pub update_channel: Option<UpdateChannel>,
    pub note: Option<String>,
    pub correction_learning: Option<bool>,
    pub follow_core_look: Option<bool>,
    pub accent: Option<Accent>,
    pub color_style: Option<ColorStyle>,
    pub corner_style: Option<CornerStyle>,
    pub subnav_style: Option<SubnavStyle>,
    pub idle_pill_style: Option<IdlePillStyle>,
    pub density: Option<DensityStyle>,
    pub font_size: Option<FontSizeStyle>,
    pub bar_layout: Option<BarLayout>,
    pub default_hotkey_action: Option<DefaultHotkeyAction>,
    pub smart_voice_routing: Option<SmartVoiceRouting>,
    #[serde(default, deserialize_with = "present")]
    pub bar_width: Option<Option<u32>>,
    pub less_prominent: Option<bool>,
    pub minimal_mode: Option<bool>,
    pub hide_lite_preview: Option<bool>,
    pub voice_lens: Option<VoiceLens>,
    pub app_context_enabled: Option<bool>,
    pub app_voice_profiles: Option<BTreeMap<String, VoiceLens>>,
    pub jev_enabled: Option<bool>,
    pub summary_receiver: Option<String>,
    pub audio_alerts: Option<bool>,
    pub auto_expand_working: Option<bool>,
    pub usage_providers: Option<Vec<UsageProviderId>>,
}

/// Helper for `skip_serializing_if` on internal boolean flags.
fn is_false(value: &bool) -> bool {
    !*value
}

/// A present key, `null` included, becomes `Some(..)`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// An unknown stored choice falls back independently of the other settings.
fn stored_choice<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

pub fn settings_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(SETTINGS_FILE)
}

pub fn load(path: &Path) -> Settings {
    let mut settings: Settings = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if !settings.bar_layout_v13_migrated {
        settings.bar_layout = BarLayout::AmbientDock;
        if settings.bar_width.is_some_and(|w| w < default_window_width()) {
            settings.bar_width = None;
        }
        settings.bar_layout_v13_migrated = true;
    }
    if !voice_is_valid(&settings.talk_back_voice) {
        settings.talk_back_voice = DEFAULT_VOICE.to_string();
    }
    settings.summary_receiver = crate::speak::ReceiverPreference::parse(&settings.summary_receiver)
        .unwrap_or_default()
        .as_str()
        .to_string();
    settings.usage_providers = usage::sanitize_usage_providers(settings.usage_providers);
    settings.bar_width = settings.bar_width.map(clamp_user_bar_width);
    settings
}

/// Normalizes a foreground process name to a bounded lowercase app-profile key
/// (`<= 64` chars, non-empty, `.exe` suffix stripped, no control characters).
pub fn normalize_app_profile_key(process: &str) -> Option<String> {
    let trimmed = process.trim().to_ascii_lowercase();
    let key = trimmed.strip_suffix(".exe").unwrap_or(&trimmed).trim();
    if key.is_empty()
        || key.len() > MAX_APP_PROFILE_KEY_LEN
        || key.chars().any(char::is_control)
    {
        return None;
    }
    Some(key.to_string())
}

fn app_voice_profiles_de<'de, D>(deserializer: D) -> Result<BTreeMap<String, VoiceLens>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer).unwrap_or_default();
    let mut sanitized = BTreeMap::new();
    for (k, v) in raw {
        if sanitized.len() >= MAX_APP_VOICE_PROFILES {
            break;
        }
        let Some(key) = normalize_app_profile_key(&k) else {
            continue;
        };
        let Ok(lens) = serde_json::from_value::<VoiceLens>(v) else {
            continue;
        };
        sanitized.insert(key, lens);
    }
    Ok(sanitized)
}

fn usage_providers<'de, D>(deserializer: D) -> Result<Vec<UsageProviderId>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Vec::<String>::deserialize(deserializer).unwrap_or_default();
    Ok(usage::sanitize_usage_providers(
        raw.into_iter().filter_map(|id| UsageProviderId::parse(&id)),
    ))
}

/// One of the 28 Kokoro voices the speech worker knows.
pub fn voice_is_valid(voice: &str) -> bool {
    crate::state::KOKORO_VOICE_IDS.contains(&voice)
}

pub fn save(path: &Path, settings: &Settings) -> io::Result<()> {
    write_json(path, settings)
}

/// Pretty JSON, written atomically: a temp file beside `path`, then a rename.
pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let temp = path.with_extension("json.tmp");
    {
        let mut options = fs::OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// The settings after `patch`, or the code of the first invalid value.
pub fn apply(current: &Settings, patch: SettingsPatch) -> Result<Settings, String> {
    let mut next = current.clone();
    if let Some(version) = patch.settings_version {
        next.settings_version = version;
    }
    if let Some(style) = patch.navigation_style {
        next.navigation_style = style;
    }
    if let Some(hotkey) = patch.hotkey {
        let hotkey = hotkey.trim();
        if !hotkey_is_valid(hotkey) {
            return Err("invalid_hotkey".to_string());
        }
        if is_reserved_summon_hotkey(hotkey) {
            return Err("hotkey_reserved".to_string());
        }
        next.hotkey = hotkey.to_string();
    }
    if let Some(mode) = patch.hotkey_mode {
        next.hotkey_mode = mode;
    }
    if let Some(always) = patch.always_own_shortcut {
        next.always_own_shortcut = always;
    }
    if let Some(mic) = patch.mic_device_id {
        if mic.as_deref().is_some_and(|id| id.is_empty() || id.len() > 512) {
            return Err("invalid_mic_device_id".to_string());
        }
        next.mic_device_id = mic;
    }
    if let Some(dir) = patch.models_dir {
        if dir.as_deref().is_some_and(|dir| dir.trim().is_empty() || !Path::new(dir).is_absolute()) {
            return Err("invalid_models_dir".to_string());
        }
        next.models_dir = dir;
    }
    if let Some(provider) = patch.engine_provider {
        next.engine_provider = provider;
    }
    if let Some(enabled) = patch.hud_enabled {
        next.hud_enabled = enabled;
    }
    if let Some(enabled) = patch.autostart {
        next.autostart = enabled;
    }
    if let Some(channel) = patch.update_channel {
        next.update_channel = channel;
    }
    if let Some(enabled) = patch.correction_learning {
        next.correction_learning = enabled;
    }
    if let Some(enabled) = patch.follow_core_look {
        next.follow_core_look = enabled;
    }
    if let Some(accent) = patch.accent {
        next.accent = accent;
    }
    if let Some(color_style) = patch.color_style {
        next.color_style = color_style;
    }
    if let Some(corner_style) = patch.corner_style {
        next.corner_style = corner_style;
    }
    if let Some(subnav_style) = patch.subnav_style {
        next.subnav_style = subnav_style;
    }
    if let Some(idle_pill_style) = patch.idle_pill_style {
        next.idle_pill_style = idle_pill_style;
    }
    if let Some(density) = patch.density {
        next.density = density;
    }
    if let Some(font_size) = patch.font_size {
        next.font_size = font_size;
    }
    if let Some(bar_layout) = patch.bar_layout {
        next.bar_layout = bar_layout;
    }
    if let Some(action) = patch.default_hotkey_action {
        next.default_hotkey_action = action;
    }
    if let Some(smart_voice_routing) = patch.smart_voice_routing {
        next.smart_voice_routing = smart_voice_routing;
    }
    if let Some(bar_width) = patch.bar_width {
        next.bar_width = bar_width.map(clamp_user_bar_width);
    }
    if let Some(enabled) = patch.less_prominent {
        next.less_prominent = enabled;
    }
    if let Some(enabled) = patch.minimal_mode {
        next.minimal_mode = enabled;
    }
    if let Some(hide) = patch.hide_lite_preview {
        next.hide_lite_preview = hide;
    }
    if let Some(lens) = patch.voice_lens {
        next.voice_lens = lens;
    }
    if let Some(enabled) = patch.app_context_enabled {
        next.app_context_enabled = enabled;
    }
    if let Some(profiles) = patch.app_voice_profiles {
        let mut sanitized = BTreeMap::new();
        for (raw_key, lens) in profiles {
            let key = normalize_app_profile_key(&raw_key)
                .ok_or_else(|| "invalid_app_voice_profile".to_string())?;
            if !sanitized.contains_key(&key) && sanitized.len() >= MAX_APP_VOICE_PROFILES {
                return Err("too_many_app_voice_profiles".into());
            }
            sanitized.insert(key, lens);
        }
        next.app_voice_profiles = sanitized;
    }
    if let Some(enabled) = patch.jev_enabled {
        next.jev_enabled = enabled;
        next.jev_manually_disabled = !enabled;
    }
    if let Some(receiver) = patch.summary_receiver {
        let parsed = crate::speak::ReceiverPreference::parse(&receiver)
            .ok_or_else(|| "invalid_summary_receiver".to_string())?;
        next.summary_receiver = parsed.as_str().to_string();
    }
    if let Some(enabled) = patch.audio_alerts {
        next.audio_alerts = enabled;
    }
    if let Some(enabled) = patch.auto_expand_working {
        next.auto_expand_working = enabled;
    }
    if let Some(note) = patch.note {
        if note.len() > MAX_NOTE_BYTES {
            return Err("note_too_large".into());
        }
        next.note = note;
    }
    if let Some(providers) = patch.usage_providers {
        next.usage_providers = usage::sanitize_usage_providers(providers);
    }
    Ok(next)
}

/// The accelerator shapes the webview's recorder produces: modifiers first,
/// then at most one key, with Ctrl, Alt or Super among the modifiers; a
/// modifier-only chord needs two modifiers.
fn hotkey_is_valid(hotkey: &str) -> bool {
    let parts: Vec<&str> = hotkey.split('+').map(str::trim).collect();
    if parts.is_empty() || parts.len() > 5 || parts.iter().any(|part| part.is_empty()) {
        return false;
    }
    let modifier = |part: &str| {
        matches!(
            part.to_ascii_lowercase().as_str(),
            "ctrl" | "control" | "alt" | "option" | "shift" | "super" | "win" | "meta" | "cmd" | "command"
        )
    };
    let (key, modifiers) = match parts.split_last() {
        Some((last, rest)) if !modifier(last) => (Some(*last), rest),
        _ => (None, parts.as_slice()),
    };
    if !modifiers.iter().all(|part| modifier(part)) {
        return false;
    }
    let real_modifier = modifiers
        .iter()
        .any(|part| !part.eq_ignore_ascii_case("shift"));
    match key {
        Some(key) => {
            real_modifier
                && key.len() <= 12
                && key.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => real_modifier && modifiers.len() >= 2,
    }
}

/// Rejects binding the dictation hotkey to Mini's four reserved global summon
/// chords (`Ctrl+Alt+W`, `Ctrl+Alt+K`, `Ctrl+Alt+N`, `Ctrl+Alt+V`).
pub fn is_reserved_summon_hotkey(hotkey: &str) -> bool {
    let parts: Vec<String> = hotkey
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() != 3 {
        return false;
    }
    let (mut ctrl, mut alt, mut other_mod) = (false, false, false);
    let mut key: Option<&str> = None;
    for part in &parts {
        match part.as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" | "super" | "win" | "meta" | "cmd" | "command" => other_mod = true,
            other => {
                if key.is_some() {
                    return false;
                }
                key = Some(other);
            }
        }
    }
    if !ctrl || !alt || other_mod {
        return false;
    }
    matches!(
        key,
        Some("w" | "keyw" | "k" | "keyk" | "n" | "keyn" | "v" | "keyv")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;

    fn patch(json: serde_json::Value) -> SettingsPatch {
        serde_json::from_value(json).expect("patch")
    }

    #[test]
    fn notepad_preserves_whitespace_and_bounds_utf8_bytes() {
        let current = Settings::default();
        let note = " First line\n第二行\n ";
        let next = apply(&current, patch(serde_json::json!({"note": note}))).unwrap();
        assert_eq!(next.note, note);
        assert_eq!(apply(&next, SettingsPatch::default()).unwrap().note, note);
        assert_eq!(apply(&next, patch(serde_json::json!({"note": ""}))).unwrap().note, "");
        assert_eq!(
            apply(&current, patch(serde_json::json!({"note": "界".repeat(MAX_NOTE_BYTES / 3 + 1)}))),
            Err("note_too_large".to_owned()),
        );
    }

    #[test]
    fn defaults_match_the_product_defaults() {
        let settings = Settings::default();
        assert_eq!(settings.settings_version, SettingsVersion::V3);
        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
        assert_eq!(settings.hotkey_mode, HotkeyMode::Hold);
        assert_eq!(settings.engine_provider, EngineProvider::Auto);
        assert!(!settings.hud_enabled);
        assert!(settings.autostart);
        assert_eq!(settings.update_channel, UpdateChannel::Stable);
        assert_eq!(settings.mic_device_id, None);
        assert_eq!(settings.models_dir, None);
        let json = serde_json::to_value(&settings).expect("json");
        assert_eq!(json["settingsVersion"], "v3");
        assert_eq!(json["navigationStyle"], "labels");
        assert_eq!(json["hotkeyMode"], "hold");
        assert_eq!(json["correctionLearning"], true);
        assert_eq!(json["engineProvider"], "auto");
        for provider in [EngineProvider::Auto, EngineProvider::Cpu, EngineProvider::Directml, EngineProvider::Cuda] {
            assert_eq!(serde_json::to_value(provider).expect("json"), provider.as_str());
        }
        assert_eq!(json["micDeviceId"], serde_json::Value::Null);
        assert!(!settings.follow_core_look);
        assert_eq!(json["followCoreLook"], false);
        assert_eq!(json["talkBackEnabled"], false);
        assert_eq!(json["talkBackVoice"], "af_heart");
        assert_eq!(json["talkBackProjects"], serde_json::json!([]));
        assert_eq!(json["usageProviders"], serde_json::json!([]));
        assert!(settings.usage_providers.is_empty());
        assert!(!settings.minimal_mode);
        assert_eq!(json["minimalMode"], false);
        assert!(!settings.hide_lite_preview);
        assert_eq!(settings.voice_lens, VoiceLens::Raw);
        assert!(settings.app_context_enabled);
        assert_eq!(json["hideLitePreview"], false);
        assert_eq!(json["voiceLens"], "raw");
        assert_eq!(json["appContextEnabled"], true);
        assert_eq!(settings.summary_receiver, "auto");
        assert!(settings.audio_alerts);
        assert!(settings.auto_expand_working);
        assert_eq!(json["summaryReceiver"], "auto");
        assert_eq!(json["audioAlerts"], true);
        assert_eq!(json["autoExpandWorking"], true);
        assert_eq!(settings.bar_layout, BarLayout::AmbientDock);
        assert!(settings.bar_layout_v13_migrated);
        assert_eq!(settings.default_hotkey_action, DefaultHotkeyAction::Dictate);
        assert_eq!(json["barLayout"], "ambient-dock");
        assert_eq!(json["barLayoutV13Migrated"], true);
        assert_eq!(json["defaultHotkeyAction"], "dictate");
        assert_eq!(settings.color_style, ColorStyle::DeepNavy);
        assert_eq!(json["colorStyle"], "deep-navy");
        assert_eq!(settings.density, DensityStyle::Balanced);
        assert_eq!(json["density"], "balanced");
        assert_eq!(settings.font_size, FontSizeStyle::Medium);
        assert_eq!(json["fontSize"], "medium");
        assert_eq!(settings.corner_style, CornerStyle::Subtle);
        assert_eq!(json["cornerStyle"], "subtle");
        assert_eq!(settings.subnav_style, SubnavStyle::SoftWash);
        assert_eq!(json["subnavStyle"], "soft-wash");
        assert_eq!(settings.idle_pill_style, IdlePillStyle::SmallIcons);
        assert_eq!(json["idlePillStyle"], "small-icons");
        assert_eq!(default_window_width(), 444);
        assert_eq!(default_window_height(), 52);
    }

    #[test]
    fn usage_providers_over_six_are_cut_to_six_on_load() {
        let scratch = Scratch::new("settings-usage");
        let path = settings_path(&scratch.0);
        fs::write(
            &path,
            serde_json::json!({
                "hotkey": "Ctrl+Alt+Shift+Space",
                "hotkeyMode": "hold",
                "micDeviceId": null,
                "modelsDir": null,
                "engineProvider": "auto",
                "hudEnabled": false,
                "autostart": false,
                "updateChannel": "stable",
                "usageProviders": ["claude", "codex", "kimi", "claude", "grok", "grok-bot", "antigravity", "zai"]
            })
            .to_string(),
        )
        .expect("write");
        let settings = load(&path);
        assert_eq!(
            settings.usage_providers,
            vec![
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Kimi,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
                UsageProviderId::Antigravity,
            ]
        );
        let next = apply(
            &settings,
            patch(serde_json::json!({
                "usageProviders": ["kimi", "zai", "claude", "codex", "grok", "grok-bot", "antigravity"]
            })),
        )
        .unwrap();
        assert_eq!(
            next.usage_providers,
            vec![
                UsageProviderId::Kimi,
                UsageProviderId::Zai,
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
            ]
        );
    }

    #[test]
    fn an_older_file_without_talk_back_loads_with_the_defaults() {
        let scratch = Scratch::new("settings-older");
        let path = settings_path(&scratch.0);
        let older = serde_json::json!({
            "hotkey": "Ctrl+Shift+D", "hotkeyMode": "hold", "micDeviceId": null, "modelsDir": null,
            "engineProvider": "cpu", "hudEnabled": false, "autostart": true, "updateChannel": "beta"
        });
        fs::write(&path, older.to_string()).expect("write");
        let settings = load(&path);
        assert_eq!((settings.hotkey.as_str(), settings.engine_provider), ("Ctrl+Shift+D", EngineProvider::Cpu));
        assert!(!settings.talk_back_enabled);
        assert_eq!(settings.talk_back_voice, DEFAULT_VOICE);
        assert!(settings.talk_back_projects.is_empty());

        // A voice the worker does not know reads as the default; the rest stays.
        let mut saved = serde_json::to_value(&settings).expect("json");
        saved["talkBackEnabled"] = true.into();
        saved["talkBackVoice"] = "robot".into();
        saved["talkBackProjects"] = serde_json::json!(["/work/shop"]);
        fs::write(&path, saved.to_string()).expect("write");
        let settings = load(&path);
        assert!(settings.talk_back_enabled);
        assert_eq!(settings.talk_back_voice, DEFAULT_VOICE);
        assert_eq!(settings.talk_back_projects, ["/work/shop"]);
        assert!(voice_is_valid("bm_lewis") && !voice_is_valid("AF_HEART") && !voice_is_valid(""));
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let scratch = Scratch::new("settings-round-trip");
        let path = settings_path(&scratch.0.join("app-data"));
        assert_eq!(load(&path), Settings::default());

        let changed = apply(
            &Settings::default(),
            patch(serde_json::json!({
                "hotkey": "Ctrl+Shift+D",
                "hotkeyMode": "toggle",
                "micDeviceId": "usb-headset",
                "engineProvider": "directml",
                "hudEnabled": true,
                "autostart": true,
                "updateChannel": "beta"
            })),
        )
        .expect("apply");
        save(&path, &changed).expect("save");
        assert_eq!(load(&path), changed);
        assert!(!path.with_extension("json.tmp").exists());

        let cleared = apply(&changed, patch(serde_json::json!({ "micDeviceId": null }))).expect("clear");
        assert_eq!(cleared.mic_device_id, None);
        assert_eq!(cleared.hotkey, "Ctrl+Shift+D");
    }

    #[test]
    fn a_saved_toggle_and_pill_stay_as_saved() {
        let scratch = Scratch::new("settings-saved-mode");
        let path = settings_path(&scratch.0);
        let saved = Settings { hotkey_mode: HotkeyMode::Toggle, hud_enabled: true, ..Settings::default() };
        save(&path, &saved).expect("save");
        let settings = load(&path);
        assert_eq!((settings.hotkey_mode, settings.hud_enabled), (HotkeyMode::Toggle, true));
    }

    #[test]
    fn a_corrupt_file_yields_defaults_and_is_left_alone_until_the_next_save() {
        let scratch = Scratch::new("settings-corrupt");
        let path = settings_path(&scratch.0);
        fs::write(&path, b"{\"hotkey\": ").expect("write corrupt");
        assert_eq!(load(&path), Settings::default());
        assert_eq!(fs::read(&path).expect("read"), b"{\"hotkey\": ");

        save(&path, &Settings::default()).expect("save");
        assert_eq!(load(&path), Settings::default());
        assert_ne!(fs::read(&path).expect("read"), b"{\"hotkey\": ");
    }

    #[test]
    fn a_partial_file_keeps_its_values_and_fills_the_rest() {
        let scratch = Scratch::new("settings-partial");
        let path = settings_path(&scratch.0);
        fs::write(&path, br#"{"hotkeyMode":"hold","futureKey":1}"#).expect("write");
        let settings = load(&path);
        assert_eq!(settings.hotkey_mode, HotkeyMode::Hold);
        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
    }

    #[test]
    fn navigation_style_survives_a_reload_and_defaults_without_resetting_other_settings() {
        let scratch = Scratch::new("settings-navigation");
        let path = settings_path(&scratch.0);
        let mut saved = serde_json::json!({ "autostart": true });
        for value in [None, Some(serde_json::json!("future"))] {
            if let Some(value) = value {
                saved["navigationStyle"] = value;
            }
            fs::write(&path, saved.to_string()).expect("write old settings");
            let settings = load(&path);
            assert_eq!(settings.navigation_style, NavigationStyle::Labels);
            assert!(settings.autostart);
        }

        let icons = apply(&load(&path), patch(serde_json::json!({ "navigationStyle": "icons" }))).expect("apply");
        save(&path, &icons).expect("save");
        assert_eq!(load(&path), icons);
        assert_eq!(load(&path).navigation_style, NavigationStyle::Icons);
        assert_eq!(
            apply(&icons, patch(serde_json::json!({ "settingsVersion": "v1" }))).expect("apply").navigation_style,
            NavigationStyle::Icons,
        );
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "navigationStyle": "future" })).is_err());
    }

    #[test]
    fn the_settings_version_falls_back_on_its_own_and_is_remembered() {
        let scratch = Scratch::new("settings-version");
        let path = settings_path(&scratch.0);

        // A file from before the switch has no version key: it reads as v3
        // and every other value in the file stays as written.
        fs::write(
            &path,
            serde_json::json!({ "hotkey": "Ctrl+Shift+D", "autostart": true }).to_string(),
        )
        .expect("write");
        let settings = load(&path);
        assert_eq!(settings.settings_version, SettingsVersion::V3);
        assert_eq!(settings.hotkey, "Ctrl+Shift+D");
        assert!(settings.autostart);

        // An unknown version falls back on its own; the rest of the file is
        // not rewritten by the fallback.
        let mut saved = serde_json::to_value(&settings).expect("json");
        saved["settingsVersion"] = serde_json::json!("future");
        fs::write(&path, saved.to_string()).expect("write");
        let settings = load(&path);
        assert_eq!(settings.settings_version, SettingsVersion::V3);
        assert_eq!(settings.hotkey, "Ctrl+Shift+D");
        assert!(settings.autostart);

        // An explicit choice survives a save and a reload.
        let v1 = apply(&settings, patch(serde_json::json!({ "settingsVersion": "v1" }))).expect("apply");
        assert_eq!(v1.settings_version, SettingsVersion::V1);
        save(&path, &v1).expect("save");
        assert_eq!(load(&path).settings_version, SettingsVersion::V1);
        assert_eq!(load(&path).hotkey, "Ctrl+Shift+D");

        // A patch that says nothing about the version keeps the stored one.
        let kept = apply(&v1, patch(serde_json::json!({ "autostart": false }))).expect("apply");
        assert_eq!(kept.settings_version, SettingsVersion::V1);
        assert!(!kept.autostart);

        for (value, version) in [("v2", SettingsVersion::V2), ("v3", SettingsVersion::V3)] {
            let next = apply(&kept, patch(serde_json::json!({ "settingsVersion": value }))).expect("apply");
            save(&path, &next).expect("save");
            let loaded = load(&path);
            assert_eq!(loaded.settings_version, version);
            assert_eq!(loaded.hotkey, "Ctrl+Shift+D");
        }
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "settingsVersion": "future" })).is_err());
    }

    #[test]
    fn invalid_values_are_refused() {
        let current = Settings::default();
        for (json, code) in [
            (serde_json::json!({ "hotkey": "Space" }), "invalid_hotkey"),
            (serde_json::json!({ "hotkey": "Shift+A" }), "invalid_hotkey"),
            (serde_json::json!({ "hotkey": "Ctrl+" }), "invalid_hotkey"),
            (serde_json::json!({ "hotkey": "Ctrl" }), "invalid_hotkey"),
            (serde_json::json!({ "micDeviceId": "" }), "invalid_mic_device_id"),
            (serde_json::json!({ "modelsDir": "relative/models" }), "invalid_models_dir"),
        ] {
            assert_eq!(apply(&current, patch(json.clone())), Err(code.to_string()), "{json}");
        }
        for hotkey in ["Ctrl+Alt+Space", "Ctrl+Super", "Alt+F9", "Ctrl+Shift+D"] {
            assert!(
                apply(&current, patch(serde_json::json!({ "hotkey": hotkey }))).is_ok(),
                "{hotkey}"
            );
        }
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "hotkeyMode": "push" })).is_err());
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "telemetry": true })).is_err());
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "talkBackEnabled": true })).is_err());
    }

    #[test]
    fn the_core_look_follow_loads_off_from_an_older_file_and_survives_layout_switches() {
        let scratch = Scratch::new("settings-core-look");
        let path = settings_path(&scratch.0);
        // A file from before the shared look: every older value stays as
        // written, the missing choice reads as off, and loading writes
        // nothing back.
        fs::write(
            &path,
            serde_json::json!({
                "settingsVersion": "v1", "hotkey": "Ctrl+Shift+D", "hotkeyMode": "toggle",
                "micDeviceId": null, "modelsDir": null, "engineProvider": "cpu",
                "hudEnabled": true, "autostart": false, "updateChannel": "stable",
                "correctionLearning": false, "note": "kept"
            })
            .to_string(),
        )
        .expect("write");
        let settings = load(&path);
        assert!(!settings.follow_core_look);
        assert_eq!(settings.settings_version, SettingsVersion::V1);
        assert_eq!(settings.note, "kept");

        // Opting in is an ordinary settings write, and the choice is
        // independent of the layout: a version switch keeps it.
        let on = apply(&settings, patch(serde_json::json!({ "followCoreLook": true }))).expect("apply");
        assert!(on.follow_core_look);
        let v2 = apply(&on, patch(serde_json::json!({ "settingsVersion": "v2" }))).expect("apply");
        assert!(v2.follow_core_look);
        save(&path, &v2).expect("save");
        let back = load(&path);
        assert!(back.follow_core_look);
        assert_eq!(back.settings_version, SettingsVersion::V2);
        assert_eq!(back.note, "kept");
        assert_eq!(serde_json::to_value(&back).expect("json")["followCoreLook"], true);
    }

    #[test]
    fn the_accent_defaults_to_mint_falls_back_on_unknown_and_saves_a_choice() {
        assert_eq!(Settings::default().accent, Accent::Mint);
        assert_eq!(serde_json::to_value(Settings::default()).expect("json")["accent"], "mint");
        let scratch = Scratch::new("settings-accent");
        let path = settings_path(&scratch.0);
        // An older file without the key, and a colour this build does not know,
        // both read as Mint without touching the other values.
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        assert_eq!(load(&path).accent, Accent::Mint);
        fs::write(&path, serde_json::json!({ "accent": "chartreuse", "note": "kept" }).to_string()).expect("write");
        let settings = load(&path);
        assert_eq!(settings.accent, Accent::Mint);
        assert_eq!(settings.note, "kept");

        let blue = apply(&settings, patch(serde_json::json!({ "accent": "blue" }))).expect("apply");
        save(&path, &blue).expect("save");
        assert_eq!(load(&path).accent, Accent::Blue);
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "accent": "chartreuse" })).is_err());
    }

    #[test]
    fn less_prominent_defaults_off_and_persists_when_toggled() {
        assert!(!Settings::default().less_prominent);
        assert_eq!(serde_json::to_value(Settings::default()).expect("json")["lessProminent"], false);
        let scratch = Scratch::new("settings-less-prominent");
        let path = settings_path(&scratch.0);
        // Existing files without the key default to false (normal crisp view).
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert!(!loaded.less_prominent);
        let enabled = apply(&loaded, patch(serde_json::json!({ "lessProminent": true }))).expect("apply");
        assert!(enabled.less_prominent);
        save(&path, &enabled).expect("save");
        assert!(load(&path).less_prominent);
    }

    #[test]
    fn voice_lens_lite_preview_and_app_context_default_fallback_and_persist() {
        let scratch = Scratch::new("settings-cohesive-additions");
        let path = settings_path(&scratch.0);
        // Older file missing the new keys loads defaults (appContextEnabled: true, voiceLens: raw).
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert!(!loaded.hide_lite_preview);
        assert_eq!(loaded.voice_lens, VoiceLens::Raw);
        assert!(loaded.app_context_enabled);

        // Unknown stored voiceLens falls back cleanly without disturbing other keys.
        fs::write(&path, serde_json::json!({ "voiceLens": "future", "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.voice_lens, VoiceLens::Raw);
        assert_eq!(loaded.note, "kept");

        let updated = apply(
            &loaded,
            patch(serde_json::json!({
                "hideLitePreview": true,
                "voiceLens": "bullets",
                "appContextEnabled": false
            })),
        )
        .expect("apply");
        assert!(updated.hide_lite_preview);
        assert_eq!(updated.voice_lens, VoiceLens::Bullets);
        assert!(!updated.app_context_enabled);
        save(&path, &updated).expect("save");
        let back = load(&path);
        assert_eq!(back, updated);
        assert!(serde_json::from_value::<SettingsPatch>(serde_json::json!({ "voiceLens": "unknown" })).is_err());
    }

    #[test]
    fn reserved_summon_chords_are_rejected_as_dictation_hotkeys() {
        let current = Settings::default();
        for reserved in [
            "Ctrl+Alt+W",
            "Ctrl+Alt+K",
            "Ctrl+Alt+N",
            "Ctrl+Alt+V",
            "alt+control+v",
            "Control+Option+W",
            "ctrl+alt+KeyK",
        ] {
            assert_eq!(
                apply(&current, patch(serde_json::json!({ "hotkey": reserved }))),
                Err("hotkey_reserved".to_string()),
                "{reserved}"
            );
        }
        for allowed in ["Ctrl+Alt+Shift+W", "Ctrl+Shift+K", "Alt+F9", "Ctrl+Alt+Space"] {
            assert!(
                apply(&current, patch(serde_json::json!({ "hotkey": allowed }))).is_ok(),
                "{allowed}"
            );
        }
    }

    #[test]
    fn app_voice_profiles_and_jev_enabled_default_validate_and_persist() {
        let defaults = Settings::default();
        assert!(defaults.app_voice_profiles.is_empty());
        assert!(!defaults.jev_enabled);
        let json = serde_json::to_value(&defaults).expect("json");
        assert_eq!(json["appVoiceProfiles"], serde_json::json!({}));
        assert_eq!(json["jevEnabled"], false);

        let scratch = Scratch::new("settings-profiles-jev");
        let path = settings_path(&scratch.0);
        // Older file missing keys loads defaults cleanly.
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert!(loaded.app_voice_profiles.is_empty());
        assert!(!loaded.jev_enabled);

        // Corrupt/unknown entries on disk are skipped leniently without breaking load.
        fs::write(
            &path,
            serde_json::json!({
                "appVoiceProfiles": {
                    "  Code.EXE ": "code",
                    "": "clean",
                    "slack": "unknown_future_lens"
                },
                "jevEnabled": true
            })
            .to_string(),
        )
        .expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.app_voice_profiles.get("code"), Some(&VoiceLens::Code));
        assert_eq!(loaded.app_voice_profiles.len(), 1);
        assert!(loaded.jev_enabled);

        // Patch normalizes keys, persists, and enforces 64-profile & key length limits.
        let updated = apply(
            &Settings::default(),
            patch(serde_json::json!({
                "appVoiceProfiles": { " Slack.exe ": "clean", "OUTLOOK": "email" },
                "jevEnabled": true
            })),
        )
        .expect("apply");
        assert_eq!(updated.app_voice_profiles.get("slack"), Some(&VoiceLens::Clean));
        assert_eq!(updated.app_voice_profiles.get("outlook"), Some(&VoiceLens::Email));
        assert!(updated.jev_enabled);
        save(&path, &updated).expect("save");
        assert_eq!(load(&path), updated);

        // Empty or >64-char keys rejected by patch.
        assert_eq!(
            apply(&Settings::default(), patch(serde_json::json!({ "appVoiceProfiles": { "   ": "raw" } }))),
            Err("invalid_app_voice_profile".into())
        );
        let overlong = "a".repeat(MAX_APP_PROFILE_KEY_LEN + 1);
        assert_eq!(
            apply(&Settings::default(), patch(serde_json::json!({ "appVoiceProfiles": { overlong: "raw" } }))),
            Err("invalid_app_voice_profile".into())
        );

        // >64 distinct profiles rejected by patch.
        let mut too_many = serde_json::Map::new();
        for i in 0..=MAX_APP_VOICE_PROFILES {
            too_many.insert(format!("app-{i}"), serde_json::json!("clean"));
        }
        assert_eq!(
            apply(&Settings::default(), patch(serde_json::json!({ "appVoiceProfiles": too_many }))),
            Err("too_many_app_voice_profiles".into())
        );
    }

    #[test]
    fn summary_receiver_audio_alerts_and_auto_expand_working_default_validate_and_persist() {
        let scratch = Scratch::new("settings-horizon-drift");
        let path = settings_path(&scratch.0);

        // Older file missing keys loads Horizon Drift defaults cleanly.
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.summary_receiver, "auto");
        assert!(loaded.audio_alerts);
        assert!(loaded.auto_expand_working);
        assert_eq!(loaded.note, "kept");

        // Corrupt/unknown summaryReceiver on disk falls back to "auto" without disturbing other keys.
        fs::write(
            &path,
            serde_json::json!({ "summaryReceiver": "spaceship", "audioAlerts": false, "note": "kept" }).to_string(),
        )
        .expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.summary_receiver, "auto");
        assert!(!loaded.audio_alerts);
        assert!(loaded.auto_expand_working);
        assert_eq!(loaded.note, "kept");

        // All 4 valid receiver options normalize and round-trip; invalid option is rejected.
        for (raw, expected) in [("mini", "mini"), ("LITE", "lite"), (" desktop ", "desktop"), ("auto", "auto")] {
            let updated = apply(
                &Settings::default(),
                patch(serde_json::json!({
                    "summaryReceiver": raw,
                    "audioAlerts": false,
                    "autoExpandWorking": false
                })),
            )
            .expect("apply");
            assert_eq!(updated.summary_receiver, expected);
            assert!(!updated.audio_alerts);
            assert!(!updated.auto_expand_working);
            save(&path, &updated).expect("save");
            assert_eq!(load(&path), updated);
        }
        assert_eq!(
            apply(&Settings::default(), patch(serde_json::json!({ "summaryReceiver": "unknown" }))),
            Err("invalid_summary_receiver".into())
        );
    }

    #[test]
    fn color_style_corner_style_and_bar_width_default_clamp_and_persist() {
        let scratch = Scratch::new("settings-appearance-width");
        let path = settings_path(&scratch.0);

        // Older file missing appearance/width keys defaults cleanly.
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.color_style, ColorStyle::DeepNavy);
        assert_eq!(loaded.corner_style, CornerStyle::Subtle);
        assert_eq!(loaded.subnav_style, SubnavStyle::SoftWash);
        assert_eq!(loaded.idle_pill_style, IdlePillStyle::SmallIcons);
        assert_eq!(loaded.density, DensityStyle::Balanced);
        assert_eq!(loaded.font_size, FontSizeStyle::Medium);
        assert_eq!(loaded.bar_width, None);

        // Unknown enum choices and out-of-range bar widths recover independently.
        fs::write(
            &path,
            serde_json::json!({
                "colorStyle": "neon-magenta",
                "cornerStyle": "octagonal",
                "subnavStyle": "beveled-3d",
                "idlePillStyle": "rainbow-orb",
                "density": "ultra-wide",
                "fontSize": "giant",
                "barWidth": 1200,
                "note": "kept"
            })
            .to_string(),
        )
        .expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.color_style, ColorStyle::DeepNavy);
        assert_eq!(loaded.corner_style, CornerStyle::Subtle);
        assert_eq!(loaded.subnav_style, SubnavStyle::SoftWash);
        assert_eq!(loaded.idle_pill_style, IdlePillStyle::SmallIcons);
        assert_eq!(loaded.density, DensityStyle::Balanced);
        assert_eq!(loaded.font_size, FontSizeStyle::Medium);
        assert_eq!(loaded.bar_width, Some(MAX_USER_BAR_WIDTH));

        // All 4 color styles, both corner styles, all 3 sub-nav styles, both idle pill styles, all 3 densities, all 3 font sizes, custom width, and null reset round-trip cleanly.
        for (color, corner, subnav, idle_pill, density, font_size, raw_w, exp_w) in [
            ("satin-mist", "subtle", "soft-wash", "small-icons", "airy", "medium", None, None),
            ("lite-blue", "pronounced", "underline", "color-bars", "balanced", "large", Some(480u32), Some(480u32)),
            ("deep-navy", "subtle", "minimal-dot", "small-icons", "compact", "small", Some(120u32), Some(MIN_USER_BAR_WIDTH)),
            ("matte-charcoal", "subtle", "soft-wash", "color-bars", "airy", "medium", None, None),
        ] {
            let updated = apply(
                &Settings::default(),
                patch(serde_json::json!({
                    "colorStyle": color,
                    "cornerStyle": corner,
                    "subnavStyle": subnav,
                    "idlePillStyle": idle_pill,
                    "density": density,
                    "fontSize": font_size,
                    "barWidth": raw_w
                })),
            )
            .expect("apply");
            assert_eq!(updated.bar_width, exp_w);
            save(&path, &updated).expect("save");
            assert_eq!(load(&path), updated);
        }
    }

    #[test]
    fn bar_layout_and_smart_voice_routing_default_recover_and_persist() {
        let scratch = Scratch::new("settings-bar-layout-routing");
        let path = settings_path(&scratch.0);

        // Older files missing new keys default cleanly.
        fs::write(&path, serde_json::json!({ "note": "kept" }).to_string()).expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.bar_layout, BarLayout::AmbientDock);
        assert!(loaded.bar_layout_v13_migrated);
        assert_eq!(loaded.smart_voice_routing, SmartVoiceRouting::WakeWord);
        assert_eq!(loaded.default_hotkey_action, DefaultHotkeyAction::Dictate);

        // Legacy settings file with pre-V13 barLayout and missing/false migration flag
        // migrates once to AmbientDock while preserving other keys.
        for legacy_json in [
            serde_json::json!({ "barLayout": "hybrid", "note": "kept" }),
            serde_json::json!({ "barLayout": "tri-icon", "barLayoutV13Migrated": false, "note": "kept" }),
        ] {
            fs::write(&path, legacy_json.to_string()).expect("write legacy");
            let migrated = load(&path);
            assert_eq!(migrated.bar_layout, BarLayout::AmbientDock);
            assert!(migrated.bar_layout_v13_migrated);
            assert_eq!(migrated.note, "kept");
        }

        // SettingsPatch strictly refuses barLayoutV13Migrated (deny_unknown_fields).
        assert!(
            serde_json::from_value::<SettingsPatch>(serde_json::json!({ "barLayoutV13Migrated": false })).is_err()
        );

        // Unknown values recover independently without breaking other settings.
        fs::write(
            &path,
            serde_json::json!({
                "barLayout": "floating-hologram",
                "barLayoutV13Migrated": true,
                "defaultHotkeyAction": "teleport",
                "smartVoiceRouting": "telepathy",
                "note": "kept"
            })
            .to_string(),
        )
        .expect("write");
        let loaded = load(&path);
        assert_eq!(loaded.bar_layout, BarLayout::AmbientDock);
        assert_eq!(loaded.default_hotkey_action, DefaultHotkeyAction::Dictate);
        assert_eq!(loaded.smart_voice_routing, SmartVoiceRouting::WakeWord);
        assert_eq!(loaded.note, "kept");

        // All 8 bar layouts, all 3 default hotkey actions, and all 3 voice routing modes round-trip cleanly.
        let layouts = [
            ("ambient-dock", BarLayout::AmbientDock),
            ("accordion-pill", BarLayout::AccordionPill),
            ("tri-icon", BarLayout::TriIcon),
            ("dual-capsule", BarLayout::DualCapsule),
            ("jev-omni", BarLayout::JevOmni),
            ("command-pills", BarLayout::CommandPills),
            ("logo-boss", BarLayout::LogoBoss),
            ("hybrid", BarLayout::Hybrid),
        ];
        let actions = [
            ("search", DefaultHotkeyAction::Search),
            ("control", DefaultHotkeyAction::Control),
            ("dictate", DefaultHotkeyAction::Dictate),
        ];
        let routings = [
            ("off", SmartVoiceRouting::Off),
            ("wake-word", SmartVoiceRouting::WakeWord),
            ("auto-jev", SmartVoiceRouting::AutoJev),
        ];
        for (idx, (layout_str, expected_layout)) in layouts.iter().enumerate() {
            let (action_str, expected_action) = actions[idx % actions.len()];
            let (routing_str, expected_routing) = routings[idx % routings.len()];
            let updated = apply(
                &Settings::default(),
                patch(serde_json::json!({
                    "barLayout": layout_str,
                    "defaultHotkeyAction": action_str,
                    "smartVoiceRouting": routing_str,
                })),
            )
            .expect("apply");
            assert_eq!(updated.bar_layout, *expected_layout);
            assert_eq!(updated.default_hotkey_action, expected_action);
            assert_eq!(updated.smart_voice_routing, expected_routing);
            assert!(updated.bar_layout_v13_migrated);
            save(&path, &updated).expect("save");
            assert_eq!(load(&path), updated);
        }
        assert!(
            serde_json::from_value::<SettingsPatch>(serde_json::json!({ "defaultHotkeyAction": "invalid" })).is_err()
        );
    }
}
