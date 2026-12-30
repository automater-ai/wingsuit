// SPDX-License-Identifier: MPL-2.0
//! Standalone floating Settings pop-up window (`settings`) for Automater Mini
//! (Concept A: Fixed Right-Dock Strip). Clicking the gear button on the fixed
//! `472 × 48` bar opens this separate `520 × 440` window so the floating bar
//! never stretches or jumps across the desktop.

use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder};

pub const SETTINGS_WINDOW: &str = "settings";
pub const SETTINGS_WINDOW_EVENT: &str = "mini://settings-window";
pub const SETTINGS_TAB_EVENT: &str = "mini://settings-tab";

pub const SETTINGS_WIDTH: f64 = 520.0;
pub const SETTINGS_HEIGHT: f64 = 440.0;
const BAR_GAP: f64 = 12.0;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsWindowState {
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
}

/// Lock-light tracker managed by Tauri so off-thread commands and main-thread
/// close events know whether the standalone Settings window is open.
pub struct SettingsWindowTracker {
    open: AtomicBool,
    tab: Mutex<String>,
}

impl Default for SettingsWindowTracker {
    fn default() -> Self {
        Self {
            open: AtomicBool::new(false),
            tab: Mutex::new("voice".to_string()),
        }
    }
}

impl SettingsWindowTracker {
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    pub fn set_open(&self, open: bool, tab: Option<&str>) {
        self.open.store(open, Ordering::SeqCst);
        if let Some(t) = tab {
            if let Ok(mut g) = self.tab.lock() {
                *g = t.to_string();
            }
        }
    }

    pub fn active_tab(&self) -> String {
        self.tab
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "voice".to_string())
    }
}

/// Allowlisted sidebar tab ids for the standalone Settings pop-up window.
/// Community builds never allow routing to the `"lite"` showcase tab.
pub fn sanitize_tab(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim).unwrap_or("voice") {
        "voice" => "voice",
        "wingsuit" => "wingsuit",
        "tape" | "activity" => "tape",
        "mini" | "general" => "mini",
        #[cfg(feature = "official")]
        "lite" => "lite",
        _ => "voice",
    }
}

/// Computes a crisp, clamped outer physical position for the `520 × 440`
/// Settings pop-up window on the same monitor work area as Mini's main bar.
/// If the bar sits near the top/bottom center, places Settings neatly below
/// (or above) the bar with a 12px gap; always clamped strictly on-screen.
pub fn compute_settings_position(
    area_origin: PhysicalPosition<i32>,
    area_width: u32,
    area_height: u32,
    scale: f64,
    bar_rect: Option<(PhysicalPosition<i32>, u32, u32)>,
) -> PhysicalPosition<i32> {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pw = (SETTINGS_WIDTH * safe_scale).round() as i32;
    let ph = (SETTINGS_HEIGHT * safe_scale).round() as i32;
    let gap = (BAR_GAP * safe_scale).round() as i32;
    let max_x = area_origin.x + (area_width as i32 - pw).max(0);
    let max_y = area_origin.y + (area_height as i32 - ph).max(0);

    let (desired_x, desired_y) = if let Some((bar_pos, bar_w, bar_h)) = bar_rect {
        let bar_cx = bar_pos.x + (bar_w as i32) / 2;
        let x = bar_cx - pw / 2;
        let bar_mid_y = bar_pos.y + (bar_h as i32) / 2;
        let area_mid_y = area_origin.y + (area_height as i32) / 2;
        let below_y = bar_pos.y + (bar_h as i32) + gap;
        let above_y = bar_pos.y - ph - gap;
        let y = if bar_mid_y >= area_mid_y {
            if above_y >= area_origin.y { above_y } else { area_origin.y + (area_height as i32 - ph) / 2 }
        } else if below_y + ph <= area_origin.y + area_height as i32 {
            below_y
        } else {
            area_origin.y + (area_height as i32 - ph) / 2
        };
        (x, y)
    } else {
        (
            area_origin.x + (area_width as i32 - pw) / 2,
            area_origin.y + (area_height as i32 - ph) / 2,
        )
    };

    PhysicalPosition::new(
        desired_x.clamp(area_origin.x, max_x),
        desired_y.clamp(area_origin.y, max_y),
    )
}

