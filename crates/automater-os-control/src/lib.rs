// SPDX-License-Identifier: Apache-2.0
//! Cross-platform `LocalDesktopTarget` for **Automater Wingsuit**.
//!
//! Provides fail-closed Private-mode [`FrameGuard`], cross-OS pixel-level
//! password blackout ([`blackout_rgba_rects`]), detached-display black-frame
//! detection ([`is_all_black_rgba`]), [`ReadinessReport`] diagnostics, secret
//! redaction, and the [`PlatformDriver`] seam for Windows, macOS, and Linux.

mod accessibility;
mod background;
pub mod driver;
#[cfg(any(windows, target_os = "linux", test))]
mod held;
#[cfg(target_os = "linux")]
mod linux_keys;
#[cfg(any(target_os = "linux", test))]
mod linux_tree;
#[cfg(any(target_os = "macos", test))]
mod mac_input;
#[cfg(any(target_os = "macos", test))]
mod mac_tree;
pub mod native_driver;
mod picked_app;
pub mod platforms;
pub mod privacy;
pub mod qa_deliver;
#[cfg(target_os = "linux")]
pub mod x11;
#[cfg(target_os = "linux")]
mod xwayland;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use wayland::{Wayland, WaylandMonitor, WaylandScreen};

pub use accessibility::{accessibility_on, turn_on_accessibility};
pub use background::BackgroundApp;
pub use picked_app::{count_as_app, APP_OUT_OF_REACH, MINI_IN_THE_WAY};
pub use driver::{
    encode_rgba_to_jpeg, LocalDesktopTarget, MockPlatformDriver, PlatformDriver, RawFrame, PICTURE_HELD,
};
#[cfg(target_os = "macos")]
pub use mac_input::escape_is_down;
#[cfg(target_os = "linux")]
pub use linux_keys::escape_is_down;
pub use native_driver::{
    decode_png_to_rgba, normalize_xdotool_chord, parse_linux_proc_starttime, probe_live_readiness,
    process_identity, read_linux_process_identity, NativePlatformDriver,
};
pub use platforms::{
    is_all_black_rgba, HostOs, PermissionReadiness, ReadinessReport, MAC_INPUT_NOT_ALLOWED,
};
pub use privacy::{blackout_rgba_rects, redact_secrets, FrameGuard, ProcessIdentity};

/// Whether this app may press things and read their names. Only a Mac has a permission for it,
/// and shows its own question about it the first time.
pub fn input_allowed() -> bool {
    #[cfg(target_os = "macos")]
    return mac_input::input_allowed();
    #[cfg(not(target_os = "macos"))]
    true
}

/// Focuses a native Win32 window without injecting synthetic left-Alt keystrokes.
///
/// `tao::Window::set_focus()` falls through to `force_window_active`, which synthesizes a
/// left-Alt press+release via `SendInput` whenever `SetForegroundWindow` is refused —
/// firing third-party bare-Alt push-to-talk hooks system-wide. Using `AttachThreadInput`
/// borrows foreground activation privilege with zero injected input.
///
/// Returns `true` on Windows when handled natively (callers must NOT fall back to `set_focus()`),
/// and `false` on non-Windows platforms where callers may invoke their normal window focus API.
pub fn focus_window_without_synthetic_alt(hwnd: isize) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
        };

        if hwnd == 0 {
            return true;
        }
        let target = HWND(hwnd as *mut core::ffi::c_void);
        let foreground = unsafe { GetForegroundWindow() };
        if foreground == target {
            return true;
        }

        let current_thread = unsafe { GetCurrentThreadId() };
        let foreground_thread = if foreground.0.is_null() {
            0
        } else {
            unsafe { GetWindowThreadProcessId(foreground, None) }
        };
        let target_thread = unsafe { GetWindowThreadProcessId(target, None) };
        let attached_foreground = foreground_thread != 0
            && foreground_thread != current_thread
            && unsafe { AttachThreadInput(current_thread, foreground_thread, true).as_bool() };
        let attached_target = target_thread != 0
            && target_thread != current_thread
            && target_thread != foreground_thread
            && unsafe { AttachThreadInput(current_thread, target_thread, true).as_bool() };

        let _ = unsafe { SetForegroundWindow(target) };

        if attached_target {
            let _ = unsafe { AttachThreadInput(current_thread, target_thread, false) };
        }
        if attached_foreground {
            let _ = unsafe { AttachThreadInput(current_thread, foreground_thread, false) };
        }
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd;
        false
    }
}

#[cfg(test)]
mod focus_tests {
    use super::focus_window_without_synthetic_alt;

    #[test]
    fn zero_hwnd_never_panics_and_reports_platform_handling() {
        assert_eq!(focus_window_without_synthetic_alt(0), cfg!(target_os = "windows"));
    }
}
