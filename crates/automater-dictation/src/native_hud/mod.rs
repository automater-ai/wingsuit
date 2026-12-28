// SPDX-License-Identifier: Apache-2.0
//! Native (non-webview) dictation HUD — Windows implementation, and the ONLY
//! dictation HUD (the legacy webview HUD was deleted at the Phase-4 cleanup,
//! 2026-09-01; unrecoverable native failure now means no HUD for the session,
//! never a webview window). The host app keeps the public API and routes
//! here, passing a [`HudHost`] for what the pill needs from it.
//!
//! Never steals focus (window is WS_EX_NOACTIVATE and nothing here ever
//! focuses it) and never runs unless a dictation take shows it.

mod present;
mod present_windows;
mod render_thread;
mod scene;
mod text;
mod window_win32;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use automater_json::{JsonDeserialize, JsonSerialize};

use crate::hud_style::{DictationSurface, HUD_STYLE_FILE};
pub use window_win32::HudAction;

/// What the pill needs from the app that hosts it. Called from the render
/// thread, so every method must return promptly (spawn any real work).
pub trait HudHost: Send + Sync + 'static {
    /// A hover-action click (Stop, Cancel, Open app) in the pill's current phase.
    fn on_action(&self, action: HudAction, phase: HudPhase);
    /// Current input level for the VU bars, 0.0..=1.0.
    fn level(&self) -> f32;
    /// Directory holding `HUD_STYLE_FILE`; `None` = unavailable (defaults apply).
    fn style_dir(&self) -> Option<std::path::PathBuf>;
}

/// Phase 4 (2026-09-01): native is the default — and the ONLY — dictation
/// HUD on Windows; the webview HUD is deleted. `AUTOMATER_NATIVE_HUD=0` is
/// the escape hatch (no HUD at all, dictation itself unaffected).
const DEFAULT_NATIVE: bool = true;
const ENV_GATE: &str = "AUTOMATER_NATIVE_HUD";

