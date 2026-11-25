// SPDX-License-Identifier: MPL-2.0
//! Where a hotkey take's words go. Lite's rule for a shortcut take
//! (`capture_foreground_target`, `select_dictation_target` and
//! `validate_voice_paste_request` in Lite's `voice_listener.rs`): remember the
//! window in front at the press, paste there if it is usable, else into the
//! one in front at the end; refuse an empty or oversized transcript; the paste
//! itself re-checks that the window still has focus. Mini never pastes into
//! its own window. macOS and X11 require the same known target at both edges.

#[cfg(windows)]
use automater_dictation::native_paste;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{io::Write, process::{Command, Stdio}};

/// Lite's cap on a pasted transcript.
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

/// A window and the process that owns it, as Windows names them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Target {
    pub window: isize,
    pub process_id: u32,
}

/// A real window of another app.
fn usable(target: &Target) -> bool {
    target.window != 0 && target.process_id != 0 && target.process_id != std::process::id()
}

/// The press-time window if usable, else the one in front now.
#[cfg(any(windows, test))]
pub fn select(press: Option<Target>, now: impl FnOnce() -> Option<Target>) -> Option<Target> {
    press.filter(usable).or_else(|| now().filter(usable))
}

/// Pastes a hotkey take's transcript; true when it landed.
pub fn paste_take(press: Option<Target>, text: &str) -> bool {
    if text.trim().is_empty() || text.len() > MAX_TRANSCRIPT_BYTES {
        return false;
    }
    deliver(press, text)
}

#[cfg(windows)]
fn deliver(press: Option<Target>, text: &str) -> bool {
    let Some(target) = select(press, foreground) else {
        eprintln!("[mini] paste: no usable window to paste into");
        return false;
    };
    match native_paste::paste_text_in_process(target.window, text) {
        Ok(outcome) => outcome.pasted,
        Err(reason) => {
            eprintln!("[mini] paste: not pasted ({reason})");
            false
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write_clipboard(mut command: Command, text: &str) -> bool {
    let Ok(mut child) = command.stdin(Stdio::piped())
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false; };
    let sent = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    let completed = child.wait().is_ok_and(|status| status.success());
    sent && completed
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use core_foundation::{
        base::{CFHash, CFRelease, CFTypeRef, TCFType},
        string::{CFString, CFStringRef},
    };
    use core_graphics::{
        event::{CGEvent, CGEventFlags},
        event_source::{CGEventSource, CGEventSourceStateID},
    };
    use objc2_app_kit::NSWorkspace;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementCopyAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: *mut CFTypeRef) -> i32;
    }

    pub(super) fn foreground() -> Option<Target> {
        if !unsafe { AXIsProcessTrusted() } {
            return None;
        }
        let pid = NSWorkspace::sharedWorkspace().frontmostApplication()?.processIdentifier();
        if pid <= 0 || pid as u32 == std::process::id() {
            return None;
        }
        let app = unsafe { AXUIElementCreateApplication(pid) };
        if app.is_null() {
            return None;
        }
        let attribute = CFString::new("AXFocusedWindow");
        let mut window = std::ptr::null();
        let result = unsafe { AXUIElementCopyAttributeValue(app, attribute.as_concrete_TypeRef(), &mut window) };
        unsafe { CFRelease(app); }
        if result != 0 || window.is_null() {
            return None;
        }
        let identity = unsafe { CFHash(window) } as isize;
        unsafe { CFRelease(window); }
        Some(Target { window: identity, process_id: pid as u32 }).filter(usable)
    }

    pub(super) fn deliver(target: Target, text: &str) -> bool {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) else { return false; };
        // ANSI V key position. The Command flag invokes the app's Paste action.
        let Ok(down) = CGEvent::new_keyboard_event(source.clone(), 9, true) else { return false; };
        let Ok(up) = CGEvent::new_keyboard_event(source, 9, false) else { return false; };
        if foreground() != Some(target) || !write_clipboard(Command::new("/usr/bin/pbcopy"), text)
            || foreground() != Some(target)
        {
            return false;
        }
        for event in [down, up] {
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post_to_pid(target.process_id as i32);
        }
        true
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use super::*;

    fn number(args: &[&str]) -> Option<u32> {
        let output = Command::new("xdotool").args(args).stderr(Stdio::null()).output().ok()?;
        if !output.status.success() {
            return None;
        }
        std::str::from_utf8(&output.stdout).ok()?.trim().parse().ok()
    }

    pub(super) fn foreground() -> Option<Target> {
        // XWayland cannot identify a native Wayland editor's focused window.
        if std::env::var_os("DISPLAY").is_none()
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|name| name == "wayland")
        {
            return None;
        }
        let window = number(&["getactivewindow"])?;
        let process_id = number(&["getwindowpid", &window.to_string()])?;
        Some(Target { window: window as isize, process_id }).filter(usable)
    }

    pub(super) fn deliver(target: Target, text: &str) -> bool {
        let mut clipboard = Command::new("xclip");
        clipboard.args(["-selection", "clipboard", "-in"]);
        if foreground() != Some(target) || !write_clipboard(clipboard, text)
            || foreground() != Some(target)
        {
            return false;
        }
        Command::new("xdotool").args(["key", "--clearmodifiers", "ctrl+v"])
            .stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
    }
}

