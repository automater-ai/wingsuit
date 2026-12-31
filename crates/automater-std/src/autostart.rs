//! Cross-platform login autostart registration replacing `tauri-plugin-autostart`.
//!
//! - **Linux**: `$HOME/.config/autostart/<app_name>.desktop` with exact Freedesktop
//!   Desktop Entry Specification `Exec` quoting (including paths with spaces and `%` escaping).
//! - **Windows**: `HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run` `REG_SZ` value `<app_name>`.
//! - **macOS**: `$HOME/Library/LaunchAgents/<app_name>.plist` XML LaunchAgent (`RunAtLoad = true`).

#[cfg(any(unix, test))]
use std::fs::OpenOptions;
#[cfg(any(unix, test))]
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutostartConfig {
    pub app_name: String,
    pub args: Vec<String>,
    pub exe_override: Option<PathBuf>,
}

impl AutostartConfig {
    pub fn new(app_name: impl Into<String>) -> Self {
        Self {
            app_name: app_name.into(),
            args: Vec::new(),
            exe_override: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn exe_override(mut self, exe: impl Into<PathBuf>) -> Self {
        self.exe_override = Some(exe.into());
        self
    }

    fn validate_app_name(&self) -> Result<(), String> {
        let name = self.app_name.trim();
        if name.is_empty() || name == "." || name == ".." {
            return Err("autostart app_name must not be empty".to_string());
        }
        if self
            .app_name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '\0' | '\r' | '\n'))
        {
            return Err(format!(
                "autostart app_name {:?} contains invalid path/control characters",
                self.app_name
            ));
        }
        Ok(())
    }

    fn resolve_exe(&self) -> Result<PathBuf, String> {
        if let Some(ref exe) = self.exe_override {
            return Ok(exe.clone());
        }
        #[cfg(target_os = "linux")]
        if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(appimage));
        }
        std::env::current_exe().map_err(|e| format!("failed to resolve current executable: {e}"))
    }

    pub fn is_enabled(&self) -> Result<bool, String> {
        self.validate_app_name()?;

        #[cfg(windows)]
        {
            use crate::winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
            use crate::winreg::RegKey;

            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let run_key = match hkcu.open_subkey_with_flags(WINDOWS_RUN_SUBKEY, KEY_READ) {
                Ok(k) => k,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(format!("failed opening Run registry key: {e}")),
            };
            match run_key.get_value::<String, _>(&self.app_name) {
                Ok(val) => Ok(!val.trim().is_empty()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(format!("failed reading Run registry value: {e}")),
            }
        }

        #[cfg(target_os = "macos")]
        {
            let plist_path = macos_launch_agents_dir()?.join(format!("{}.plist", self.app_name));
            Ok(plist_path.is_file())
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let dir = linux_autostart_dir()?;
            self.is_enabled_in_dir(&dir)
        }

        #[cfg(not(any(windows, unix)))]
        {
            Err("autostart is unsupported on this platform".to_string())
        }
    }

    pub fn enable(&self) -> Result<(), String> {
        self.validate_app_name()?;
        let exe = self.resolve_exe()?;

        #[cfg(windows)]
        {
            use crate::winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
            use crate::winreg::RegKey;

            let cmd = format_windows_run_command(&exe, &self.args);
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let (run_key, _) = hkcu
                .create_subkey_with_flags(WINDOWS_RUN_SUBKEY, KEY_WRITE)
                .map_err(|e| format!("failed opening Run registry key: {e}"))?;
            run_key
                .set_value(&self.app_name, &cmd)
                .map_err(|e| format!("failed setting Run registry value: {e}"))
        }

        #[cfg(target_os = "macos")]
        {
            let exe_str = exe
                .to_str()
                .ok_or_else(|| "executable path is not valid UTF-8".to_string())?;
            let mut argv = Vec::with_capacity(1 + self.args.len());
            argv.push(exe_str);
            for a in &self.args {
                argv.push(a.as_str());
            }
            let dir = macos_launch_agents_dir()?;
            let plist_path = dir.join(format!("{}.plist", self.app_name));
            let contents = launch_agent_plist_contents(&self.app_name, &argv);
            atomic_write_text(&plist_path, &contents)
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let dir = linux_autostart_dir()?;
            self.enable_in_dir(&dir, &exe)
        }

        #[cfg(not(any(windows, unix)))]
        {
            let _ = exe;
            Err("autostart is unsupported on this platform".to_string())
        }
    }

    pub fn disable(&self) -> Result<(), String> {
        self.validate_app_name()?;

        #[cfg(windows)]
        {
            use crate::winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
            use crate::winreg::RegKey;

            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let run_key = match hkcu.open_subkey_with_flags(WINDOWS_RUN_SUBKEY, KEY_WRITE) {
                Ok(k) => k,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(format!("failed opening Run registry key: {e}")),
            };
            match run_key.delete_value(&self.app_name) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("failed deleting Run registry value: {e}")),
            }
        }

        #[cfg(target_os = "macos")]
        {
            let plist_path = macos_launch_agents_dir()?.join(format!("{}.plist", self.app_name));
            remove_if_exists(&plist_path)
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let dir = linux_autostart_dir()?;
            self.disable_in_dir(&dir)
        }

        #[cfg(not(any(windows, unix)))]
        {
            Err("autostart is unsupported on this platform".to_string())
        }
    }

    #[cfg(any(test, all(unix, not(target_os = "macos"))))]
    fn is_enabled_in_dir(&self, dir: &Path) -> Result<bool, String> {
        let path = dir.join(format!("{}.desktop", self.app_name));
        let contents = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("failed reading {}: {e}", path.display())),
        };
        for raw_line in contents.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key == "Hidden" && val.eq_ignore_ascii_case("true") {
                    return Ok(false);
                }
                if key.eq_ignore_ascii_case("X-GNOME-Autostart-enabled")
                    && val.eq_ignore_ascii_case("false")
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    #[cfg(any(test, all(unix, not(target_os = "macos"))))]
    fn enable_in_dir(&self, dir: &Path, exe: &Path) -> Result<(), String> {
        let exe_str = exe
            .to_str()
            .ok_or_else(|| "executable path is not valid UTF-8".to_string())?;
        validate_desktop_exec_word(exe_str)?;
        let mut argv = Vec::with_capacity(1 + self.args.len());
        argv.push(exe_str);
        for a in &self.args {
            validate_desktop_exec_word(a)?;
            argv.push(a.as_str());
        }
        let contents = desktop_entry_contents(&self.app_name, &argv);
        let path = dir.join(format!("{}.desktop", self.app_name));
        atomic_write_text(&path, &contents)
    }

    #[cfg(any(test, all(unix, not(target_os = "macos"))))]
    fn disable_in_dir(&self, dir: &Path) -> Result<(), String> {
        let path = dir.join(format!("{}.desktop", self.app_name));
        remove_if_exists(&path)
    }
}