/// Set on unrecoverable native failure; the HUD then stays off for the rest
/// of the app session (dictation itself keeps working).
pub(crate) static NATIVE_DISABLED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static HOVERED: AtomicBool = AtomicBool::new(false);
/// True while the CURRENT take is native-rendered, so mid-take phase calls
/// route to the same backend that showed the window.
static NATIVE_SESSION: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudPhase {
    Listening,
    Transcribing,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub(crate) enum HudStyle {
    None,
    Pill,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub(crate) enum HudTheme {
    Dark,
    Light,
}

#[derive(Debug, Clone)]
pub(crate) struct TranscriptView {
    pub text: String,
    pub committed_prefix_len: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct HudSnapshot {
    pub phase: HudPhase,
    pub message: String,
    pub style: HudStyle,
    pub theme: HudTheme,
    pub visible: bool,
    pub reduced_motion: bool,
    pub transcript: Option<TranscriptView>,
    pub processing_started_at: Option<Instant>,
}

impl Default for HudSnapshot {
    fn default() -> Self {
        Self {
            phase: HudPhase::Listening,
            message: String::new(),
            style: HudStyle::Live,
            theme: HudTheme::Dark,
            visible: false,
            reduced_motion: false,
            transcript: None,
            processing_started_at: None,
        }
    }
}

pub(crate) struct HudShared {
    snap: Mutex<HudSnapshot>,
    generation: AtomicU64,
    render_thread: Mutex<Option<std::thread::Thread>>,
}

impl HudShared {
    fn new() -> Self {
        Self {
            snap: Mutex::new(HudSnapshot::default()),
            generation: AtomicU64::new(0),
            render_thread: Mutex::new(None),
        }
    }

    fn lock_snap(&self) -> std::sync::MutexGuard<'_, HudSnapshot> {
        self.snap
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn update(&self, mutate: impl FnOnce(&mut HudSnapshot)) {
        {
            let mut guard = self.lock_snap();
            mutate(&mut guard);
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Ok(guard) = self.render_thread.lock() {
            if let Some(thread) = guard.as_ref() {
                thread.unpark();
            }
        }
    }

    pub(crate) fn snapshot(&self) -> HudSnapshot {
        self.lock_snap().clone()
    }
}

struct Runtime {
    shared: Arc<HudShared>,
}

static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
static RENDER_JOIN: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

// ---------------------------------------------------------------- style file

#[derive(Debug, Clone, Copy, JsonSerialize, JsonDeserialize, PartialEq, Eq)]
struct StyleConfig {
    #[json(default = "default_style")]
    style: HudStyle,
    #[json(default = "default_theme")]
    theme: HudTheme,
    /// Optional per-machine override of the native default (file-settable for
    /// dev/runtime testing without touching the process environment). The
    /// `AUTOMATER_NATIVE_HUD` env var still wins over this.
    #[json(default, skip_serializing_if = "Option::is_none")]
    native: Option<bool>,
    /// Where the user dragged the widget (physical px, virtual-screen space).
    #[json(default, skip_serializing_if = "Option::is_none")]
    pos_x: Option<i32>,
    #[json(default, skip_serializing_if = "Option::is_none")]
    pos_y: Option<i32>,
    /// What the dictation shortcut opens. Written only by an explicit
    /// Settings choice (a drag save never invents one); absent = mini.
    #[json(default, skip_serializing_if = "Option::is_none")]
    surface: Option<DictationSurface>,
}

fn default_style() -> HudStyle {
    HudStyle::Live
}

fn default_theme() -> HudTheme {
    HudTheme::Dark
}

impl Default for StyleConfig {
    fn default() -> Self {
        Self {
            style: default_style(),
            theme: default_theme(),
            native: None,
            pos_x: None,
            pos_y: None,
            surface: None,
        }
    }
}

static STYLE_CACHE: OnceLock<Mutex<StyleConfig>> = OnceLock::new();

fn style_file_path(host: &Arc<dyn HudHost>) -> Option<std::path::PathBuf> {
    host.style_dir()
        .map(|dir| dir.join(HUD_STYLE_FILE))
}

fn style_cache(host: &Arc<dyn HudHost>) -> &'static Mutex<StyleConfig> {
    STYLE_CACHE.get_or_init(|| {
        let path = style_file_path(host);
        let raw = path.as_ref().map(std::fs::read_to_string);
        let parsed = match raw {
            Some(Ok(ref contents)) => {
                match automater_json::from_str::<StyleConfig>(contents.trim_start_matches('\u{feff}')) {
                    Ok(config) => Ok(config),
                    Err(error) => Err(format!("parse: {error}")),
                }
            }
            Some(Err(ref error)) => Err(format!("read: {error}")),
            None => Err("app data dir unavailable".to_string()),
        };
        if let Ok(config) = parsed.as_ref() {
            // Restore the remembered drag position before the first show.
            if let (Some(x), Some(y)) = (config.pos_x, config.pos_y) {
                window_win32::set_user_position(x, y);
            }
        }
        let loaded = match parsed {
            Ok(config) => config,
            Err(reason) => {
                eprintln!(
                    "[companion] native-hud: style file {} unusable ({reason}); using defaults",
                    path.as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                );
                StyleConfig::default()
            }
        };
        Mutex::new(loaded)
    })
}

pub(crate) fn style_config(host: &Arc<dyn HudHost>) -> (HudStyle, HudTheme) {
    let guard = style_cache(host)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (guard.style, guard.theme)
}

/// What the dictation shortcut opens (cached; absent = mini).
pub fn surface(host: &Arc<dyn HudHost>) -> DictationSurface {
    style_cache(host)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .surface
        .unwrap_or_default()
}

/// Persist + apply a style/theme (and optional surface) change (called from
/// the host's settings command). Atomic tmp+rename write,
/// `voice-shortcut.json` idiom. Returns the effective surface.
pub(crate) fn set_style_config(
    host: &Arc<dyn HudHost>,
    style: HudStyle,
    theme: HudTheme,
    surface: Option<DictationSurface>,
) -> Result<DictationSurface, String> {
    let config = {
        let mut guard = style_cache(host)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Preserve the per-machine `native` override, the dragged position
        // and an omitted surface across style/theme sets.
        guard.style = style;
        guard.theme = theme;
        if surface.is_some() {
            guard.surface = surface;
        }
        *guard
    };
    if let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) {
        runtime.shared.update(|s| {
            s.theme = theme;
            // Style changes apply on the NEXT take (session-scoped geometry);
            // theme recolors immediately.
        });
    }
    write_style_file(host, &config)?;
    Ok(config.surface.unwrap_or_default())
}

/// Save a finished drag so the widget reappears where the user left it.
/// Called from the render thread; failures are logged, never fatal.
pub(crate) fn persist_user_position(host: &Arc<dyn HudHost>, x: i32, y: i32) {
    let config = {
        let mut guard = style_cache(host)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pos_x = Some(x);
        guard.pos_y = Some(y);
        *guard
    };
    if let Err(error) = write_style_file(host, &config) {
        eprintln!("[companion] native-hud: position not saved: {error}");
    }
}

/// Return the widget to its automatic placement, including during a take.
pub fn reset_user_position(host: &Arc<dyn HudHost>) -> Result<(), String> {
    {
        let mut guard = style_cache(host)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = *guard;
        next.pos_x = None;
        next.pos_y = None;
        write_style_file(host, &next)?;
        *guard = next;
    }
    window_win32::clear_user_position();
    if let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) {
        runtime.shared.update(|_| {});
    }
    Ok(())
}

fn write_style_file(host: &Arc<dyn HudHost>, config: &StyleConfig) -> Result<(), String> {
    let path = style_file_path(host).ok_or_else(|| "app data dir unavailable".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("create {parent:?}: {error}"))?;
    }
    let raw = automater_json::to_string_pretty(config).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, raw).map_err(|error| format!("write {tmp:?}: {error}"))?;
    std::fs::rename(&tmp, &path).map_err(|error| format!("rename {tmp:?}: {error}"))
}

