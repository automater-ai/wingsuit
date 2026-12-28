// SPDX-License-Identifier: Apache-2.0
//! In-process Windows paste for the native dictation pipeline.
//!
//! Replaces the per-paste PowerShell spawn (~200-400ms felt lag) with direct
//! Win32 calls: focus re-check → clipboard save → set transcript → SendInput
//! Ctrl+V → sequence-number-guarded restore (Handy's `paste_tx` trick: if the
//! clipboard sequence advanced beyond our own write, the user copied something
//! mid-dictation and we must NOT clobber it). Text-only save/restore — same
//! scope as the PowerShell script. Any failure falls back to the PS path.

#[derive(Debug, Clone, Copy)]
pub struct NativePasteOutcome {
    pub pasted: bool,
    pub clipboard_restored: bool,
    pub clipboard_restore_skipped: bool,
}

/// WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOPMOST —
/// the native dictation HUD's `CreateWindowExW` mask.
const DICTATION_HUD_EXSTYLE: u32 = 0x0808_0088;

/// True when `hwnd` is Lite's own non-activating dictation HUD, not an
/// observed target window. Computer-control paste must never use that hwnd.
pub fn looks_like_dictation_hud(ex_style: u32, owned_by_self: bool) -> bool {
    owned_by_self && (ex_style & DICTATION_HUD_EXSTYLE) == DICTATION_HUD_EXSTYLE
}

/// Focus contract for computer-control paste: foreground must match the
/// observation's `native_identity` (hwnd + pid), never the dictation HUD.
pub fn assert_observation_paste_focus(
    target_hwnd: isize,
    target_process_id: u32,
    foreground_hwnd: isize,
    foreground_process_id: u32,
    hud_hwnd: Option<isize>,
) -> Result<(), String> {
    if target_hwnd == 0 {
        return Err("paste target hwnd is null".to_string());
    }
    if hud_hwnd == Some(target_hwnd) {
        return Err("paste target is the dictation HUD".to_string());
    }
    if hud_hwnd.is_some_and(|hwnd| hwnd == foreground_hwnd) {
        return Err("focus_changed".to_string());
    }
    if foreground_hwnd != target_hwnd {
        return Err("focus_changed".to_string());
    }
    if foreground_process_id != target_process_id {
        return Err("window handle now belongs to a different process".to_string());
    }
    Ok(())
}

#[cfg(windows)]
pub fn paste_text_in_process(
    target_hwnd: isize,
    text: &str,
) -> Result<NativePasteOutcome, String> {
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_V,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    unsafe {
        // The focused window must still be the one dictation started in.
        if GetForegroundWindow() != HWND(target_hwnd as *mut _) {
            return Err("focus_changed".to_string());
        }

        let open = |attempts: u32| -> Result<(), String> {
            for _ in 0..attempts {
                if OpenClipboard(None).is_ok() {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err("clipboard_busy".to_string())
        };

        // Save prior text (if any) and publish the transcript.
        open(6)?;
        let saved_text: Option<Vec<u16>> = GetClipboardData(CF_UNICODETEXT.0 as u32)
            .ok()
            .and_then(|handle| read_global_utf16(handle));
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return Err("clipboard_empty_failed".to_string());
        }
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let bytes = utf16.len() * 2;
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|error| format!("clipboard_alloc_failed: {error}"))?;
        let dest = GlobalLock(global);
        if dest.is_null() {
            let _ = CloseClipboard();
            return Err("clipboard_lock_failed".to_string());
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), dest as *mut u16, utf16.len());
        let _ = GlobalUnlock(global);
        if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0))).is_err() {
            let _ = CloseClipboard();
            return Err("clipboard_set_failed".to_string());
        }
        let _ = CloseClipboard();
        let seq_after_set = GetClipboardSequenceNumber();

        // Ctrl down → V down → V up → Ctrl up. Modifier held across the tap so
        // apps that sample modifier state asynchronously see the chord.
        let key = |vk, flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let inputs = [
            key(VK_CONTROL, Default::default()),
            key(VK_V, Default::default()),
            key(VK_V, KEYEVENTF_KEYUP),
            key(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        if SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32 {
            return Err("send_input_failed".to_string());
        }

        // Give the target time to read the clipboard before restoring.
        std::thread::sleep(std::time::Duration::from_millis(120));

        // Sequence-number guard: restore ONLY if nobody wrote since our set.
        if GetClipboardSequenceNumber() != seq_after_set {
            return Ok(NativePasteOutcome {
                pasted: true,
                clipboard_restored: false,
                clipboard_restore_skipped: true,
            });
        }
        let restored = open(6).is_ok() && {
            let ok = EmptyClipboard().is_ok()
                && match &saved_text {
                    Some(saved) => write_clipboard_utf16(saved).is_ok(),
                    // Nothing was on the clipboard before: leave it empty so the
                    // transcript isn't left behind.
                    None => true,
                };
            let _ = CloseClipboard();
            ok
        };
        Ok(NativePasteOutcome {
            pasted: true,
            clipboard_restored: restored && saved_text.is_some(),
            clipboard_restore_skipped: !restored,
        })
    }
}