fn target_position_for_app(app: &AppHandle) -> Option<PhysicalPosition<i32>> {
    let main = app.get_webview_window(crate::tray::MAIN_WINDOW);
    let monitor = match &main {
        Some(window) => crate::monitors::of_window(window),
        None => crate::monitors::primary(app),
    }?;
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let bar_rect = main.as_ref().and_then(|w| {
        let pos = w.outer_position().ok()?;
        let size = w.outer_size().ok()?;
        // Ignore Windows minimized sentinel coordinates.
        if pos.x <= -30_000 || pos.y <= -30_000 {
            return None;
        }
        Some((pos, size.width, size.height))
    });
    Some(compute_settings_position(
        area.position,
        area.size.width,
        area.size.height,
        scale,
        bar_rect,
    ))
}

fn emit_window_state(app: &AppHandle, open: bool, tab: Option<&str>) {
    if let Some(tracker) = app.try_state::<SettingsWindowTracker>() {
        tracker.set_open(open, tab);
    }
    let payload = SettingsWindowState {
        open,
        tab: tab.map(ToOwned::to_owned),
    };
    let _ = app.emit(SETTINGS_WINDOW_EVENT, &payload);
}

/// Opens, focuses, switches tab on, or (when `toggle` is true and already open
/// on the same tab) hides the standalone Settings pop-up window.
/// Always creates/manipulates the secondary WebView2 window on the main UI thread.
pub fn open(app: &AppHandle, requested_tab: Option<&str>, toggle: bool) -> Result<bool, String> {
    let resolved_tab = sanitize_tab(requested_tab);
    let was_open = app
        .try_state::<SettingsWindowTracker>()
        .is_some_and(|t| t.is_open());
    let current_tab = app
        .try_state::<SettingsWindowTracker>()
        .map(|t| t.active_tab())
        .unwrap_or_else(|| "voice".to_string());

    let should_toggle_close = toggle
        && was_open
        && (requested_tab.is_none() || current_tab == resolved_tab);

    if should_toggle_close {
        close(app);
        return Ok(false);
    }

    let app_handle = app.clone();
    let tab_owned = resolved_tab.to_string();
    app.run_on_main_thread(move || {
        let pos = target_position_for_app(&app_handle);
        if let Some(existing) = app_handle.get_webview_window(SETTINGS_WINDOW) {
            let was_visible = existing.is_visible().unwrap_or(false);
            if !was_visible {
                if let Some(at) = pos {
                    let _ = existing.set_size(LogicalSize::new(SETTINGS_WIDTH, SETTINGS_HEIGHT));
                    let _ = existing.set_position(at);
                    let _ = existing.set_size(LogicalSize::new(SETTINGS_WIDTH, SETTINGS_HEIGHT));
                    let _ = existing.set_position(at);
                }
            }
            let _ = existing.unminimize();
            let _ = existing.show();
            focus_webview_window(&existing);
            let _ = app_handle.emit_to(SETTINGS_WINDOW, SETTINGS_TAB_EVENT, &tab_owned);
            emit_window_state(&app_handle, true, Some(&tab_owned));
            return;
        }

        let title = if cfg!(feature = "official") {
            "Automater Mini Settings"
        } else {
            "Mini Settings"
        };
        let url = format!("index.html?window=settings&ctab={tab_owned}");
        let builder = WebviewWindowBuilder::new(
            &app_handle,
            SETTINGS_WINDOW,
            WebviewUrl::App(url.into()),
        )
        .title(title)
        .inner_size(SETTINGS_WIDTH, SETTINGS_HEIGHT)
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .maximizable(false)
        .always_on_top(false)
        .skip_taskbar(false)
        .visible(false)
        .focused(true);

        match builder.build() {
            Ok(win) => {
                #[cfg(target_os = "linux")]
                {
                    let w = Some(tauri::LogicalUnit(SETTINGS_WIDTH).into());
                    let h = Some(tauri::LogicalUnit(SETTINGS_HEIGHT).into());
                    let _ = win.set_size_constraints(tauri::WindowSizeConstraints {
                        min_width: w,
                        max_width: w,
                        min_height: h,
                        max_height: h,
                    });
                }
                if let Some(at) = pos {
                    let _ = win.set_position(at);
                    let _ = win.set_size(LogicalSize::new(SETTINGS_WIDTH, SETTINGS_HEIGHT));
                    let _ = win.set_position(at);
                }
                let _ = win.show();
                focus_webview_window(&win);
                emit_window_state(&app_handle, true, Some(&tab_owned));
            }
            Err(err) => {
                eprintln!("[mini] settings_window_failed: {err}");
                emit_window_state(&app_handle, false, None);
            }
        }
    })
    .map_err(|e| format!("settings_window_dispatch_failed: {e}"))?;

    Ok(true)
}