#[cfg(target_os = "macos")]
fn deliver(press: Option<Target>, text: &str) -> bool {
    press.filter(usable).is_some_and(|target| mac::deliver(target, text))
}

#[cfg(target_os = "linux")]
fn deliver(press: Option<Target>, text: &str) -> bool {
    press.filter(usable).is_some_and(|target| x11::deliver(target, text))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn deliver(_press: Option<Target>, _text: &str) -> bool {
    false
}

/// The window in front and its process: read in the hotkey handler, before
/// anything of Mini's can take focus.
#[cfg(windows)]
pub fn foreground() -> Option<Target> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    target_of(unsafe { GetForegroundWindow() }.0 as isize)
}

/// A window the key listener saw in front, with its process (looked up off
/// the hook thread; a window gone since then reads as process 0).
#[cfg(windows)]
pub fn target_of(window: isize) -> Option<Target> {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetWindowThreadProcessId};
    let mut process_id = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut process_id)) };
    Some(Target { window, process_id })
}

#[cfg(target_os = "macos")]
pub fn foreground() -> Option<Target> {
    mac::foreground()
}

#[cfg(target_os = "linux")]
pub fn foreground() -> Option<Target> {
    x11::foreground()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn foreground() -> Option<Target> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_press_window_wins_and_minis_own_window_never_takes_the_words() {
        let notepad = Target { window: 0x1234, process_id: 4_242 };
        let terminal = Target { window: 0x5678, process_id: 4_343 };
        let mini = Target { window: 0x9abc, process_id: std::process::id() };
        assert_eq!(select(Some(notepad), || Some(terminal)), Some(notepad));
        assert_eq!(select(Some(mini), || Some(terminal)), Some(terminal), "Mini's own window falls through");
        assert_eq!(select(Some(mini), || Some(mini)), None);
        assert_eq!(select(None, || Some(notepad)), Some(notepad));
        assert_eq!(select(Some(Target { window: 0, process_id: 4_242 }), || None), None);
        assert_eq!(select(Some(Target { window: 0x1234, process_id: 0 }), || None), None);
    }

    #[test]
    fn nothing_pastes_for_a_missing_platform_target_or_beyond_lites_limits() {
        let notepad = Some(Target { window: 0x1234, process_id: 4_242 });
        if !cfg!(windows) {
            assert!(!paste_take(None, "hello"));
        }
        assert!(!paste_take(notepad, "   "));
        assert!(!paste_take(notepad, &"a".repeat(MAX_TRANSCRIPT_BYTES + 1)));
    }
}