#[cfg(windows)]
const WINDOWS_RUN_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";

/// Reject control characters (`\r`, `\n`, `\0`) that cannot safely appear in a
/// Freedesktop `.desktop` `Exec=` entry.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn validate_desktop_exec_word(word: &str) -> Result<(), String> {
    if word.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        return Err(format!(
            "desktop entry Exec argument {word:?} contains disallowed control characters"
        ));
    }
    Ok(())
}

/// Apply Level-1 Freedesktop Desktop Entry `string` escaping (`\\`, `\t`, `\r`, `\n`)
/// so that Level-2 `Exec` backslashes survive Desktop Entry string unescaping.
pub(crate) fn escape_desktop_entry_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

/// Quote a single argument word according to the Freedesktop Desktop Entry Specification
/// `Exec` quoting rules (Level-2 argument quoting).
///
/// - Doubles literal `%` to `%%` (field-code escape).
/// - Wraps empty words and words containing `" \t\n\"'\\><~|&;$*?#()\x60"` in double quotes `"..."`,
///   escaping `\`, `"`, `` ` ``, and `$` with a leading backslash.
///
/// When writing directly into a `.desktop` file line (`Exec=...`), combine with
/// [`desktop_entry_exec_word`] or [`desktop_entry_contents`] so Level-1 string
/// escaping doubles every backslash per the Freedesktop Desktop Entry Spec.
pub fn quote_freedesktop_exec_word(word: &str) -> String {
    const RESERVED: &str = " \t\n\r\"'\\><~|&;$*?#()\x60";
    let needs_quotes = word.is_empty() || word.chars().any(|c| RESERVED.contains(c));
    if !needs_quotes {
        return if word.contains('%') {
            word.replace('%', "%%")
        } else {
            word.to_string()
        };
    }

    let mut out = String::with_capacity(word.len() + 4);
    out.push('"');
    for ch in word.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Format a single `Exec=` word for a `.desktop` file with both Freedesktop
/// Level-2 `Exec` quoting AND Level-1 `string` escaping (`\` -> `\\\\`,
/// `"` -> `\\"`, `$` -> `\\$`, `` ` `` -> `` \\` ``), rejecting `\r`, `\n`, `\0`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn format_desktop_entry_exec_word(word: &str) -> Result<String, String> {
    validate_desktop_exec_word(word)?;
    Ok(escape_desktop_entry_string(&quote_freedesktop_exec_word(word)))
}