/// String-facing setter for the host's cross-platform settings command
/// (values are pre-validated there).
pub fn set_style_config_by_name(
    host: &Arc<dyn HudHost>,
    style: &str,
    theme: &str,
    surface: Option<DictationSurface>,
) -> Result<DictationSurface, String> {
    let style = match style {
        "none" => HudStyle::None,
        "live" => HudStyle::Live,
        _ => HudStyle::Pill,
    };
    let theme = match theme {
        "light" => HudTheme::Light,
        _ => HudTheme::Dark,
    };
    set_style_config(host, style, theme, surface)
}

// ------------------------------------------------------------------- gating

fn gate_from(value: Option<&str>) -> Option<bool> {
    let value = value?.trim().to_ascii_lowercase();
    match value.as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn env_gate() -> Option<bool> {
    gate_from(std::env::var(ENV_GATE).ok().as_deref())
}

fn effective_style(configured: HudStyle, forced: bool) -> HudStyle {
    if configured == HudStyle::None && forced {
        HudStyle::Pill
    } else {
        configured
    }
}

/// Should a NEW take render natively? (Mid-take calls use `session_active`.)
/// Precedence: env `AUTOMATER_NATIVE_HUD` > style-file `native` override >
/// compiled default.
pub(crate) fn is_active(host: &Arc<dyn HudHost>) -> bool {
    if NATIVE_DISABLED.load(Ordering::Relaxed) || SHUTDOWN.load(Ordering::Relaxed) {
        return false;
    }
    let config = {
        let guard = style_cache(host)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard
    };
    let env = env_gate();
    let active = match env {
        Some(false) => false,
        Some(true) => true,
        None => config.native.unwrap_or(DEFAULT_NATIVE) && config.style != HudStyle::None,
    };
    // One line per process so a silently-inactive native HUD is diagnosable
    // from lite.log without a debugger.
    static GATE_LOGGED: AtomicBool = AtomicBool::new(false);
    if !GATE_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[companion] native-hud: gate env={env:?} file_native={:?} style={:?} default={DEFAULT_NATIVE} => {active}",
            config.native, config.style
        );
    }
    active
}

pub fn session_active() -> bool {
    NATIVE_SESSION.load(Ordering::Relaxed)
}
pub fn is_hovered() -> bool {
    HOVERED.load(Ordering::Relaxed)
}

fn os_reduced_motion() -> bool {
    use windows::core::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    unsafe {
        let mut animation_enabled = BOOL(1);
        let ok = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut animation_enabled as *mut _ as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        ok.is_ok() && !animation_enabled.as_bool()
    }
}

