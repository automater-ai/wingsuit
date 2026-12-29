// SPDX-License-Identifier: MPL-2.0
//! Where a hotkey take's words go. Lite's rule for a shortcut take
//! (`capture_foreground_target`, `select_dictation_target` and
//! `validate_voice_paste_request` in Lite's `voice_listener.rs`): remember the
//! window in front at the press, paste there if it is usable, else into the
//! one in front at the end; refuse an empty or oversized transcript; the paste
//! itself re-checks that the window still has focus. Mini never pastes into
//! its own window. macOS and X11 require the same known target at both edges.

use crate::settings::VoiceLens;
#[cfg(windows)]
use automater_dictation::native_paste;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Lite's cap on a pasted transcript.
pub const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;
/// Bound for reading clipboard text into spoken snippets.
#[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux", test)), allow(dead_code))]
const MAX_CLIPBOARD_READ_BYTES: usize = 4096;
/// Bound for Linux/macOS helper subprocesses (`xdotool`, `xclip`, `wl-copy`, `pbcopy`) so a
/// hung display server or clipboard daemon can never stall Mini's background threads.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const HELPER_TIMEOUT: Duration = Duration::from_millis(500);

/// Typed outcome returned by `mini_paste_take` so the UI only reports paste
/// success after native delivery is verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PasteOutcome {
    Pasted,
    Copied,
    Blocked,
    Failed,
}

/// Foreground observation distinguishing an external window from Mini itself
/// and from an unavailable/unusable foreground (lock screen, Wayland, desktop).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForegroundObservation {
    External(Target),
    SelfApp,
    Unavailable,
}

/// Passive context derived solely from the foreground process name (no screenshots).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveAppContext {
    pub process: String,
    pub label: String,
    pub suggested_lens: VoiceLens,
    pub quick_action: String,
    pub quick_prompt: String,
}