/// Computer-control paste: re-assert the observation's native identity
/// (hwnd + pid) and refuse the dictation HUD before the clipboard chord.
#[cfg(windows)]
pub fn paste_text_for_observation(
    target_hwnd: isize,
    target_process_id: u32,
    text: &str,
) -> Result<NativePasteOutcome, String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongW, GetWindowThreadProcessId, GWL_EXSTYLE,
    };

    unsafe {
        let target = HWND(target_hwnd as *mut _);
        let foreground = GetForegroundWindow();
        let mut foreground_pid = 0u32;
        GetWindowThreadProcessId(foreground, Some(&mut foreground_pid));
        let mut live_target_pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut live_target_pid));
        let self_pid = std::process::id();
        let target_ex = GetWindowLongW(target, GWL_EXSTYLE) as u32;
        if looks_like_dictation_hud(target_ex, live_target_pid == self_pid) {
            return Err("paste target is the dictation HUD".to_string());
        }
        let foreground_ex = GetWindowLongW(foreground, GWL_EXSTYLE) as u32;
        let hud_hwnd = looks_like_dictation_hud(foreground_ex, foreground_pid == self_pid)
            .then_some(foreground.0 as isize);
        assert_observation_paste_focus(
            target_hwnd,
            target_process_id,
            foreground.0 as isize,
            foreground_pid,
            hud_hwnd,
        )?;
    }
    paste_text_in_process(target_hwnd, text)
}

