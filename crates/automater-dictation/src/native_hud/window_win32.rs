// SPDX-License-Identifier: Apache-2.0
//! Win32 window provider for the native HUD.
//!
//! Owns a dedicated message-pump thread (same shape as
//! `voice_hotkey/windows.rs`) and a WS_POPUP window with the full
//! never-steal-focus, click-through ex-style set. The tauri raw-window route
//! was rejected: enabling `tauri/unstable` flips every webview to
//! `WindowChild` attachment and drops the frameless-resize handler the main
//! window depends on (tauri-runtime-wry 2.11.4 src/lib.rs:4684, :5269).
//!
//! Spike-verified 2026-08-27: ex-style 0x080800a8, foreground unchanged on
//! show, WindowFromPoint passes through, ULW commit ~1.4 ms.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Mutex};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW, GetWindowRect,
    PostMessageW, PostQuitMessage, RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage,
    HTCAPTION, HTCLIENT, HWND_TOPMOST, MA_NOACTIVATE, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_EXITSIZEMOVE,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// User-dragged position (physical px), and whether it still needs saving.
/// Statics because `wndproc` is a bare `extern "system" fn` with no state
/// pointer — the window is a process singleton, so this is sufficient.
static USER_POS_X: AtomicI32 = AtomicI32::new(0);
static USER_POS_Y: AtomicI32 = AtomicI32::new(0);
static HAS_USER_POS: AtomicBool = AtomicBool::new(false);
static POS_DIRTY: AtomicBool = AtomicBool::new(false);

pub(crate) fn user_position() -> Option<(i32, i32)> {
    HAS_USER_POS.load(Ordering::Relaxed).then(|| {
        (
            USER_POS_X.load(Ordering::Relaxed),
            USER_POS_Y.load(Ordering::Relaxed),
        )
    })
}

/// Seed the remembered position from the settings file at startup.
pub(crate) fn set_user_position(x: i32, y: i32) {
    USER_POS_X.store(x, Ordering::Relaxed);
    USER_POS_Y.store(y, Ordering::Relaxed);
    HAS_USER_POS.store(true, Ordering::Relaxed);
}

pub(crate) fn clear_user_position() {
    HAS_USER_POS.store(false, Ordering::Relaxed);
    POS_DIRTY.store(false, Ordering::Relaxed);
}

/// True once (per drag) when a moved position still needs persisting.
pub(crate) fn take_position_dirty() -> bool {
    POS_DIRTY.swap(false, Ordering::Relaxed)
}

// --------------------------------------------------------------- action strip
//
// The render thread publishes the hover-actions layout each frame; `wndproc`
// (a bare extern fn, so statics again) reads it for hit-testing and clicks.

/// Actions row currently drawn (hover). When false the row's pixels are
/// alpha=0, so the OS passes mouse input through them — no hit-test needed.
static ACTIONS_SHOWN: AtomicBool = AtomicBool::new(false);
/// Window-relative bottom Y (physical px) of the action region; everything
/// below is the pill body = drag handle.
static ACTION_REGION_BOTTOM: AtomicI32 = AtomicI32::new(0);
/// Window-relative button rects (l, t, r, b) in physical px; index = action.
static ACTION_RECTS: Mutex<[(i32, i32, i32, i32); ACTION_COUNT]> =
    Mutex::new([(0, 0, 0, 0); ACTION_COUNT]);
/// Pending click, -1 = none. Values are `HudAction as i32`.
static CLICKED_ACTION: AtomicI32 = AtomicI32::new(-1);

pub(crate) const ACTION_COUNT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudAction {
    Stop = 0,
    Cancel = 1,
    OpenApp = 2,
}

/// Publish this frame's action layout (render thread).
pub(crate) fn set_action_layout(
    shown: bool,
    region_bottom: i32,
    rects: [(i32, i32, i32, i32); ACTION_COUNT],
) {
    ACTIONS_SHOWN.store(shown, Ordering::Relaxed);
    ACTION_REGION_BOTTOM.store(region_bottom, Ordering::Relaxed);
    if let Ok(mut guard) = ACTION_RECTS.lock() {
        *guard = rects;
    }
}

/// Take the pending button click, if any (render thread, once per frame).
pub(crate) fn take_clicked_action() -> Option<HudAction> {
    match CLICKED_ACTION.swap(-1, Ordering::Relaxed) {
        0 => Some(HudAction::Stop),
        1 => Some(HudAction::Cancel),
        2 => Some(HudAction::OpenApp),
        _ => None,
    }
}

