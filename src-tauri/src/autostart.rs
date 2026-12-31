// SPDX-License-Identifier: MPL-2.0
//! Start at login (`settings.autostart`) through `automater_std::autostart`,
//! which quotes the Windows Run command and the Linux `.desktop` `Exec=`
//! entry for paths with spaces (Mini's product name has one). A login start
//! passes [`START_HIDDEN`], so Mini waits in the tray. A debug build never
//! registers itself: its binary is a dev artifact.

use automater_std::autostart::AutostartConfig;
use tauri::AppHandle;

/// The argument a login start carries (Lite's name for it).
pub const START_HIDDEN: &str = "--start-hidden";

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

fn config(app: &AppHandle) -> AutostartConfig {
    #[allow(unused_mut)]
    let mut cfg = AutostartConfig::new(app.package_info().name.as_str()).arg(START_HIDDEN);
    #[cfg(target_os = "linux")]
    {
        use tauri::Manager;
        if let Some(appimage) = app.env().appimage {
            cfg = cfg.exe_override(std::path::PathBuf::from(appimage));
        }
    }
    cfg
}

/// Makes the OS match `enabled`. A failure is logged; the setting stays saved.
pub fn apply(app: &AppHandle, enabled: bool) {
    let cfg = config(app);
    let registered = cfg.is_enabled().unwrap_or(false);
    let done = match step(enabled, registered, cfg!(debug_assertions)) {
        Step::Register => cfg.enable(),
        Step::Unregister => cfg.disable(),
        Step::Nothing => Ok(()),
        Step::Refuse => Err("a debug build does not start at login".into()),
    };
    if let Err(error) = done {
        eprintln!("[mini] autostart: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_std::autostart::{desktop_entry_contents, quote_freedesktop_exec_word};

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
        let entry = desktop_entry_contents(
            "Mini (community build)",
            &["/opt/apps/Mini (community build)_0.1.0_amd64.AppImage", START_HIDDEN],
        );
        assert_eq!(
            entry,
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Mini (community build)\n\
             Comment=Mini (community build) startup entry\n\
             Exec=\"/opt/apps/Mini (community build)_0.1.0_amd64.AppImage\" --start-hidden\n\
             StartupNotify=false\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        );
        assert_eq!(quote_freedesktop_exec_word("/usr/bin/automater-mini"), "/usr/bin/automater-mini");
        assert_eq!(quote_freedesktop_exec_word("100%"), "100%%");
        assert_eq!(quote_freedesktop_exec_word("a\"b$c"), "\"a\\\"b\\$c\"");
    }
}