/// Type text directly into the focused control via KEYEVENTF_UNICODE — the
/// live-dictation streaming injector. No clipboard involvement (streaming
/// chunks arrive ~3x/sec; clipboard churn at that rate would be hostile).
/// Focus-validated against the dictation target like the paste path.
#[cfg(windows)]
pub fn type_text_in_process(target_hwnd: isize, text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    if text.is_empty() {
        return Ok(());
    }
    unsafe {
        if GetForegroundWindow() != HWND(target_hwnd as *mut _) {
            return Err("focus_changed".to_string());
        }
        let unit = |scan: u16, flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let mut inputs: Vec<INPUT> = Vec::with_capacity(128);
        for code_unit in text.encode_utf16() {
            inputs.push(unit(code_unit, KEYEVENTF_UNICODE));
            inputs.push(unit(code_unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            if inputs.len() >= 128 {
                if SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32 {
                    return Err("send_input_failed".to_string());
                }
                inputs.clear();
            }
        }
        if !inputs.is_empty()
            && SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32
        {
            return Err("send_input_failed".to_string());
        }
    }
    Ok(())
}

/// Delete the live-streamed run before pasting the final decode (and, later,
/// before pasting a formatting-optimized replacement): `count` backspace
/// presses. Focus-validated; refuses rather than deleting in the wrong window.
#[cfg(windows)]
pub fn send_backspaces_in_process(target_hwnd: isize, count: usize) -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_BACK,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    if count == 0 {
        return Ok(());
    }
    unsafe {
        if GetForegroundWindow() != HWND(target_hwnd as *mut _) {
            return Err("focus_changed".to_string());
        }
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_BACK,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let mut inputs: Vec<INPUT> = Vec::with_capacity(128);
        for _ in 0..count {
            inputs.push(key(Default::default()));
            inputs.push(key(KEYEVENTF_KEYUP));
            if inputs.len() >= 128 {
                if SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32 {
                    return Err("send_input_failed".to_string());
                }
                inputs.clear();
            }
        }
        if !inputs.is_empty()
            && SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32
        {
            return Err("send_input_failed".to_string());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn type_text_in_process(_target_hwnd: isize, _text: &str) -> Result<(), String> {
    Err("unsupported_platform".to_string())
}

#[cfg(not(windows))]
pub fn send_backspaces_in_process(_target_hwnd: isize, _count: usize) -> Result<(), String> {
    Err("unsupported_platform".to_string())
}

#[cfg(windows)]
unsafe fn read_global_utf16(handle: windows::Win32::Foundation::HANDLE) -> Option<Vec<u16>> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    let global = HGLOBAL(handle.0);
    let ptr = GlobalLock(global) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // Bounded scan: clipboard text is NUL-terminated; cap at 4 MB of UTF-16.
    while len < 2 * 1024 * 1024 && *ptr.add(len) != 0 {
        len += 1;
    }
    let data = std::slice::from_raw_parts(ptr, len).to_vec();
    let _ = GlobalUnlock(global);
    Some(data)
}

#[cfg(windows)]
unsafe fn write_clipboard_utf16(saved: &[u16]) -> Result<(), String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::SetClipboardData;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let bytes = (saved.len() + 1) * 2;
    let global = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|error| format!("alloc: {error}"))?;
    let dest = GlobalLock(global) as *mut u16;
    if dest.is_null() {
        return Err("lock".to_string());
    }
    std::ptr::copy_nonoverlapping(saved.as_ptr(), dest, saved.len());
    *dest.add(saved.len()) = 0;
    let _ = GlobalUnlock(global);
    SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(global.0)))
        .map_err(|error| format!("set: {error}"))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn paste_text_in_process(
    _target_hwnd: isize,
    _text: &str,
) -> Result<NativePasteOutcome, String> {
    Err("unsupported_platform".to_string())
}

#[cfg(not(windows))]
pub fn paste_text_for_observation(
    _target_hwnd: isize,
    _target_process_id: u32,
    _text: &str,
) -> Result<NativePasteOutcome, String> {
    Err("unsupported_platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_focus_requires_identity_and_refuses_the_dictation_hud() {
        let target = 0x1234_isize;
        let hud = 0xBEEF_isize;
        assert!(assert_observation_paste_focus(target, 50, target, 50, None).is_ok());
        assert_eq!(
            assert_observation_paste_focus(hud, 50, hud, 50, Some(hud)).unwrap_err(),
            "paste target is the dictation HUD"
        );
        assert_eq!(
            assert_observation_paste_focus(target, 50, hud, 50, Some(hud)).unwrap_err(),
            "focus_changed"
        );
        assert_eq!(
            assert_observation_paste_focus(target, 50, 0x9999, 50, None).unwrap_err(),
            "focus_changed"
        );
        assert_eq!(
            assert_observation_paste_focus(target, 50, target, 51, None).unwrap_err(),
            "window handle now belongs to a different process"
        );
        assert_eq!(
            assert_observation_paste_focus(0, 50, 0, 50, None).unwrap_err(),
            "paste target hwnd is null"
        );
    }

    #[test]
    fn dictation_hud_exstyle_is_refused_only_for_our_process() {
        assert!(looks_like_dictation_hud(DICTATION_HUD_EXSTYLE, true));
        assert!(!looks_like_dictation_hud(DICTATION_HUD_EXSTYLE, false));
        assert!(!looks_like_dictation_hud(0, true));
        assert!(!looks_like_dictation_hud(0x0000_0080, true));
    }
}