/// The name that people know an app by, else that of its program: "Mousepad" for `mousepad`.
pub fn app_label(process_name: &str) -> String {
    if let Some(known) = classify_app(process_name) {
        return known.label;
    }
    let name = process_name.trim();
    let end = name.len().saturating_sub(4);
    let name = if name.get(end..).is_some_and(|ending| ending.eq_ignore_ascii_case(".exe")) { &name[..end] } else { name };
    let mut letters = name.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

/// Pure classifier mapping a foreground process name to a lightweight app context.
pub fn classify_app(process_name: &str) -> Option<ActiveAppContext> {
    let trimmed = process_name.trim().to_ascii_lowercase();
    let proc_key = trimmed.strip_suffix(".exe").unwrap_or(&trimmed);
    if proc_key.is_empty() {
        return None;
    }
    let ctx = |label: &str, suggested_lens: VoiceLens, quick_action: &str, quick_prompt: &str| {
        Some(ActiveAppContext {
            process: proc_key.to_owned(),
            label: label.to_owned(),
            suggested_lens,
            quick_action: quick_action.to_owned(),
            quick_prompt: quick_prompt.to_owned(),
        })
    };
    match proc_key {
        "code" | "code - insiders" | "visual studio code" => ctx(
            "VS Code",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "cursor" => ctx(
            "Cursor",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "windsurf" => ctx(
            "Windsurf",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "zed" => ctx(
            "Zed",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "idea64" | "intellij idea" => ctx(
            "IntelliJ",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "devenv" => ctx(
            "Visual Studio",
            VoiceLens::Code,
            "Explain error",
            "Explain the error visible in this editor and suggest a fix",
        ),
        "slack" => ctx(
            "Slack",
            VoiceLens::Clean,
            "Draft reply",
            "Draft a concise reply to the latest message on screen",
        ),
        "discord" => ctx(
            "Discord",
            VoiceLens::Clean,
            "Draft reply",
            "Draft a concise reply to the latest message on screen",
        ),
        "ms-teams" | "teams" | "microsoft teams" => ctx(
            "Teams",
            VoiceLens::Clean,
            "Draft reply",
            "Draft a concise reply to the latest message on screen",
        ),
        "chrome" | "google chrome" | "msedge" | "microsoft edge" | "firefox" | "brave"
        | "brave browser" | "arc" => ctx(
            "Browser",
            VoiceLens::Bullets,
            "Summarize tab",
            "Summarize the key points of the page currently open",
        ),
        "windowsterminal" | "wt" | "windows terminal" | "powershell" | "pwsh" | "cmd"
        | "iterm2" | "terminal" | "alacritty" | "wezterm" | "wezterm-gui" => ctx(
            "Terminal",
            VoiceLens::Code,
            "Fix last error",
            "Read the latest terminal error and tell me how to fix it",
        ),
        "outlook" | "olk" | "microsoft outlook" | "thunderbird" | "mail" => ctx(
            "Mail",
            VoiceLens::Email,
            "Polish email",
            "Polish the email draft currently open on screen",
        ),
        "notion" | "obsidian" | "winword" | "microsoft word" => ctx(
            "Notes",
            VoiceLens::Bullets,
            "Clean notes",
            "Organize and clean up the notes currently open",
        ),
        _ => None,
    }
}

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

/// Public predicate: true when `target` is a real window owned by another process.
pub fn is_usable(target: &Target) -> bool {
    usable(target)
}

/// Revalidates that `target` is still a live, visible, non-minimized window
/// owned by the recorded non-Mini process before attempting refocus or paste.
pub fn is_target_live(target: Target) -> bool {
    if !usable(&target) {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
            },
        };
        let hwnd = HWND(target.window as *mut _);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool()
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pid != 0 && pid == target.process_id && pid != std::process::id()
        }
    }
    #[cfg(target_os = "linux")]
    {
        crate::presence::process_alive(target.process_id)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        true
    }
}

/// Whether it is still there, but as a button in the taskbar only. Just Windows tells.
pub fn is_minimized(target: Target) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsIconic};
        unsafe { IsIconic(HWND(target.window as *mut _)) }.as_bool() && target_of(target.window) == Some(target)
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        false
    }
}

