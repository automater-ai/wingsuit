// SPDX-License-Identifier: MPL-2.0
//! Mini's settings: one JSON file in the app data dir, written atomically
//! (temp file, then rename). A missing or unreadable file yields the defaults
//! and stays untouched until the next save.

use crate::usage::{self, UsageProviderId};
use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SETTINGS_FILE: &str = "settings.json";
const MAX_NOTE_BYTES: usize = 64 * 1024;
/// Not Ctrl+Alt+Space: on Windows Claude desktop's quick entry registers
/// that, and macOS switches input sources with Ctrl+Option+Space.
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
    /// Agents talk back: the local speak endpoint runs while this is on.
    pub talk_back_enabled: bool,
    /// One of the Kokoro voice ids (`state::KOKORO_VOICE_IDS`).
    pub talk_back_voice: String,
    /// Project folders whose Claude Code hooks Mini wrote, in the order added.
    pub talk_back_projects: Vec<String>,
    pub note: String,
    /// Up to two providers whose plan usage Mini shows. Empty until the user picks.
    #[serde(default, deserialize_with = "usage_providers")]
    pub usage_providers: Vec<UsageProviderId>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            settings_version: SettingsVersion::default(),
            navigation_style: NavigationStyle::Labels,
            hotkey: DEFAULT_HOTKEY.to_string(),
            hotkey_mode: HotkeyMode::Hold,
            mic_device_id: None,
            models_dir: None,
            engine_provider: EngineProvider::Auto,
            // The bar shows hotkey takes; the pill is the choice in Settings.
            hud_enabled: false,
            autostart: false,
            update_channel: UpdateChannel::Stable,
            correction_learning: true,
            follow_core_look: false,
            accent: Accent::Mint,
            talk_back_enabled: false,
            talk_back_voice: DEFAULT_VOICE.to_string(),
            talk_back_projects: Vec::new(),
            note: String::new(),
            usage_providers: Vec::new(),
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
    pub usage_providers: Option<Vec<UsageProviderId>>,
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
    if !voice_is_valid(&settings.talk_back_voice) {
        settings.talk_back_voice = DEFAULT_VOICE.to_string();
    }
    settings.usage_providers = usage::sanitize_usage_providers(settings.usage_providers);
    settings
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
        next.hotkey = hotkey.to_string();
    }
    if let Some(mode) = patch.hotkey_mode {
        next.hotkey_mode = mode;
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
        assert_eq!(settings.hotkey, "Ctrl+Alt+Shift+Space");
        assert_eq!(settings.hotkey_mode, HotkeyMode::Hold);
        assert_eq!(settings.engine_provider, EngineProvider::Auto);
        assert!(!settings.hud_enabled);
        assert!(!settings.autostart);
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
    }

    #[test]
    fn usage_providers_of_three_are_cut_to_two_on_load() {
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
                "usageProviders": ["claude", "codex", "kimi", "claude"]
            })
            .to_string(),
        )
        .expect("write");
        let settings = load(&path);
        assert_eq!(settings.usage_providers, vec![UsageProviderId::Claude, UsageProviderId::Codex]);
        let next = apply(&settings, patch(serde_json::json!({ "usageProviders": ["kimi", "zai", "claude"] }))).unwrap();
        assert_eq!(next.usage_providers, vec![UsageProviderId::Kimi, UsageProviderId::Zai]);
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
}