/// Build a Freedesktop `.desktop` autostart entry for `name` and `argv`.
///
/// Applies full two-level Freedesktop Desktop Entry Spec escaping (Level-2 `Exec`
/// argument quoting followed by Level-1 `string` backslash escaping) on `Exec=`.
pub fn desktop_entry_contents(name: &str, argv: &[&str]) -> String {
    let clean_name: String = name
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect();
    let escaped_name = escape_desktop_entry_string(&clean_name);
    let exec_line = argv
        .iter()
        .map(|w| {
            let clean_word: String = w
                .chars()
                .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
                .collect();
            escape_desktop_entry_string(&quote_freedesktop_exec_word(&clean_word))
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={escaped_name}\nComment={escaped_name} startup entry\nExec={exec_line}\nStartupNotify=false\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(any(windows, test))]
fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '"')) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(any(windows, test))]
fn format_windows_run_command(exe: &Path, args: &[String]) -> String {
    let exe_str = exe.to_string_lossy();
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(format!("\"{}\"", exe_str.replace('"', "")));
    for arg in args {
        parts.push(quote_windows_arg(arg));
    }
    parts.join(" ")
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn launch_agent_plist_contents(label: &str, argv: &[&str]) -> String {
    let mut args_xml = String::new();
    for arg in argv {
        args_xml.push_str("        <string>");
        args_xml.push_str(&xml_escape(arg));
        args_xml.push_str("</string>\n");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{}</string>\n    <key>ProgramArguments</key>\n    <array>\n{}    </array>\n    <key>RunAtLoad</key>\n    <true/>\n</dict>\n</plist>\n",
        xml_escape(label),
        args_xml
    )
}

#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
fn resolve_linux_autostart_dir(
    xdg_config_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        let xdg_path = PathBuf::from(xdg);
        if xdg_path.is_absolute() {
            return Ok(xdg_path.join("autostart"));
        }
    }
    if let Some(home) = home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join(".config").join("autostart"));
    }
    Err("neither XDG_CONFIG_HOME nor HOME environment variable is set".to_string())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_autostart_dir() -> Result<PathBuf, String> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    resolve_linux_autostart_dir(xdg.as_deref(), home.as_deref())
}

#[cfg(target_os = "macos")]
fn macos_launch_agents_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    Ok(PathBuf::from(home).join("Library").join("LaunchAgents"))
}

#[cfg(any(unix, test))]
pub(crate) fn atomic_write_text(dest: &Path, contents: &str) -> Result<(), String> {
    let parent = dest
        .parent()
        .ok_or_else(|| format!("path {} has no parent directory", dest.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed creating directory {}: {e}", parent.display()))?;

    let nonce = crate::rand::random_u64().unwrap_or(0);
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("autostart");
    let tmp_path = parent.join(format!(".{file_name}.{}.{nonce:016x}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed writing {}: {err}", tmp_path.display()));
    }

    std::fs::rename(&tmp_path, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("failed renaming {} to {}: {e}", tmp_path.display(), dest.display())
    })
}