/// False for what the system itself puts in front: the taskbar, the tray, Start, the desktop.
pub fn is_app_window(target: Target) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetClassNameW};
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(HWND(target.window as *mut _), &mut class) } as usize;
        // By name: File Explorer and the taskbar are one program, and some apps have the
        // taskbar's small frame. A shell window missing here only finds no such button.
        !matches!(
            String::from_utf16_lossy(&class[..length]).as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "XamlExplorerHostIslandWindow"
                | "MultitaskingViewFrame"
                | "ForegroundStaging"
                | "ControlCenterWindow"
                | "Windows.UI.Core.CoreWindow"
                | "Progman"
                | "WorkerW"
        )
    }
    #[cfg(target_os = "linux")]
    {
        // Here they are programs like any other. A name missing here is picked with "Change" only.
        !foreground_process_name(target).is_some_and(|name| {
            matches!(
                name.as_str(),
                "xfdesktop"
                    | "xfce4-panel"
                    | "gnome-shell"
                    | "plasmashell"
                    | "cinnamon"
                    | "nemo-desktop"
                    | "mate-panel"
                    | "lxqt-panel"
            )
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = target;
        true
    }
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
    let Some(target) = select(press, foreground).filter(|t| is_target_live(*t)) else {
        eprintln!("[mini] paste: no usable live window to paste into");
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
fn run_command_timeout(
    command: &mut Command,
    stdin_bytes: Option<&[u8]>,
    capture_stdout: bool,
    timeout: Duration,
) -> Option<Vec<u8>> {
    if stdin_bytes.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    if capture_stdout {
        command.stdout(Stdio::piped());
    } else {
        command.stdout(Stdio::null());
    }
    command.stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    if let Some(bytes) = stdin_bytes {
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        if stdin.write_all(bytes).is_err() {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        drop(stdin);
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = Vec::new();
                if capture_stdout {
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout
                            .by_ref()
                            .take((MAX_CLIPBOARD_READ_BYTES as u64) + 1)
                            .read_to_end(&mut out);
                    }
                }
                return Some(out);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg_attr(test, allow(dead_code))]
fn write_clipboard(mut command: Command, text: &str) -> bool {
    run_command_timeout(&mut command, Some(text.as_bytes()), false, HELPER_TIMEOUT).is_some()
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

    pub(super) fn observe_foreground() -> ForegroundObservation {
        let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return ForegroundObservation::Unavailable;
        };
        let pid = app.processIdentifier();
        if pid > 0 && pid as u32 == std::process::id() {
            return ForegroundObservation::SelfApp;
        }
        match foreground() {
            Some(target) => ForegroundObservation::External(target),
            None => ForegroundObservation::Unavailable,
        }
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
        let mut cmd = Command::new("xdotool");
        cmd.args(args);
        let stdout = run_command_timeout(&mut cmd, None, true, HELPER_TIMEOUT)?;
        std::str::from_utf8(&stdout).ok()?.trim().parse().ok()
    }

    fn is_x11_session() -> bool {
        std::env::var_os("DISPLAY").is_some()
            && !std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            && !std::env::var("XDG_SESSION_TYPE").is_ok_and(|name| name == "wayland")
    }

    pub(super) fn observe_foreground() -> ForegroundObservation {
        // XWayland cannot identify a native Wayland editor's focused window.
        if !is_x11_session() {
            return ForegroundObservation::Unavailable;
        }
        let Some(window) = number(&["getactivewindow"]) else {
            return ForegroundObservation::Unavailable;
        };
        let Some(process_id) = number(&["getwindowpid", &window.to_string()]) else {
            return ForegroundObservation::Unavailable;
        };
        if process_id == std::process::id() {
            return ForegroundObservation::SelfApp;
        }
        let target = Target { window: window as isize, process_id };
        if usable(&target) {
            ForegroundObservation::External(target)
        } else {
            ForegroundObservation::Unavailable
        }
    }

    pub(super) fn foreground() -> Option<Target> {
        match observe_foreground() {
            ForegroundObservation::External(target) => Some(target),
            _ => None,
        }
    }

    pub(super) fn deliver(target: Target, text: &str) -> bool {
        if !is_target_live(target) {
            return false;
        }
        let mut clipboard = Command::new("xclip");
        clipboard.args(["-selection", "clipboard", "-in"]);
        if foreground() != Some(target) || !write_clipboard(clipboard, text)
            || foreground() != Some(target)
        {
            return false;
        }
        let mut key = Command::new("xdotool");
        key.args(["key", "--clearmodifiers", "ctrl+v"]);
        run_command_timeout(&mut key, None, false, HELPER_TIMEOUT).is_some()
    }

    pub(super) fn activate_if_self_foreground(target: Target) -> bool {
        if !is_x11_session() || !is_target_live(target) {
            return false;
        }
        match observe_foreground() {
            ForegroundObservation::External(cur) if cur == target => return true,
            ForegroundObservation::SelfApp => {}
            _ => return false,
        }
        let mut cmd = Command::new("xdotool");
        cmd.args(["windowactivate", "--sync", &target.window.to_string()]);
        if run_command_timeout(&mut cmd, None, false, HELPER_TIMEOUT).is_none() {
            return false;
        }
        foreground() == Some(target)
    }
}

#[cfg(target_os = "macos")]
fn deliver(press: Option<Target>, text: &str) -> bool {
    press
        .filter(|t| is_target_live(*t))
        .is_some_and(|target| mac::deliver(target, text))
}

#[cfg(target_os = "linux")]
fn deliver(press: Option<Target>, text: &str) -> bool {
    press
        .filter(|t| is_target_live(*t))
        .is_some_and(|target| x11::deliver(target, text))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn deliver(_press: Option<Target>, _text: &str) -> bool {
    false
}

/// Observes the current foreground window, distinguishing external apps, Mini
/// itself, and unavailable/unusable windows.
pub fn observe_foreground() -> ForegroundObservation {
    #[cfg(windows)]
    {
        match foreground() {
            Some(target) if target.process_id == std::process::id() => ForegroundObservation::SelfApp,
            Some(target) if usable(&target) => ForegroundObservation::External(target),
            _ => ForegroundObservation::Unavailable,
        }
    }
    #[cfg(target_os = "macos")]
    {
        mac::observe_foreground()
    }
    #[cfg(target_os = "linux")]
    {
        x11::observe_foreground()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        ForegroundObservation::Unavailable
    }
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

/// Returns the lowercase process name/stem owning `target`, or `None` for Mini itself.
pub fn foreground_process_name(target: Target) -> Option<String> {
    if !usable(&target) {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::Path;
        use windows::{
            core::PWSTR,
            Win32::{
                Foundation::CloseHandle,
                System::Threading::{
                    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                    PROCESS_QUERY_LIMITED_INFORMATION,
                },
            },
        };
        // SAFETY: `handle` is closed before returning; `buf` is sized by `size`.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, target.process_id).ok()?;
            let mut buf = [0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if !ok || size == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            let stem = Path::new(full.trim()).file_stem()?.to_string_lossy().to_ascii_lowercase();
            (!stem.is_empty()).then_some(stem)
        }
    }
    #[cfg(target_os = "macos")]
    {
        let app = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication()?;
        if app.processIdentifier() != target.process_id as i32 {
            return None;
        }
        let name = app.localizedName()?.to_string().trim().to_ascii_lowercase();
        (!name.is_empty()).then_some(name)
    }
    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string(format!("/proc/{}/comm", target.process_id)).ok()?;
        let name = comm.trim().to_ascii_lowercase();
        (!name.is_empty()).then_some(name)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(test)]
pub(crate) mod mock_clipboard {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    pub struct State {
        pub content: Option<String>,
        pub fail_writes: bool,
        pub write_count: usize,
        pub read_count: usize,
    }

    pub static CLIPBOARD: Mutex<State> = Mutex::new(State {
        content: None,
        fail_writes: false,
        write_count: 0,
        read_count: 0,
    });
    pub static SERIAL: Mutex<()> = Mutex::new(());

    pub fn lock_state() -> MutexGuard<'static, State> {
        CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` with an isolated in-memory mock clipboard so unit tests NEVER
    /// touch the developer's real OS clipboard.
    pub fn with<R>(
        initial: Option<&str>,
        fail_writes: bool,
        f: impl FnOnce() -> R,
    ) -> (R, Option<String>, usize, usize) {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut st = lock_state();
            st.content = initial.map(ToOwned::to_owned);
            st.fail_writes = fail_writes;
            st.write_count = 0;
            st.read_count = 0;
        }
        let result = f();
        let (final_content, writes, reads) = {
            let mut st = lock_state();
            let out = (st.content.clone(), st.write_count, st.read_count);
            st.content = None;
            st.fail_writes = false;
            st.write_count = 0;
            st.read_count = 0;
            out
        };
        (result, final_content, writes, reads)
    }
}

/// Copies `text` to the OS clipboard without touching window focus.
/// Under `#[cfg(test)]`, writes strictly to an in-memory mock clipboard so
/// `cargo test` never touches the host OS clipboard.
pub fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(test)]
    {
        let mut st = mock_clipboard::lock_state();
        st.write_count += 1;
        if st.fail_writes {
            return false;
        }
        st.content = Some(text.to_owned());
        true
    }
    #[cfg(all(not(test), windows))]
    {
        use windows::Win32::{
            Foundation::{GlobalFree, HANDLE},
            System::{
                DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
                Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
                Ole::CF_UNICODETEXT,
            },
        };
        struct ClipboardGuard;
        impl Drop for ClipboardGuard {
            fn drop(&mut self) {
                let _ = unsafe { CloseClipboard() };
            }
        }
        // Prepare and populate the HGLOBAL buffer COMPLETELY BEFORE opening or
        // emptying the clipboard so allocation/lock failures never destroy
        // existing clipboard contents.
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let bytes = utf16.len() * 2;
        // SAFETY: Standard Win32 UTF-16 clipboard transaction with RAII close and HGLOBAL ownership cleanup.
        unsafe {
            let Ok(global) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                return false;
            };
            let dest = GlobalLock(global);
            if dest.is_null() {
                let _ = GlobalFree(Some(global));
                return false;
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), dest.cast::<u16>(), utf16.len());
            let _ = GlobalUnlock(global);

            let mut opened = false;
            for _ in 0..6 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            if !opened {
                let _ = GlobalFree(Some(global));
                return false;
            }
            let _guard = ClipboardGuard;
            if EmptyClipboard().is_err() {
                let _ = GlobalFree(Some(global));
                return false;
            }
            if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))).is_err() {
                let _ = GlobalFree(Some(global));
                return false;
            }
            // Ownership of `global` now belongs to Windows; do NOT call GlobalFree.
            true
        }
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        write_clipboard(Command::new("/usr/bin/pbcopy"), text)
    }
    #[cfg(all(not(test), target_os = "linux"))]
    {
        let mut xclip = Command::new("xclip");
        xclip.args(["-selection", "clipboard", "-in"]);
        if write_clipboard(xclip, text) {
            return true;
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            && write_clipboard(Command::new("wl-copy"), text)
        {
            return true;
        }
        let mut xsel = Command::new("xsel");
        xsel.args(["--clipboard", "--input"]);
        write_clipboard(xsel, text)
    }
    #[cfg(all(not(test), not(any(windows, target_os = "macos", target_os = "linux"))))]
    {
        let _ = text;
        false
    }
}

