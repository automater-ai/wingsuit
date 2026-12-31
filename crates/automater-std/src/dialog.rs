//! First-party native blocking dialogs replacing `tauri-plugin-dialog`.
//!
//! - **Windows**: `MessageBoxW` (`user32.dll`) and `SHBrowseForFolderW` +
//!   `SHGetPathFromIDListW` + `ILFree` (`shell32.dll`).
//! - **macOS**: `/usr/bin/osascript` passing user strings exclusively via `argv`
//!   (`on run argv`), eliminating any possibility of AppleScript injection.
//! - **Linux**: `zenity` via direct `Command::args` (`--no-markup`), falling back
//!   to `kdialog` when `zenity` is not installed.

use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageLevel {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageButtons {
    Ok,
    YesNo,
}

/// Display a native modal message dialog and block until the user responds.
///
/// Returns `true` when the user confirms (`OK` or `Yes`) and `false` when the
/// user declines (`No` / cancel / close) or no native dialog backend is available.
pub fn blocking_message(
    title: &str,
    message: &str,
    level: MessageLevel,
    buttons: MessageButtons,
) -> bool {
    #[cfg(windows)]
    {
        windows_impl::message_box(title, message, level, buttons)
    }

    #[cfg(target_os = "macos")]
    {
        macos_impl::message_dialog(title, message, level, buttons)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_impl::message_dialog(title, message, level, buttons)
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = (title, message, level, buttons);
        false
    }
}

/// Display a native modal folder-selection dialog and return the chosen directory,
/// or `None` if canceled.
pub fn blocking_pick_folder(title: Option<&str>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_impl::pick_folder(title)
    }

    #[cfg(target_os = "macos")]
    {
        macos_impl::pick_folder(title)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_impl::pick_folder(title)
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = title;
        None
    }
}

// ---------------------------------------------------------------------------
// Windows (`MessageBoxW` + `SHBrowseForFolderW`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use core::ffi::c_void;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Shell::{BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDOK, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK,
        MB_SETFOREGROUND, MB_YESNO,
    };

    #[repr(C)]
    struct BROWSEINFOW {
        hwnd_owner: *mut c_void,
        pidl_root: *mut c_void,
        psz_display_name: *mut u16,
        lpsz_title: *const u16,
        ul_flags: u32,
        lpfn: Option<unsafe extern "system" fn(*mut c_void, u32, isize, isize) -> i32>,
        l_param: isize,
        i_image: i32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHBrowseForFolderW(lpbi: *const BROWSEINFOW) -> *mut c_void;
        fn SHGetPathFromIDListW(pidl: *const c_void, pszpath: *mut u16) -> i32;
        fn ILFree(pidl: *const c_void);
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *const c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    const COINIT_APARTMENTTHREADED: u32 = 0x2;

    fn to_wide_clean(s: &str) -> Vec<u16> {
        s.encode_utf16()
            .map(|u| if u == 0 { u16::from(b' ') } else { u })
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn message_box(
        title: &str,
        message: &str,
        level: MessageLevel,
        buttons: MessageButtons,
    ) -> bool {
        let title_w = to_wide_clean(title);
        let msg_w = to_wide_clean(message);
        let icon_flag = match level {
            MessageLevel::Info => MB_ICONINFORMATION,
            MessageLevel::Warning => MB_ICONWARNING,
            MessageLevel::Error => MB_ICONERROR,
        };
        let btn_flag = match buttons {
            MessageButtons::Ok => MB_OK,
            MessageButtons::YesNo => MB_YESNO,
        };
        let rc = unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                msg_w.as_ptr(),
                title_w.as_ptr(),
                btn_flag | icon_flag | MB_SETFOREGROUND,
            )
        };
        match buttons {
            MessageButtons::Ok => rc == IDOK || rc != 0,
            MessageButtons::YesNo => rc == IDYES,
        }
    }

    pub(super) fn pick_folder(title: Option<&str>) -> Option<PathBuf> {
        // `BIF_NEWDIALOGSTYLE` requires STA COM initialization on the calling thread.
        let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED) };
        let should_uninit = hr == 0 || hr == 1; // S_OK or S_FALSE
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _com_guard = ComGuard(should_uninit);

        let title_w = to_wide_clean(title.unwrap_or("Select Folder"));
        let mut display_name = [0u16; 260];
        let flags = if should_uninit {
            BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE
        } else {
            BIF_RETURNONLYFSDIRS
        };

        let bi = BROWSEINFOW {
            hwnd_owner: std::ptr::null_mut(),
            pidl_root: std::ptr::null_mut(),
            psz_display_name: display_name.as_mut_ptr(),
            lpsz_title: title_w.as_ptr(),
            ul_flags: flags,
            lpfn: None,
            l_param: 0,
            i_image: 0,
        };

        let pidl = unsafe { SHBrowseForFolderW(&bi) };
        if pidl.is_null() {
            return None;
        }

        let mut path_buf = [0u16; 1024];
        let ok = unsafe { SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr()) };
        unsafe {
            ILFree(pidl);
        }
        if ok == 0 {
            return None;
        }
        let len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&path_buf[..len])))
    }
}