#[cfg(any(unix, test))]
fn remove_if_exists(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("failed removing {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freedesktop_exec_quoting_handles_spaces_percents_and_metachars() {
        assert_eq!(quote_freedesktop_exec_word("--start-hidden"), "--start-hidden");
        assert_eq!(quote_freedesktop_exec_word(""), "\"\"");
        assert_eq!(quote_freedesktop_exec_word("100%"), "100%%");
        assert_eq!(
            quote_freedesktop_exec_word("/opt/Automater Lite/automater-companion"),
            "\"/opt/Automater Lite/automater-companion\""
        );
        assert_eq!(
            quote_freedesktop_exec_word("a\"b\\c`d$e%f"),
            "\"a\\\"b\\\\c\\`d\\$e%%f\""
        );

        let entry = desktop_entry_contents(
            "Automater Lite",
            &[
                "/opt/Automater Lite/App.AppImage",
                "--start-hidden",
                "--tag=50% off",
                "a\"b\\c`d$e",
            ],
        );
        assert!(entry.contains("Name=Automater Lite\n"));
        assert!(entry.contains(
            "Exec=\"/opt/Automater Lite/App.AppImage\" --start-hidden \"--tag=50%% off\" \"a\\\\\"b\\\\\\\\c\\\\`d\\\\$e\"\n"
        ));

        // Reject CR/LF/NUL in Exec words
        assert!(format_desktop_entry_exec_word("--bad\nHidden=true").is_err());
        assert!(format_desktop_entry_exec_word("--bad\rHidden=true").is_err());
        assert!(format_desktop_entry_exec_word("--bad\0arg").is_err());
        assert_eq!(
            format_desktop_entry_exec_word("a\"b\\c`d$e%f").unwrap(),
            "\"a\\\\\"b\\\\\\\\c\\\\`d\\\\$e%%f\""
        );
    }

    #[cfg(unix)]
    #[test]
    fn linux_autostart_dir_prefers_absolute_xdg_config_home_over_home() {
        use std::ffi::OsStr;
        assert_eq!(
            resolve_linux_autostart_dir(Some(OsStr::new("/xdg/cfg")), Some(OsStr::new("/u/alice")))
                .unwrap(),
            PathBuf::from("/xdg/cfg/autostart")
        );
        // Relative XDG_CONFIG_HOME is ignored per XDG Base Directory Spec
        assert_eq!(
            resolve_linux_autostart_dir(Some(OsStr::new("rel/cfg")), Some(OsStr::new("/u/alice")))
                .unwrap(),
            PathBuf::from("/u/alice/.config/autostart")
        );
        assert_eq!(
            resolve_linux_autostart_dir(None, Some(OsStr::new("/u/alice"))).unwrap(),
            PathBuf::from("/u/alice/.config/autostart")
        );
        assert!(resolve_linux_autostart_dir(None, None).is_err());
    }

    #[test]
    fn windows_command_and_macos_plist_formatting() {
        let win_cmd = format_windows_run_command(
            Path::new(r"C:\Program Files\Automater Lite\automater-companion.exe"),
            &[
                "--start-hidden".to_string(),
                r#"--profile=My "Work" Dir\"#.to_string(),
            ],
        );
        assert_eq!(
            win_cmd,
            r#""C:\Program Files\Automater Lite\automater-companion.exe" --start-hidden "--profile=My \"Work\" Dir\\""#
        );

        let plist = launch_agent_plist_contents(
            "com.example.app",
            &["/Applications/Automater & App.app/Contents/MacOS/app", "--start-hidden"],
        );
        let parsed = crate::xml::parse_plist(plist.as_bytes(), 16, 128).unwrap();
        let crate::xml::PlistValue::Dict(dict) = parsed else {
            panic!("expected plist Dict");
        };
        assert_eq!(
            dict.get("Label"),
            Some(&crate::xml::PlistValue::String(
                "com.example.app".into()
            ))
        );
        assert_eq!(
            dict.get("RunAtLoad"),
            Some(&crate::xml::PlistValue::Boolean(true))
        );
        assert_eq!(
            dict.get("ProgramArguments"),
            Some(&crate::xml::PlistValue::Array(vec![
                crate::xml::PlistValue::String(
                    "/Applications/Automater & App.app/Contents/MacOS/app".into()
                ),
                crate::xml::PlistValue::String("--start-hidden".into()),
            ]))
        );
    }

    #[test]
    fn desktop_autostart_enable_inspect_and_disable_lifecycle() {
        let dir = std::env::temp_dir().join(format!(
            "automater-autostart-test-{}-{}",
            std::process::id(),
            crate::rand::random_u64().unwrap()
        ));
        let cfg = AutostartConfig::new("Automater Lite")
            .arg("--start-hidden")
            .args(["--mode", "background"])
            .exe_override("/opt/Automater Lite/automater-companion");

        assert!(!cfg.is_enabled_in_dir(&dir).unwrap());
        cfg.enable_in_dir(&dir, Path::new("/opt/Automater Lite/automater-companion"))
            .unwrap();
        assert!(cfg.is_enabled_in_dir(&dir).unwrap());

        let desktop_file = dir.join("Automater Lite.desktop");
        std::fs::write(
            &desktop_file,
            "[Desktop Entry]\nType=Application\nHidden=true\n",
        )
        .unwrap();
        assert!(!cfg.is_enabled_in_dir(&dir).unwrap());

        std::fs::write(
            &desktop_file,
            "[Desktop Entry]\nType=Application\nX-GNOME-Autostart-enabled=false\n",
        )
        .unwrap();
        assert!(!cfg.is_enabled_in_dir(&dir).unwrap());

        cfg.disable_in_dir(&dir).unwrap();
        assert!(!cfg.is_enabled_in_dir(&dir).unwrap());
        // Idempotent second disable
        cfg.disable_in_dir(&dir).unwrap();

        let bad = AutostartConfig::new("../escape");
        assert!(bad.is_enabled().is_err());

        let injected = AutostartConfig::new("Example App").arg("--flag\nHidden=true");
        assert!(injected
            .enable_in_dir(&dir, Path::new("/opt/Example/app"))
            .is_err());
        assert!(cfg
            .enable_in_dir(&dir, Path::new("/opt/Example\nApp/app"))
            .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