/// Reads plain text from the OS clipboard (bounded to 4 KiB) for `{{clipboard}}`
/// spoken snippets. Never called unless an active snippet references `{{clipboard}}`.
pub fn read_clipboard() -> Option<String> {
    #[cfg(test)]
    {
        let mut st = mock_clipboard::lock_state();
        st.read_count += 1;
        st.content
            .as_deref()
            .map(|text| truncate_utf8(text, MAX_CLIPBOARD_READ_BYTES))
    }
    #[cfg(all(not(test), windows))]
    {
        use windows::Win32::{
            Foundation::HGLOBAL,
            System::{
                DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
                Memory::{GlobalLock, GlobalSize, GlobalUnlock},
                Ole::CF_UNICODETEXT,
            },
        };
        struct ClipboardGuard;
        impl Drop for ClipboardGuard {
            fn drop(&mut self) {
                let _ = unsafe { CloseClipboard() };
            }
        }
        unsafe {
            let mut opened = false;
            for _ in 0..4 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if !opened {
                return None;
            }
            let _guard = ClipboardGuard;
            GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|handle| {
                let hglobal = HGLOBAL(handle.0);
                let alloc_units = GlobalSize(hglobal) / 2;
                if alloc_units == 0 {
                    return None;
                }
                let ptr = GlobalLock(hglobal).cast::<u16>();
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0usize;
                let max_units = alloc_units.min(MAX_CLIPBOARD_READ_BYTES);
                while len < max_units && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hglobal);
                Some(truncate_utf8(&text, MAX_CLIPBOARD_READ_BYTES))
            })
        }
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let mut cmd = Command::new("/usr/bin/pbpaste");
        let stdout = run_command_timeout(&mut cmd, None, true, HELPER_TIMEOUT)?;
        let text = String::from_utf8(stdout).ok()?;
        Some(truncate_utf8(&text, MAX_CLIPBOARD_READ_BYTES))
    }
    #[cfg(all(not(test), target_os = "linux"))]
    {
        let try_cmd = |program: &str, args: &[&str]| -> Option<String> {
            let mut cmd = Command::new(program);
            cmd.args(args);
            let stdout = run_command_timeout(&mut cmd, None, true, HELPER_TIMEOUT)?;
            let text = String::from_utf8(stdout).ok()?;
            Some(truncate_utf8(&text, MAX_CLIPBOARD_READ_BYTES))
        };
        try_cmd("xclip", &["-selection", "clipboard", "-out"]).or_else(|| {
            if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                try_cmd("wl-paste", &["--no-newline"])
            } else {
                try_cmd("xsel", &["--clipboard", "--output"])
            }
        })
    }
    #[cfg(all(not(test), not(any(windows, target_os = "macos", target_os = "linux"))))]
    {
        None
    }
}