/// Focuses a Tauri WebviewWindow without triggering tao's synthetic left-Alt injection on Windows.
pub(crate) fn focus_webview_window(win: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        if let Ok(hwnd) = win.hwnd() {
            let _ = automater_os_control::focus_window_without_synthetic_alt(hwnd.0 as isize);
            return;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = win.set_focus();
    }
}

/// Hides the standalone Settings pop-up window cleanly from any thread.
pub fn close(app: &AppHandle) {
    if let Some(capture) = app.try_state::<crate::commands::HotkeyCapture>() {
        capture.set(false);
    }
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_handle.get_webview_window(SETTINGS_WINDOW) {
            let _ = win.hide();
        }
        emit_window_state(&app_handle, false, None);
    });
}

/// Direct main-thread close handler for `WindowEvent::CloseRequested` on the
/// `"settings"` window (never blocks on `run_on_main_thread` and never hides `"main"`).
pub fn handle_close_requested(window: &tauri::Window) {
    let app = window.app_handle();
    if let Some(capture) = app.try_state::<crate::commands::HotkeyCapture>() {
        capture.set(false);
    }
    let _ = window.hide();
    emit_window_state(app, false, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_tab_enforces_allowlist_and_community_boundary() {
        assert_eq!(sanitize_tab(None), "voice");
        assert_eq!(sanitize_tab(Some("voice")), "voice");
        assert_eq!(sanitize_tab(Some("wingsuit")), "wingsuit");
        assert_eq!(sanitize_tab(Some("tape")), "tape");
        assert_eq!(sanitize_tab(Some("activity")), "tape");
        assert_eq!(sanitize_tab(Some("mini")), "mini");
        assert_eq!(sanitize_tab(Some("general")), "mini");
        assert_eq!(sanitize_tab(Some("evil&foo=1")), "voice");
        #[cfg(feature = "official")]
        assert_eq!(sanitize_tab(Some("lite")), "lite");
        #[cfg(not(feature = "official"))]
        assert_eq!(sanitize_tab(Some("lite")), "voice");
    }

    #[test]
    fn compute_settings_position_places_below_top_bar_above_bottom_bar_and_clamps_on_screen() {
        let origin = PhysicalPosition::new(0, 0);
        // Bar at top-center (724, 12, 472x48) on 1920x1080@1x -> Settings centered below at y = 12 + 48 + 12 = 72
        let below = compute_settings_position(
            origin,
            1920,
            1080,
            1.0,
            Some((PhysicalPosition::new(724, 12), 472, 48)),
        );
        assert_eq!(below, PhysicalPosition::new(700, 72));

        // Bar at bottom-right (1440, 1000, 472x48) -> Settings opens above bar and clamps right edge inside 1920
        let above = compute_settings_position(
            origin,
            1920,
            1080,
            1.0,
            Some((PhysicalPosition::new(1440, 1000), 472, 48)),
        );
        assert_eq!(above, PhysicalPosition::new(1400, 548));
        assert!(above.x + 520 <= 1920);
        assert!(above.y + 440 <= 1000 - 12);

        // Bar near left edge -> clamped to area_origin.x (never off-screen left)
        let left = compute_settings_position(
            origin,
            1920,
            1080,
            1.0,
            Some((PhysicalPosition::new(8, 24), 472, 48)),
        );
        assert_eq!(left, PhysicalPosition::new(0, 84));
    }
}