fn ensure_runtime(host: &Arc<dyn HudHost>) -> Option<&'static Runtime> {
    let host = Arc::clone(host);
    RUNTIME
        .get_or_init(move || {
            let Some(window) = window_win32::HudWindow::create() else {
                eprintln!(
                    "[companion] native-hud: window create failed; HUD disabled this session"
                );
                NATIVE_DISABLED.store(true, Ordering::Relaxed);
                return None;
            };
            let shared = Arc::new(HudShared::new());
            let thread_shared = Arc::clone(&shared);
            let spawned = std::thread::Builder::new()
                .name("native-hud-render".into())
                .spawn(move || render_thread::run(host, thread_shared, window));
            match spawned {
                Ok(handle) => {
                    if let Ok(mut guard) = shared.render_thread.lock() {
                        *guard = Some(handle.thread().clone());
                    }
                    if let Ok(mut join) = RENDER_JOIN.lock() {
                        *join = Some(handle);
                    }
                    Some(Runtime { shared })
                }
                Err(error) => {
                    eprintln!("[companion] native-hud: render thread spawn failed: {error}");
                    NATIVE_DISABLED.store(true, Ordering::Relaxed);
                    None
                }
            }
        })
        .as_ref()
}

// ------------------------------------------------------------------- facade

/// Try to show the native HUD in Listening. Returns false when the native
/// backend is unavailable (gated off or failed) — there is no HUD then.
pub fn try_show_listening(host: &Arc<dyn HudHost>, message: &str) -> bool {
    if !is_active(host) {
        return false;
    }
    let Some(runtime) = ensure_runtime(host) else {
        return false;
    };
    let (configured, theme) = style_config(host);
    let style = effective_style(configured, env_gate() == Some(true));
    let reduced_motion = os_reduced_motion();
    let message = message.to_string();
    runtime.shared.update(move |s| {
        s.phase = HudPhase::Listening;
        s.message = message;
        s.style = style;
        s.theme = theme;
        s.reduced_motion = reduced_motion;
        s.visible = true;
        s.transcript = None;
        s.processing_started_at = None;
    });
    NATIVE_SESSION.store(true, Ordering::Relaxed);
    true
}

pub fn set_transcribing(message: &str) {
    let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) else {
        return;
    };
    let message = message.to_string();
    runtime.shared.update(move |s| {
        s.phase = HudPhase::Transcribing;
        s.processing_started_at.get_or_insert_with(Instant::now);
        s.message = message;
        s.visible = true;
    });
}

pub fn set_finished(ok: bool, message: &str) {
    let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) else {
        return;
    };
    let phase = if ok { HudPhase::Done } else { HudPhase::Error };
    let message = message.to_string();
    runtime.shared.update(move |s| {
        s.phase = phase;
        s.processing_started_at = None;
        s.message = message;
    });
}

pub fn hide() {
    NATIVE_SESSION.store(false, Ordering::Relaxed);
    HOVERED.store(false, Ordering::Relaxed);
    let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) else {
        return;
    };
    runtime.shared.update(|s| {
        s.visible = false;
        s.transcript = None;
    });
}

/// Live tentative text for the Live style. Display-only — never feeds paste.
pub fn note_partial_transcript(text: &str, committed_prefix_len: usize) {
    if !session_active() {
        return;
    }
    let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) else {
        return;
    };
    let text = text.to_string();
    runtime.shared.update(move |s| {
        s.transcript = Some(TranscriptView {
            committed_prefix_len: committed_prefix_len.min(text.len()),
            text,
        });
    });
}