#[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux", test)), allow(dead_code))]
fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Attempts verified paste into `target` (refocusing if Mini is foreground),
/// falling back cleanly to clipboard copy with an honest [`PasteOutcome`].
pub fn paste_or_copy(target: Option<Target>, text: &str) -> PasteOutcome {
    if text.trim().is_empty() || text.len() > MAX_TRANSCRIPT_BYTES {
        return PasteOutcome::Blocked;
    }
    if let Some(dest) = target.filter(|t| is_target_live(*t)) {
        if paste_with_refocus_from_self(Some(dest), text) {
            return PasteOutcome::Pasted;
        }
    }
    if copy_to_clipboard(text) {
        PasteOutcome::Copied
    } else {
        PasteOutcome::Failed
    }
}

/// Transfers focus back to `target` ONLY when Mini itself currently owns the
/// foreground window (e.g., the user clicked Mini's pill mic or paste action),
/// then pastes `text` through [`paste_take`]. Returns `false` if refocus fails
/// or is unsupported (e.g. macOS refocus from Mini).
pub fn paste_with_refocus_from_self(target: Option<Target>, text: &str) -> bool {
    if text.trim().is_empty() || text.len() > MAX_TRANSCRIPT_BYTES {
        return false;
    }
    let Some(dest) = target.filter(|t| is_target_live(*t)) else {
        return false;
    };
    if !refocus_if_self_foreground(dest) {
        return false;
    }
    paste_take(Some(dest), text)
}