// ---------------------------------------------------------------------------
// macOS (`/usr/bin/osascript` with `on run argv`)
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", test))]
fn build_osascript_message_args<'a>(
    title: &'a str,
    message: &'a str,
    level: MessageLevel,
    buttons: MessageButtons,
) -> (String, [&'a str; 3]) {
    let icon = match level {
        MessageLevel::Info => "note",
        MessageLevel::Warning => "caution",
        MessageLevel::Error => "stop",
    };
    let script = match buttons {
        MessageButtons::Ok => format!(
            "on run argv\nset dlgTitle to item 1 of argv\nset dlgMsg to item 2 of argv\ntell current application\nactivate\ndisplay dialog dlgMsg with title dlgTitle buttons {{\"OK\"}} default button \"OK\" with icon {icon}\nend tell\nend run"
        ),
        MessageButtons::YesNo => format!(
            "on run argv\nset dlgTitle to item 1 of argv\nset dlgMsg to item 2 of argv\ntell current application\nactivate\nset dlgResult to button returned of (display dialog dlgMsg with title dlgTitle buttons {{\"No\", \"Yes\"}} default button \"Yes\" cancel button \"No\" with icon {icon})\nend tell\nreturn dlgResult\nend run"
        ),
    };
    (script, ["--", title, message])
}

#[cfg(any(target_os = "macos", test))]
fn build_osascript_folder_args(title: Option<&str>) -> (&'static str, [&str; 2]) {
    let script = "on run argv\nset promptText to item 1 of argv\ntell current application\nactivate\nset chosenFolder to POSIX path of (choose folder with prompt promptText)\nend tell\nreturn chosenFolder\nend run";
    (script, ["--", title.unwrap_or("Select Folder")])
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use super::*;

    pub(super) fn message_dialog(
        title: &str,
        message: &str,
        level: MessageLevel,
        buttons: MessageButtons,
    ) -> bool {
        let (script, tail_args) = build_osascript_message_args(title, message, level, buttons);
        let Ok(output) = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(&script)
            .args(tail_args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        match buttons {
            MessageButtons::Ok => output.status.success(),
            MessageButtons::YesNo => {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).trim() == "Yes"
            }
        }
    }

    pub(super) fn pick_folder(title: Option<&str>) -> Option<PathBuf> {
        let (script, tail_args) = build_osascript_folder_args(title);
        let output = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .args(tail_args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let raw = String::from_utf8_lossy(&output.stdout);
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    }
}

// ---------------------------------------------------------------------------
// Linux (`zenity` -> `kdialog` fallback, direct `Command::args`)
// ---------------------------------------------------------------------------

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn build_zenity_message_args(
    title: &str,
    message: &str,
    level: MessageLevel,
    buttons: MessageButtons,
) -> [String; 4] {
    let mode = match buttons {
        MessageButtons::YesNo => "--question",
        MessageButtons::Ok => match level {
            MessageLevel::Info => "--info",
            MessageLevel::Warning => "--warning",
            MessageLevel::Error => "--error",
        },
    };
    [
        mode.to_string(),
        "--no-markup".to_string(),
        format!("--title={title}"),
        format!("--text={message}"),
    ]
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn build_zenity_folder_args(title: Option<&str>) -> Vec<String> {
    let mut args = vec!["--file-selection".to_string(), "--directory".to_string()];
    if let Some(t) = title {
        args.push(format!("--title={t}"));
    }
    args
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn build_kdialog_message_args<'a>(
    title: &'a str,
    message: &'a str,
    level: MessageLevel,
    buttons: MessageButtons,
) -> [&'a str; 4] {
    let mode = match buttons {
        MessageButtons::YesNo => "--yesno",
        MessageButtons::Ok => match level {
            MessageLevel::Info => "--msgbox",
            MessageLevel::Warning => "--sorry",
            MessageLevel::Error => "--error",
        },
    };
    ["--title", title, mode, message]
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux_impl {
    use super::*;

    pub(super) fn message_dialog(
        title: &str,
        message: &str,
        level: MessageLevel,
        buttons: MessageButtons,
    ) -> bool {
        let zenity_args = build_zenity_message_args(title, message, level, buttons);
        if let Ok(status) = Command::new("zenity")
            .args(zenity_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            return status.success();
        }

        let kdialog_args = build_kdialog_message_args(title, message, level, buttons);
        if let Ok(status) = Command::new("kdialog")
            .args(kdialog_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            return status.success();
        }

        false
    }

    pub(super) fn pick_folder(title: Option<&str>) -> Option<PathBuf> {
        let zenity_args = build_zenity_folder_args(title);
        if let Ok(output) = Command::new("zenity")
            .args(zenity_args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if !output.status.success() {
                return None;
            }
            let raw = String::from_utf8_lossy(&output.stdout);
            let trimmed = raw.trim_end_matches(['\r', '\n']);
            return if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            };
        }

        let mut kdialog = Command::new("kdialog");
        if let Some(t) = title {
            kdialog.arg("--title").arg(t);
        }
        kdialog.arg("--getexistingdirectory").arg(".");
        if let Ok(output) = kdialog.stdin(Stdio::null()).stderr(Stdio::null()).output() {
            if !output.status.success() {
                return None;
            }
            let raw = String::from_utf8_lossy(&output.stdout);
            let trimmed = raw.trim_end_matches(['\r', '\n']);
            return if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            };
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osascript_and_linux_dialog_args_pass_untrusted_text_strictly_as_argv() {
        let hostile_title = "Alert \"`$(rm -rf /)`\" & <markup>";
        let hostile_msg = "Line 1\n\"do shell script 'id'\"";

        let (script, osa_args) = build_osascript_message_args(
            hostile_title,
            hostile_msg,
            MessageLevel::Error,
            MessageButtons::YesNo,
        );
        // Script body never interpolates user title or message!
        assert!(!script.contains("rm -rf"));
        assert!(!script.contains("do shell script"));
        assert!(script.contains("with icon stop"));
        assert_eq!(osa_args, ["--", hostile_title, hostile_msg]);

        let (folder_script, folder_args) = build_osascript_folder_args(Some(hostile_title));
        assert!(!folder_script.contains("rm -rf"));
        assert_eq!(folder_args, ["--", hostile_title]);

        let zenity_yesno = build_zenity_message_args(
            hostile_title,
            hostile_msg,
            MessageLevel::Warning,
            MessageButtons::YesNo,
        );
        assert_eq!(
            zenity_yesno,
            [
                "--question".to_string(),
                "--no-markup".to_string(),
                format!("--title={hostile_title}"),
                format!("--text={hostile_msg}"),
            ]
        );

        let zenity_dash = build_zenity_message_args(
            "-dangerous",
            "-dangerous",
            MessageLevel::Info,
            MessageButtons::Ok,
        );
        assert_eq!(
            zenity_dash,
            [
                "--info".to_string(),
                "--no-markup".to_string(),
                "--title=-dangerous".to_string(),
                "--text=-dangerous".to_string(),
            ]
        );

        let zenity_folder = build_zenity_folder_args(Some("-dangerous"));
        assert_eq!(
            zenity_folder,
            vec![
                "--file-selection".to_string(),
                "--directory".to_string(),
                "--title=-dangerous".to_string(),
            ]
        );

        let zenity_err = build_zenity_message_args(
            hostile_title,
            hostile_msg,
            MessageLevel::Error,
            MessageButtons::Ok,
        );
        assert_eq!(zenity_err[0], "--error");

        let kdialog_warn = build_kdialog_message_args(
            hostile_title,
            hostile_msg,
            MessageLevel::Warning,
            MessageButtons::Ok,
        );
        assert_eq!(
            kdialog_warn,
            ["--title", hostile_title, "--sorry", hostile_msg]
        );
    }

    #[test]
    fn macos_osascript_activates_current_application_for_lsuielement_apps() {
        let (ok_script, _) = build_osascript_message_args(
            "Title",
            "Body",
            MessageLevel::Info,
            MessageButtons::Ok,
        );
        assert!(ok_script.contains("tell current application\nactivate\n"));
        assert!(ok_script.contains("\nend tell\n"));

        let (yesno_script, _) = build_osascript_message_args(
            "Title",
            "Body",
            MessageLevel::Warning,
            MessageButtons::YesNo,
        );
        assert!(yesno_script.contains("tell current application\nactivate\n"));
        assert!(yesno_script.contains("\nend tell\n"));

        let (folder_script, _) = build_osascript_folder_args(Some("Choose Folder"));
        assert!(folder_script.contains("tell current application\nactivate\n"));
        assert!(folder_script.contains("\nend tell\n"));
    }
}