/// App-exit teardown: stop the render loop, which hides and closes the
/// window; bounded join so shutdown can never hang on the HUD.
pub fn shutdown() {
    SHUTDOWN.store(true, Ordering::Relaxed);
    if let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) {
        runtime.shared.update(|s| s.visible = false);
    }
    if let Ok(mut guard) = RENDER_JOIN.lock() {
        if let Some(handle) = guard.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_parses_common_forms() {
        assert_eq!(gate_from(Some("1")), Some(true));
        assert_eq!(gate_from(Some("TRUE")), Some(true));
        assert_eq!(gate_from(Some("0")), Some(false));
        assert_eq!(gate_from(Some("off")), Some(false));
        assert_eq!(gate_from(Some("banana")), None);
        assert_eq!(gate_from(None), None);
    }

    #[test]
    fn forced_gate_upgrades_none_style_to_pill() {
        assert_eq!(effective_style(HudStyle::None, true), HudStyle::Pill);
        assert_eq!(effective_style(HudStyle::None, false), HudStyle::None);
        assert_eq!(effective_style(HudStyle::Live, true), HudStyle::Live);
    }

    #[test]
    fn style_config_serde_round_trip_and_defaults() {
        let parsed: StyleConfig =
            automater_json::from_str("{\"style\":\"live\",\"theme\":\"light\"}").expect("parse");
        assert_eq!(parsed.style, HudStyle::Live);
        assert_eq!(parsed.theme, HudTheme::Light);
        let empty: StyleConfig = automater_json::from_str("{}").expect("parse empty");
        assert_eq!(empty, StyleConfig::default());
        let raw = automater_json::to_string(&StyleConfig::default()).expect("serialize");
        assert!(raw.contains("\"live\"") && raw.contains("\"dark\""));
    }

    #[test]
    fn style_config_surface_defaults_to_mini_round_trips_and_rejects_unknown() {
        // A file saved by a drag (pos only) predates any surface choice.
        let legacy: StyleConfig =
            automater_json::from_str("{\"style\":\"pill\",\"theme\":\"dark\",\"pos_x\":5,\"pos_y\":7}")
                .expect("parse legacy");
        assert_eq!(legacy.surface, None);
        assert_eq!(legacy.surface.unwrap_or_default(), DictationSurface::Mini);
        assert!(!automater_json::to_string(&legacy).expect("serialize").contains("surface"));
        for surface in [DictationSurface::Mini, DictationSurface::Hud] {
            let config = StyleConfig { surface: Some(surface), pos_x: Some(5), pos_y: Some(7), ..StyleConfig::default() };
            let raw = automater_json::to_string(&config).expect("serialize");
            assert_eq!(automater_json::from_str::<StyleConfig>(&raw).expect("parse"), config);
        }
        assert!(automater_json::from_str::<StyleConfig>("{\"surface\":\"popup\"}").is_err());
    }

    #[test]
    fn shared_update_bumps_generation_and_snapshot_clones() {
        let shared = HudShared::new();
        shared.update(|s| {
            s.message = "Listening…".into();
            s.visible = true;
        });
        let snap = shared.snapshot();
        assert!(snap.visible);
        assert_eq!(snap.message, "Listening…");
        assert_eq!(shared.generation.load(Ordering::Relaxed), 1);
    }
}

// ----------------------------------------------------------------- camera-fx

/// Persistent state: the LOOPING chip should be visible right now, even if
/// the dictation HUD momentarily takes over the same window. Stored as a
/// process-wide atomic so the dictation HUD's mid-take calls (which mutate
/// the snapshot) can re-check whether to keep the chip message after they
/// finish.
pub(crate) static LOOPING_CHIP_VISIBLE: AtomicBool = AtomicBool::new(false);

/// Message rendered when the looping chip owns the widget.
pub(crate) const LOOPING_CHIP_MESSAGE: &str = "LOOPING · Camera FX";

/// Show the looping chip on the same native widget the dictation HUD uses.
/// Coexists with dictation by overwriting the snapshot message when no
/// dictation session is active; while dictation is in flight the dictation
/// phase wins (the chip reasserts itself on the next take's idle).
pub fn show_looping_chip(host: &Arc<dyn HudHost>) {
    LOOPING_CHIP_VISIBLE.store(true, Ordering::Release);
    if !is_active(host) {
        // Native HUD is gated off or disabled — stay silent.
        return;
    }
    if session_active() {
        // Dictation owns the widget mid-take; we do not steal focus.
        return;
    }
    let Some(runtime) = ensure_runtime(host) else {
        return;
    };
    let (configured, theme) = style_config(host);
    let style = effective_style(configured, env_gate() == Some(true));
    let reduced_motion = os_reduced_motion();
    runtime.shared.update(move |s| {
        s.phase = HudPhase::Done;
        s.message = LOOPING_CHIP_MESSAGE.to_string();
        s.style = style;
        s.theme = theme;
        s.reduced_motion = reduced_motion;
        s.visible = true;
        s.transcript = None;
    });
    // We do NOT set NATIVE_SESSION — the chip coexists with dictation and
    // must not block its own show/hide path.
}

/// Hide the looping chip. Safe to call when no dictation session is live
/// (will hide the widget) or when dictation owns the widget (no-op on the
/// widget; the atomic stays in sync for the next take).
pub fn hide_looping_chip() {
    LOOPING_CHIP_VISIBLE.store(false, Ordering::Release);
    if session_active() {
        return;
    }
    let Some(runtime) = RUNTIME.get().and_then(|r| r.as_ref()) else {
        return;
    };
    runtime.shared.update(|s| {
        if s.message == LOOPING_CHIP_MESSAGE {
            s.visible = false;
            s.transcript = None;
        }
    });
}