/// Cursor position relative to the window's top-left (physical px), or None
/// when either Win32 call fails.
pub(crate) fn cursor_in_window(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_err() {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        Some((
            point.x - rect.left,
            point.y - rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ))
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            // Pill body is the drag handle; the hover action strip above it is
            // client area so its buttons receive real clicks. When the strip
            // is not drawn its pixels are alpha=0 and input passes through the
            // window entirely (layered-window per-pixel hit-testing).
            WM_NCHITTEST => {
                if ACTIONS_SHOWN.load(Ordering::Relaxed) {
                    let x = (lparam.0 & 0xffff) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok()
                        && y - rect.top < ACTION_REGION_BOTTOM.load(Ordering::Relaxed)
                        && x >= rect.left
                        && x < rect.right
                    {
                        return LRESULT(HTCLIENT as isize);
                    }
                }
                return LRESULT(HTCAPTION as isize);
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                if ACTIONS_SHOWN.load(Ordering::Relaxed) {
                    if let Ok(rects) = ACTION_RECTS.lock() {
                        for (index, (l, t, r, b)) in rects.iter().enumerate() {
                            if x >= *l && x < *r && y >= *t && y < *b {
                                CLICKED_ACTION.store(index as i32, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            // Dragging must never pull focus off the paste target.
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_EXITSIZEMOVE => {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    USER_POS_X.store(rect.left, Ordering::Relaxed);
                    USER_POS_Y.store(rect.top, Ordering::Relaxed);
                    HAS_USER_POS.store(true, Ordering::Relaxed);
                    POS_DIRTY.store(true, Ordering::Relaxed);
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Raw HWND as a Send-able integer; all Win32 calls we make on it
/// (ShowWindow / SetWindowPos / UpdateLayeredWindow) are legal cross-thread.
pub(crate) struct HudWindow {
    hwnd_raw: isize,
}

impl HudWindow {
    /// Create the window on its own pump thread. Returns `None` (with a log
    /// line) on any failure — the caller falls back to the webview HUD.
    pub(crate) fn create() -> Option<Self> {
        let (tx, rx) = mpsc::channel::<Option<isize>>();
        let spawned = std::thread::Builder::new()
            .name("native-hud-window".into())
            .spawn(move || unsafe {
                let hinstance = match GetModuleHandleW(None) {
                    Ok(h) => h,
                    Err(error) => {
                        eprintln!("[companion] native-hud: module handle: {error}");
                        tx.send(None).ok();
                        return;
                    }
                };
                let class = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: hinstance.into(),
                    lpszClassName: w!("AutomaterLiteNativeHud"),
                    ..Default::default()
                };
                // Re-registration after a fallback+retry returns 0 with
                // ERROR_CLASS_ALREADY_EXISTS — safe to proceed either way.
                let _ = RegisterClassW(&class);
                // No WS_EX_TRANSPARENT: the widget is draggable, so it must
                // receive mouse messages. WS_EX_NOACTIVATE + the
                // WM_MOUSEACTIVATE handler keep focus on the paste target.
                let ex = WINDOW_EX_STYLE(
                    WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0 | WS_EX_TOPMOST.0,
                );
                let hwnd = match CreateWindowExW(
                    ex,
                    w!("AutomaterLiteNativeHud"),
                    w!("Automater Lite — Dictation"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinstance.into()),
                    None,
                ) {
                    Ok(h) => h,
                    Err(error) => {
                        eprintln!("[companion] native-hud: CreateWindowExW: {error}");
                        tx.send(None).ok();
                        return;
                    }
                };
                tx.send(Some(hwnd.0 as isize)).ok();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
        if spawned.is_err() {
            eprintln!("[companion] native-hud: window thread spawn failed");
            return None;
        }
        match rx.recv() {
            Ok(Some(hwnd_raw)) => Some(Self { hwnd_raw }),
            _ => None,
        }
    }

    pub(crate) fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }

    /// Show without activating and re-assert topmost. Never focuses.
    pub(crate) fn show_noactivate(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                self.hwnd(),
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub(crate) fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
    }

    /// Ask the pump thread to destroy the window and exit its loop.
    pub(crate) fn close(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Primary-monitor work area (physical px) + scale factor, straight from
/// Win32 — the native twin of `dictation_hud::place_bottom_center`, kept
/// all-physical so no logical/physical mixing bug can recur.
pub(crate) struct MonitorMetrics {
    pub work_area: RECT,
    pub scale: f64,
}

fn monitor_metrics(monitor: HMONITOR) -> Option<MonitorMetrics> {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err() {
            dpi_x = 96;
        }
        let scale = f64::from(dpi_x.max(1)) / 96.0;
        Some(MonitorMetrics {
            work_area: info.rcWork,
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
        })
    }
}

pub(crate) fn primary_monitor_metrics() -> Option<MonitorMetrics> {
    unsafe {
        monitor_metrics(MonitorFromPoint(
            POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        ))
    }
}

/// Metrics for the monitor nearest a point — a widget dragged to a secondary
/// monitor must be clamped/scaled against THAT monitor, not the primary
/// (clamping to primary snapped it back; live symptom on this machine's
/// saved `pos_x: 5226`).
pub(crate) fn nearest_monitor_metrics(x: i32, y: i32) -> Option<MonitorMetrics> {
    unsafe { monitor_metrics(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)) }
}
