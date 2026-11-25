// SPDX-License-Identifier: MPL-2.0
//! Start at login (`settings.autostart`) through `tauri-plugin-autostart`,
//! with the two fixes Lite needed for the entries the plugin writes: the
//! Windows Run command and the Linux `.desktop` `Exec=` both come unquoted,
//! which breaks on a path with a space (Mini's product name has one). A login
//! start passes [`START_HIDDEN`], so Mini waits in the tray. A debug build
//! never registers itself: its binary is a dev artifact.

use tauri::{plugin::TauriPlugin, AppHandle, Runtime};
use tauri_plugin_autostart::ManagerExt;

/// The argument a login start carries (Lite's name for it).
pub const START_HIDDEN: &str = "--start-hidden";

pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri_plugin_autostart::Builder::new().arg(START_HIDDEN).build()
}

#[derive(Debug, Eq, PartialEq)]
enum Step {
    Register,
    Unregister,
    Nothing,
    /// On, but this is a debug build.
    Refuse,
}

fn step(enabled: bool, registered: bool, debug_build: bool) -> Step {
    match (enabled, registered) {
        (true, _) if debug_build => Step::Refuse,
        // Every start re-registers, so a moved app keeps a working entry.
        (true, _) => Step::Register,
        (false, true) => Step::Unregister,
        (false, false) => Step::Nothing,
    }
}

/// Makes the OS match `enabled`. A failure is logged; the setting stays saved.
pub fn apply(app: &AppHandle, enabled: bool) {
    let launcher = app.autolaunch();
    let registered = launcher.is_enabled().unwrap_or(false);
    let done = match step(enabled, registered, cfg!(debug_assertions)) {
        Step::Register => launcher.enable().map_err(|error| error.to_string()).and_then(|()| fix_entry(app)),
        Step::Unregister => launcher.disable().map_err(|error| error.to_string()),
        Step::Nothing => Ok(()),
        Step::Refuse => Err("a debug build does not start at login".into()),
    };
    if let Err(error) = done {
        eprintln!("[mini] autostart: {error}");
    }
}

/// The Run value the plugin wrote, quoted.
#[cfg(windows)]
fn fix_entry(app: &AppHandle) -> Result<(), String> {
    use windows::{
        core::HSTRING,
        Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
    };
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let command: Vec<u16> = format!("\"{}\" {START_HIDDEN}", exe.display()).encode_utf16().chain([0]).collect();
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run"),
            &HSTRING::from(app.package_info().name.as_str()),
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * 2) as u32,
        )
    };
    status.ok().map_err(|error| error.to_string())
}

/// The `.desktop` file the plugin wrote (where its `is_enabled` looks),
/// rewritten with a quoted `Exec=` for the AppImage or this executable.
#[cfg(target_os = "linux")]
fn fix_entry(app: &AppHandle) -> Result<(), String> {
    use std::{fs, path::PathBuf};
    use tauri::Manager;
    // auto-launch 0.5 looks in `$HOME/.config/autostart`, whatever XDG says.
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty()).ok_or("HOME is unset")?;
    let program = match app.env().appimage {
        Some(appimage) => PathBuf::from(appimage),
        None => std::env::current_exe().map_err(|error| error.to_string())?,
    };
    let name = &app.package_info().name;
    let path = PathBuf::from(home).join(".config/autostart").join(format!("{name}.desktop"));
    let staging = path.with_extension(format!("desktop.{}.tmp", std::process::id()));
    fs::write(&staging, desktop_entry(name, &[&program.display().to_string(), START_HIDDEN]))
        .and_then(|()| fs::rename(&staging, &path))
        .map_err(|error| {
            let _ = fs::remove_file(&staging);
            format!("rewrite {}: {error}", path.display())
        })
}

/// macOS: the plugin's LaunchAgent passes arguments as a list; nothing to fix.
#[cfg(target_os = "macos")]
fn fix_entry(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}

/// The plugin's entry, with every `Exec=` word quoted by the Desktop Entry
/// Specification (Lite's `linux_autostart_entry`).
#[cfg(any(target_os = "linux", test))]
fn desktop_entry(name: &str, argv: &[&str]) -> String {
    let exec = argv.iter().map(|word| exec_word(word)).collect::<Vec<_>>().join(" ");
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={name}\nComment={name} startup script\nExec={exec}\nStartupNotify=false\nTerminal=false\n"
    )
}

/// One `Exec=` word: `%` doubled; a word with a reserved character quoted,
/// escaped by the quoting rule and again by the string rule.
#[cfg(any(target_os = "linux", test))]
fn exec_word(word: &str) -> String {
    const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
    let word = word.replace('%', "%%");
    if !word.is_empty() && !word.contains(|c: char| RESERVED.contains(c)) {
        return word;
    }
    let mut quoted = String::from("\"");
    for c in word.chars() {
        match c {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(c);
            }
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_os_follows_the_setting_and_a_debug_build_never_registers() {
        assert_eq!(step(true, false, false), Step::Register);
        assert_eq!(step(true, true, false), Step::Register, "re-registered every start");
        assert_eq!(step(false, true, false), Step::Unregister);
        assert_eq!(step(false, false, false), Step::Nothing, "off and absent: nothing is written");
        assert_eq!(step(true, false, true), Step::Refuse);
        assert_eq!(step(false, true, true), Step::Unregister, "a debug build may still clean up");
    }

    #[test]
    fn the_linux_entry_quotes_a_path_with_spaces() {
        let entry = desktop_entry(
            "Mini (community build)",
            &["/opt/apps/Mini (community build)_0.1.0_amd64.AppImage", START_HIDDEN],
        );
        assert_eq!(
            entry,
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Mini (community build)\n\
             Comment=Mini (community build) startup script\n\
             Exec=\"/opt/apps/Mini (community build)_0.1.0_amd64.AppImage\" --start-hidden\n\
             StartupNotify=false\nTerminal=false\n"
        );
        assert_eq!(exec_word("/usr/bin/automater-mini"), "/usr/bin/automater-mini");
        assert_eq!(exec_word("100%"), "100%%");
        assert_eq!(exec_word("a\"b$c"), "\"a\\\\\"b\\\\$c\"");
    }
}