/// Returns `true` iff `target` is live and confirmed foreground after refocusing
/// from Mini (or was already foreground). On macOS, Mini cannot reliably refocus
/// another app window, so returns `true` ONLY if `target` is already foreground.
pub fn refocus_if_self_foreground(target: Target) -> bool {
    if !is_target_live(target) {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow},
        };
        if let Some(fg) = target_of(unsafe { GetForegroundWindow() }.0 as isize) {
            if fg == target {
                return true;
            }
            if fg.process_id == std::process::id() {
                let _ = unsafe { SetForegroundWindow(HWND(target.window as *mut _)) };
                std::thread::sleep(std::time::Duration::from_millis(50));
                return foreground() == Some(target);
            }
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        x11::activate_if_self_foreground(target)
    }
    #[cfg(target_os = "macos")]
    {
        foreground() == Some(target)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = target;
        false
    }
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

    #[test]
    fn classify_app_recognizes_editors_chat_browsers_terminals_mail_and_notes() {
        let code = classify_app("Code.exe").expect("code");
        assert_eq!(code.process, "code");
        assert_eq!(code.label, "VS Code");
        assert_eq!(code.suggested_lens, VoiceLens::Code);
        assert_eq!(code.quick_action, "Explain error");

        let cursor = classify_app("cursor").expect("cursor");
        assert_eq!(cursor.suggested_lens, VoiceLens::Code);

        let slack = classify_app("Slack").expect("slack");
        assert_eq!(slack.label, "Slack");
        assert_eq!(slack.suggested_lens, VoiceLens::Clean);
        assert_eq!(slack.quick_action, "Draft reply");

        let browser = classify_app("msedge.exe").expect("edge");
        assert_eq!(browser.label, "Browser");
        assert_eq!(browser.suggested_lens, VoiceLens::Bullets);
        assert_eq!(browser.quick_action, "Summarize tab");

        let term = classify_app("WindowsTerminal.exe").expect("wt");
        assert_eq!(term.label, "Terminal");
        assert_eq!(term.suggested_lens, VoiceLens::Code);
        assert_eq!(term.quick_action, "Fix last error");

        let mail = classify_app("olk").expect("outlook");
        assert_eq!(mail.label, "Mail");
        assert_eq!(mail.suggested_lens, VoiceLens::Email);
        assert_eq!(mail.quick_action, "Polish email");

        let notes = classify_app("Obsidian").expect("obsidian");
        assert_eq!(notes.label, "Notes");
        assert_eq!(notes.suggested_lens, VoiceLens::Bullets);
        assert_eq!(notes.quick_action, "Clean notes");

        assert_eq!(classify_app("unknown-game.exe"), None);
        let labels = ["msedge.exe", "Notepad.EXE", "mousepad", ".exe", ""].map(app_label);
        assert_eq!(labels, ["Browser", "Notepad", "Mousepad", "", ""]);
        assert_eq!(classify_app("   "), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn foreground_process_name_ignores_mini_itself() {
        let self_target = Target { window: 1, process_id: std::process::id() };
        assert_eq!(foreground_process_name(self_target), None);
    }

    #[test]
    fn paste_or_copy_returns_typed_outcomes_and_uses_mock_clipboard_in_tests() {
        let ((blocked_empty, blocked_big, copied, failed), final_clip, writes, _) =
            mock_clipboard::with(None, false, || {
                let empty = paste_or_copy(None, "   ");
                let big = paste_or_copy(None, &"x".repeat(MAX_TRANSCRIPT_BYTES + 1));
                let copied = paste_or_copy(None, "hello world");
                mock_clipboard::lock_state().fail_writes = true;
                let failed = paste_or_copy(None, "cannot copy");
                (empty, big, copied, failed)
            });
        assert_eq!(blocked_empty, PasteOutcome::Blocked);
        assert_eq!(blocked_big, PasteOutcome::Blocked);
        assert_eq!(copied, PasteOutcome::Copied);
        assert_eq!(failed, PasteOutcome::Failed);
        assert_eq!(final_clip.as_deref(), Some("hello world"));
        assert_eq!(writes, 2);
        assert_eq!(serde_json::to_value(PasteOutcome::Pasted).unwrap(), "pasted");
        assert_eq!(serde_json::to_value(PasteOutcome::Copied).unwrap(), "copied");
        assert_eq!(serde_json::to_value(PasteOutcome::Blocked).unwrap(), "blocked");
        assert_eq!(serde_json::to_value(PasteOutcome::Failed).unwrap(), "failed");
    }

    #[test]
    fn is_target_live_rejects_self_zero_and_dead_pid() {
        assert!(!is_target_live(Target { window: 0, process_id: 1 }));
        assert!(!is_target_live(Target { window: 1, process_id: 0 }));
        assert!(!is_target_live(Target { window: 1, process_id: std::process::id() }));
        #[cfg(any(windows, target_os = "linux"))]
        assert!(!is_target_live(Target { window: 1, process_id: 4_294_967_294 }));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_helper_timeout_kills_stalled_subprocess() {
        let started = Instant::now();
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let res = run_command_timeout(&mut cmd, None, false, Duration::from_millis(80));
        assert!(res.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "timeout must abort stalled helper promptly"
        );
    }
}
