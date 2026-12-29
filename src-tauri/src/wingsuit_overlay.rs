// SPDX-License-Identifier: MPL-2.0
//! Native click-through transparent HUD window (`wingsuit-overlay`) for
//! Automater Mini, driving live cursor glides, Guide-mode ink shapes, and
//! mode edge glows without ever stealing focus or intercepting user clicks.
//!
//! Uses a ready-handshake (`OverlayState` + `mini_wingsuit_overlay_ready`) so
//! WebView2 never drops the first overlay payload while `overlay.html` boots.

use automater_wingsuit_core::{Command, DrawCommand, DrawShape, ExecutionMode, TaskReport};
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

pub const OVERLAY_WINDOW_LABEL: &str = "wingsuit-overlay";
pub const OVERLAY_EVENT: &str = "mini://wingsuit-overlay";

#[derive(Default)]
pub struct OverlayState {
    latest: Mutex<Option<OverlayPayload>>,
}

impl OverlayState {
    pub fn set(&self, payload: Option<OverlayPayload>) {
        if let Ok(mut g) = self.latest.lock() {
            *g = payload;
        }
    }

    pub fn current(&self) -> Option<OverlayPayload> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    fn outlived_its_question(&self, is_open: bool) -> bool {
        !is_open && self.current().is_some_and(|shown| shown.tone == "confirm")
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayShapeDto {
    pub kind: String,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
    pub label: Option<String>,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayCursorDto {
    pub x: i32,
    pub y: i32,
    pub click: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayPayload {
    pub visible: bool,
    pub tone: String,
    pub status_label: String,
    pub cursor: Option<OverlayCursorDto>,
    pub caption: Option<String>,
    pub shapes: Vec<OverlayShapeDto>,
    pub auto_clear_ms: Option<u64>,
}

struct MonitorInfo {
    pos: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    scale: f64,
}

fn active_monitor_info(app: &AppHandle) -> MonitorInfo {
    let monitor = match app.get_webview_window("main") {
        Some(window) => crate::monitors::of_window(&window),
        None => crate::monitors::primary(app),
    };
    monitor
        .map(|m| MonitorInfo {
            pos: *m.position(),
            size: *m.size(),
            scale: m.scale_factor().max(0.5),
        })
        .unwrap_or(MonitorInfo {
            pos: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(1280, 800),
            scale: 1.0,
        })
}

/// Ensures the transparent click-through overlay window exists and covers Mini's active monitor.
/// Must run on the main UI thread on Windows so WebView2 STA creation never deadlocks.
fn ensure_overlay_window_on_main(app: &AppHandle) -> Result<(), String> {
    let info = active_monitor_info(app);
    if let Some(existing) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
        let _ = existing.set_position(info.pos);
        let _ = existing.set_size(info.size);
        let _ = existing.set_ignore_cursor_events(true);
        let _ = existing.show();
        return Ok(());
    }

    let win = WebviewWindowBuilder::new(
        app,
        OVERLAY_WINDOW_LABEL,
        WebviewUrl::App("overlay.html".into()),
    )
    .title("Automater Wingsuit Overlay")
    .transparent(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .resizable(false)
    .focused(false)
    .visible(false)
    .build()
    .map_err(|e| format!("overlay_window_failed: {e}"))?;

    let _ = win.set_position(info.pos);
    let _ = win.set_size(info.size);
    // A window manager puts a frame around the overlay that takes the mouse for a moment each time it
    // appears, and what Control clicks then is lost. So on Linux none may touch it. GTK has the native
    // window for that, and for click-through, only after `realize()`.
    #[cfg(target_os = "linux")]
    if let Ok(window) = win.gtk_window() {
        use gtk::prelude::WidgetExt;
        window.realize();
        if let Some(native) = window.window() {
            native.set_override_redirect(true);
        }
    }
    let _ = win.set_ignore_cursor_events(true);
    let _ = win.show();
    Ok(())
}

/// Background on Windows moves no pointer, and the app that it works in can be behind
/// other windows. A pointer or a ring there would point at the wrong thing.
fn is_shown(command: &Command, mode: ExecutionMode) -> bool {
    let points = matches!(command, Command::Move { .. } | Command::Click { .. } | Command::Drag { .. });
    !(points && crate::wingsuit::is_quiet(mode))
}

/// Builds a live mid-flight HUD payload for a single streamed step so the user
/// sees the cursor glide, click ripple, circle, or caption IMMEDIATELY as lines stream.
pub fn payload_from_step(
    app: &AppHandle,
    step: &automater_wingsuit_core::StepOutcome,
    mode: ExecutionMode,
) -> Option<OverlayPayload> {
    if !is_shown(&step.command, mode) {
        return None;
    }
    let info = active_monitor_info(app);
    let to_css_x = |px: i32| -> i32 { ((px - info.pos.x) as f64 / info.scale).round() as i32 };
    let to_css_y = |py: i32| -> i32 { ((py - info.pos.y) as f64 / info.scale).round() as i32 };
    let mut shapes = Vec::new();
    let mut cursor = None;
    let mut caption = None;

    match &step.command {
        Command::Move { x, y } => {
            cursor = Some(OverlayCursorDto { x: to_css_x(*x), y: to_css_y(*y), click: false });
        }
        Command::Click { x, y, .. } => {
            let (cx, cy) = (to_css_x(*x), to_css_y(*y));
            cursor = Some(OverlayCursorDto { x: cx, y: cy, click: true });
            shapes.push(OverlayShapeDto {
                kind: "point".into(),
                x1: cx,
                y1: cy,
                x2: cx,
                y2: cy,
                label: None,
                color: None,
            });
        }
        Command::Drag { x1, y1, x2, y2 } => {
            let (cx1, cy1, cx2, cy2) = (to_css_x(*x1), to_css_y(*y1), to_css_x(*x2), to_css_y(*y2));
            cursor = Some(OverlayCursorDto { x: cx2, y: cy2, click: true });
            shapes.push(OverlayShapeDto {
                kind: "arrow".into(),
                x1: cx1,
                y1: cy1,
                x2: cx2,
                y2: cy2,
                label: Some("Drag".into()),
                color: None,
            });
        }
        Command::Draw(DrawCommand::Point { x: Some(x), y: Some(y), label, .. }) => {
            let (cx, cy) = (to_css_x(*x), to_css_y(*y));
            cursor = Some(OverlayCursorDto { x: cx, y: cy, click: false });
            shapes.push(OverlayShapeDto {
                kind: "point".into(),
                x1: cx,
                y1: cy,
                x2: cx,
                y2: cy,
                label: label.clone(),
                color: None,
            });
        }
        Command::Draw(DrawCommand::Shape { shape, x1, y1, x2, y2, label, color }) => {
            let kind = match shape {
                DrawShape::Circle | DrawShape::Oval => "circle",
                DrawShape::Arrow | DrawShape::Line => "arrow",
                DrawShape::Highlight | DrawShape::Underline => "highlight",
                _ => "box",
            };
            shapes.push(OverlayShapeDto {
                kind: kind.into(),
                x1: to_css_x(*x1),
                y1: to_css_y(*y1),
                x2: to_css_x(*x2),
                y2: to_css_y(*y2),
                label: label.clone(),
                color: color.clone(),
            });
        }
        Command::Say { text } => {
            caption = Some(text.clone());
        }
        Command::Draw(DrawCommand::Answer { markdown }) if !markdown.trim().is_empty() => {
            caption = Some(markdown.clone());
        }
        Command::Done { summary } if !summary.trim().is_empty() => {
            caption = Some(summary.clone());
        }
        _ => return None,
    }

    let (tone, status_label) = match mode {
        ExecutionMode::Guide => ("guide".into(), "Wingsuit · Guiding (never clicks)".into()),
        ExecutionMode::Drive => ("drive".into(), "Wingsuit · Flying (Esc ×2 stop)".into()),
        ExecutionMode::DryRun => ("guide".into(), "Wingsuit · Preview".into()),
        ExecutionMode::Background => ("guide".into(), "Wingsuit · Active".into()),
    };

    Some(OverlayPayload {
        visible: true,
        tone,
        status_label,
        cursor,
        caption,
        shapes,
        auto_clear_ms: Some(4500),
    })
}

/// Translates a completed/pending [`TaskReport`] into a live HUD payload,
/// converting physical desktop coordinates into overlay-local logical CSS pixels.
pub fn payload_from_report(app: &AppHandle, report: &TaskReport) -> OverlayPayload {
    let info = active_monitor_info(app);
    let to_css_x = |px: i32| -> i32 { ((px - info.pos.x) as f64 / info.scale).round() as i32 };
    let to_css_y = |py: i32| -> i32 { ((py - info.pos.y) as f64 / info.scale).round() as i32 };
    let mut shapes = Vec::new();
    let mut cursor = None;
    for step in report.steps.iter().filter(|step| is_shown(&step.command, report.mode)) {
        match &step.command {
            Command::Move { x, y } => {
                cursor = Some(OverlayCursorDto { x: to_css_x(*x), y: to_css_y(*y), click: false });
            }
            Command::Click { x, y, .. } => {
                let cx = to_css_x(*x);
                let cy = to_css_y(*y);
                cursor = Some(OverlayCursorDto { x: cx, y: cy, click: true });
                shapes.push(OverlayShapeDto {
                    kind: "point".into(),
                    x1: cx,
                    y1: cy,
                    x2: cx,
                    y2: cy,
                    label: None,
                    color: None,
                });
            }
            Command::Drag { x1, y1, x2, y2 } => {
                let (cx1, cy1, cx2, cy2) = (to_css_x(*x1), to_css_y(*y1), to_css_x(*x2), to_css_y(*y2));
                cursor = Some(OverlayCursorDto { x: cx2, y: cy2, click: true });
                shapes.push(OverlayShapeDto {
                    kind: "arrow".into(),
                    x1: cx1,
                    y1: cy1,
                    x2: cx2,
                    y2: cy2,
                    label: Some("Drag".into()),
                    color: None,
                });
            }
            Command::Draw(DrawCommand::Point { x: Some(x), y: Some(y), label, .. }) => {
                let cx = to_css_x(*x);
                let cy = to_css_y(*y);
                cursor = Some(OverlayCursorDto { x: cx, y: cy, click: false });
                shapes.push(OverlayShapeDto {
                    kind: "point".into(),
                    x1: cx,
                    y1: cy,
                    x2: cx,
                    y2: cy,
                    label: label.clone(),
                    color: None,
                });
            }
            Command::Draw(DrawCommand::Shape { shape, x1, y1, x2, y2, label, color }) => {
                let kind = match shape {
                    DrawShape::Circle | DrawShape::Oval => "circle",
                    DrawShape::Arrow | DrawShape::Line => "arrow",
                    DrawShape::Highlight | DrawShape::Underline => "highlight",
                    _ => "box",
                };
                shapes.push(OverlayShapeDto {
                    kind: kind.into(),
                    x1: to_css_x(*x1),
                    y1: to_css_y(*y1),
                    x2: to_css_x(*x2),
                    y2: to_css_y(*y2),
                    label: label.clone(),
                    color: color.clone(),
                });
            }
            _ => {}
        }
    }

    let (tone, status_label) = if report.awaiting_confirmation.is_some() {
        ("confirm".into(), "Wingsuit · Waiting for confirmation".into())
    } else {
        match report.mode {
            ExecutionMode::Guide => ("guide".into(), "Wingsuit · Show me (never clicks)".into()),
            ExecutionMode::Drive => ("drive".into(), "Wingsuit · Control active".into()),
            ExecutionMode::DryRun => ("guide".into(), "Wingsuit · Preview mode".into()),
            ExecutionMode::Background => ("guide".into(), "Wingsuit · Quiet mode".into()),
        }
    };

    let has_visual = !shapes.is_empty() || cursor.is_some() || !report.spoken_replies.is_empty();
    OverlayPayload {
        visible: has_visual || report.awaiting_confirmation.is_some(),
        tone,
        status_label,
        cursor,
        caption: report.spoken_replies.first().cloned(),
        shapes,
        auto_clear_ms: if report.awaiting_confirmation.is_some() { None } else { Some(5500) },
    }
}

pub fn show_payload(app: &AppHandle, payload: &OverlayPayload) {
    if let Some(st) = app.try_state::<OverlayState>() {
        st.set(if payload.visible { Some(payload.clone()) } else { None });
    }
    if payload.visible {
        let app_handle = app.clone();
        let payload_owned = payload.clone();
        let _ = app.run_on_main_thread(move || {
            match ensure_overlay_window_on_main(&app_handle) {
                Ok(()) => {
                    let _ = app_handle.emit_to(OVERLAY_WINDOW_LABEL, OVERLAY_EVENT, &payload_owned);
                }
                Err(err) => {
                    eprintln!("[mini] {err}");
                }
            }
        });
    } else {
        clear_overlay(app);
    }
}

pub fn show_demo_preview(app: &AppHandle) -> Result<(), String> {
    let info = active_monitor_info(app);
    let w = info.size.width as f64 / info.scale;
    let h = info.size.height as f64 / info.scale;
    let cx = (w * 0.5).round() as i32;
    let cy = (h * 0.42).round() as i32;
    let payload = OverlayPayload {
        visible: true,
        tone: "guide".into(),
        status_label: "Wingsuit · Live Click-Through Overlay".into(),
        cursor: Some(OverlayCursorDto { x: cx, y: cy, click: true }),
        caption: Some("Click-through overlay is live — you can click right through this HUD. Press Esc twice anytime to stop.".into()),
        shapes: vec![
            OverlayShapeDto {
                kind: "circle".into(),
                x1: cx - 52,
                y1: cy - 52,
                x2: cx + 52,
                y2: cy + 52,
                label: Some("Wingsuit target".into()),
                color: Some("#62dec0".into()),
            },
            OverlayShapeDto {
                kind: "arrow".into(),
                x1: cx - 160,
                y1: cy - 90,
                x2: cx - 50,
                y2: cy - 22,
                label: None,
                color: Some("#62dec0".into()),
            },
        ],
        auto_clear_ms: Some(5500),
    };
    show_payload(app, &payload);
    Ok(())
}

pub fn show_live_caption(app: &AppHandle, tone: &str, status_label: &str, caption: Option<String>) {
    let payload = OverlayPayload {
        visible: true,
        tone: tone.to_string(),
        status_label: status_label.to_string(),
        cursor: None,
        caption,
        shapes: Vec::new(),
        auto_clear_ms: None,
    };
    show_payload(app, &payload);
}

/// The frame of a question stays until somebody answers. When the app or the mode changes, nobody does.
pub fn end_question(app: &AppHandle, is_open: bool) {
    if app.try_state::<OverlayState>().is_some_and(|shown| shown.outlived_its_question(is_open)) {
        clear_overlay(app);
    }
}

pub fn clear_overlay(app: &AppHandle) {
    if let Some(st) = app.try_state::<OverlayState>() {
        st.set(None);
    }
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = app_handle.get_webview_window(OVERLAY_WINDOW_LABEL) {
            let off = OverlayPayload {
                visible: false,
                tone: "guide".into(),
                status_label: "Wingsuit".into(),
                cursor: None,
                caption: None,
                shapes: Vec::new(),
                auto_clear_ms: None,
            };
            let _ = app_handle.emit_to(OVERLAY_WINDOW_LABEL, OVERLAY_EVENT, &off);
            let _ = win.hide();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_shows_no_pointer_where_none_moves() {
        for command in [
            Command::Click { x: 4, y: 2, button: automater_wingsuit_core::MouseButton::Left, count: 1 },
            Command::Drag { x1: 4, y1: 2, x2: 8, y2: 6 },
        ] {
            assert!(is_shown(&command, ExecutionMode::Drive));
            assert_eq!(is_shown(&command, ExecutionMode::Background), !cfg!(windows));
        }
        assert!(is_shown(&Command::Say { text: "Done".into() }, ExecutionMode::Background));
    }

    /// When the app or the mode changes, a question ends without an answer. Its frame has to go as well.
    #[test]
    fn a_question_leaves_the_screen_once_it_is_no_longer_open() {
        let shown = |tone: &str| {
            let state = OverlayState::default();
            state.set(Some(OverlayPayload {
                visible: true,
                tone: tone.into(),
                status_label: String::new(),
                cursor: None,
                caption: None,
                shapes: Vec::new(),
                auto_clear_ms: None,
            }));
            state
        };
        assert!(shown("confirm").outlived_its_question(false));
        assert!(!shown("confirm").outlived_its_question(true));
        assert!(!shown("drive").outlived_its_question(false));
        assert!(!OverlayState::default().outlived_its_question(false));
        let every_change = include_str!("commands.rs").split("pub fn emit_state(").nth(1).unwrap().split("\n}").next().unwrap();
        assert!(every_change.contains("wingsuit_overlay::end_question(app, state.wingsuit.pending_confirm.is_some());"));
    }

    /// Control clicks at the very moment the overlay appears, so it must let the mouse through before
    /// `show()`. On Linux `realize()` has to come first: without a native window, asking for that closes
    /// the whole app (tao unwraps the missing window).
    #[test]
    fn the_new_overlay_never_takes_a_click_while_it_appears() {
        let source = include_str!("wingsuit_overlay.rs");
        let new_window = source.split(".build()").nth(1).unwrap().split("Ok(())").next().unwrap();
        let steps = [".realize()", ".set_override_redirect(true)", "win.set_ignore_cursor_events(true)", "win.show()"];
        let at = steps.map(|step| {
            assert_eq!(new_window.matches(step).count(), 1, "{step} once");
            new_window.find(step)
        });
        assert!(at.is_sorted(), "{steps:?} in this order");
    }
}
