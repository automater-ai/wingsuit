//! First-party desktop URI scheme helper replacing desktop `tauri-plugin-deep-link`.
//!
//! - Extracts `<scheme>://...` URLs from CLI `argv` (skipping `argv[0]`, matching
//!   scheme names case-insensitively).
//! - Validates RFC 3986 lowercase URI schemes (`^[a-z][a-z0-9+.-]*$`).
//! - Registers and queries per-user URI scheme handlers on Windows (`HKCU\Software\Classes`),
//!   Linux (`$HOME/.local/share/applications/<identifier>-<scheme>-handler.desktop` + `xdg-mime`),
//!   and macOS (bundle `CFBundleURLTypes`).

#[cfg(any(all(unix, not(target_os = "macos")), test))]
use std::path::Path;
#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
use std::path::PathBuf;
#[cfg(all(unix, not(target_os = "macos")))]
use std::process::{Command, Stdio};

/// Extract all CLI arguments (skipping `argv[0]`) matching `<scheme>://...`
/// case-insensitively against any scheme in `schemes`.
pub fn extract_scheme_urls<I, S>(args: I, schemes: &[&str]) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut matched = Vec::new();
    for raw_arg in args.into_iter().skip(1) {
        let candidate = raw_arg.as_ref().trim();
        if candidate.is_empty() {
            continue;
        }
        for raw_scheme in schemes {
            let scheme = raw_scheme
                .trim()
                .trim_end_matches('/')
                .trim_end_matches(':');
            if scheme.is_empty() {
                continue;
            }
            let prefix_len = scheme.len();
            if candidate.len() >= prefix_len + 3
                && candidate.is_char_boundary(prefix_len)
                && candidate[..prefix_len].eq_ignore_ascii_case(scheme)
                && candidate[prefix_len..].starts_with("://")
            {
                matched.push(candidate.to_string());
                break;
            }
        }
    }
    matched
}

fn validate_scheme(scheme: &str) -> Result<(), String> {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return Err("URI scheme must not be empty".to_string());
    };
    if !first.is_ascii_lowercase()
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-'))
    {
        return Err(format!(
            "invalid URI scheme {scheme:?}: must match ^[a-z][a-z0-9+.-]*$"
        ));
    }
    Ok(())
}

/// Check whether `scheme` (`^[a-z][a-z0-9+.-]*$`) is registered for the current user.
pub fn is_scheme_registered(scheme: &str) -> Result<bool, String> {
    validate_scheme(scheme)?;

    #[cfg(windows)]
    {
        use crate::winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
        use crate::winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let class_path = format!(r"Software\Classes\{scheme}");
        let class_key = match hkcu.open_subkey_with_flags(&class_path, KEY_READ) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("failed opening HKCU\\{class_path}: {e}")),
        };
        if class_key.get_raw_value("URL Protocol").is_err() {
            return Ok(false);
        }
        let cmd_key = match class_key.open_subkey_with_flags(r"shell\open\command", KEY_READ) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("failed opening shell\\open\\command: {e}")),
        };
        match cmd_key.get_value::<String, _>("") {
            Ok(cmd) => Ok(!cmd.trim().is_empty()),
            Err(_) => Ok(false),
        }
    }

    #[cfg(target_os = "macos")]
    {
        Ok(true)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let apps_dir = linux_applications_dir()?;
        if is_scheme_registered_in_dir(&apps_dir, scheme)? {
            return Ok(true);
        }
        let mime = format!("x-scheme-handler/{scheme}");
        if let Ok(output) = Command::new("xdg-mime")
            .args(["query", "default", &mime])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if output.status.success() {
                let handler = String::from_utf8_lossy(&output.stdout);
                let desktop_name = handler.trim();
                if desktop_name.ends_with(".desktop") {
                    if let Some(desktop_path) =
                        find_linux_desktop_entry(&apps_dir, desktop_name)
                    {
                        if let Ok(contents) = std::fs::read_to_string(&desktop_path) {
                            if desktop_entry_exec_target_exists(&contents) {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    #[cfg(not(any(windows, unix)))]
    {
        Err("deep-link scheme registration is unsupported on this platform".to_string())
    }
}

/// Register the current executable as the per-user URI handler for `scheme`.
pub fn register_scheme(scheme: &str, app_name: &str, identifier: &str) -> Result<(), String> {
    validate_scheme(scheme)?;

    #[cfg(windows)]
    {
        use crate::winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
        use crate::winreg::RegKey;

        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current executable: {e}"))?;
        let exe_clean = exe.to_string_lossy().replace('"', "");
        let label = if app_name.trim().is_empty() {
            identifier.trim()
        } else {
            app_name.trim()
        };

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let class_path = format!(r"Software\Classes\{scheme}");
        let (class_key, _) = hkcu
            .create_subkey_with_flags(&class_path, KEY_WRITE)
            .map_err(|e| format!("failed creating HKCU\\{class_path}: {e}"))?;
        class_key
            .set_value("", &format!("URL:{label} protocol"))
            .map_err(|e| format!("failed writing protocol description: {e}"))?;
        class_key
            .set_value("URL Protocol", &"")
            .map_err(|e| format!("failed writing URL Protocol marker: {e}"))?;

        let (icon_key, _) = class_key
            .create_subkey_with_flags("DefaultIcon", KEY_WRITE)
            .map_err(|e| format!("failed creating DefaultIcon key: {e}"))?;
        let _ = icon_key.set_value("", &format!("\"{exe_clean}\",0"));

        let (cmd_key, _) = class_key
            .create_subkey_with_flags(r"shell\open\command", KEY_WRITE)
            .map_err(|e| format!("failed creating shell\\open\\command key: {e}"))?;
        cmd_key
            .set_value("", &format!("\"{exe_clean}\" \"%1\""))
            .map_err(|e| format!("failed writing open command: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (app_name, identifier);
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let apps_dir = linux_applications_dir()?;
        let exe = match std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
            Some(appimage) => PathBuf::from(appimage),
            None => std::env::current_exe()
                .map_err(|e| format!("failed to resolve current executable: {e}"))?,
        };
        let desktop_filename =
            write_linux_scheme_desktop_entry(&apps_dir, &exe, scheme, app_name, identifier)?;

        let mime = format!("x-scheme-handler/{scheme}");
        let output = Command::new("xdg-mime")
            .args(["default", &desktop_filename, &mime])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("failed invoking xdg-mime default for {mime}: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            return Err(format!(
                "xdg-mime default failed for {mime} (status {}){}",
                output.status,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            ));
        }
        let _ = Command::new("update-desktop-database")
            .arg(&apps_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        Ok(())
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = (app_name, identifier);
        Err("deep-link scheme registration is unsupported on this platform".to_string())
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
fn resolve_linux_applications_dir(
    xdg_data_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(xdg) = xdg_data_home.filter(|v| !v.is_empty()) {
        let xdg_path = PathBuf::from(xdg);
        if xdg_path.is_absolute() {
            return Ok(xdg_path.join("applications"));
        }
    }
    if let Some(home) = home.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("applications"));
    }
    Err("neither XDG_DATA_HOME nor HOME environment variable is set".to_string())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_applications_dir() -> Result<PathBuf, String> {
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    resolve_linux_applications_dir(xdg.as_deref(), home.as_deref())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_linux_desktop_entry(apps_dir: &Path, desktop_name: &str) -> Option<PathBuf> {
    if desktop_name.is_empty()
        || desktop_name.contains('/')
        || desktop_name.contains('\\')
        || desktop_name.contains('\0')
    {
        return None;
    }
    let user_candidate = apps_dir.join(desktop_name);
    if user_candidate.is_file() {
        return Some(user_candidate);
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("/usr/local/share:/usr/share"));
    for dir in std::env::split_paths(&data_dirs) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join("applications").join(desktop_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn unescape_desktop_entry_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    // Preserve unknown escapes (such as legacy single-escaped `\"`)
                    // for Level-2 `Exec` parsing.
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_desktop_exec_program(contents: &str) -> Option<String> {
    let mut in_desktop_entry = false;
    let mut raw_exec: Option<&str> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_desktop_entry = true;
            } else if in_desktop_entry {
                break;
            }
            continue;
        }
        if in_desktop_entry {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "Exec" {
                    raw_exec = Some(v.trim());
                    break;
                }
            }
        }
    }
    let exec_val = unescape_desktop_entry_string(raw_exec?);
    let trimmed = exec_val.trim_start();
    if trimmed.is_empty() {
        return None;
    }

    let mut program = String::new();
    let mut chars = trimmed.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(esc) = chars.next() {
                        program.push(esc);
                    }
                }
                '%' if chars.peek() == Some(&'%') => {
                    chars.next();
                    program.push('%');
                }
                _ => program.push(ch),
            }
        } else {
            match ch {
                ' ' | '\t' => break,
                '"' => in_quotes = true,
                '%' if chars.peek() == Some(&'%') => {
                    chars.next();
                    program.push('%');
                }
                _ => program.push(ch),
            }
        }
    }
    if program.is_empty() {
        None
    } else {
        Some(program)
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn desktop_exec_program_exists(program: &str) -> bool {
    if program.is_empty() {
        return false;
    }
    if program.contains('/') || program.contains('\\') {
        return Path::new(program).is_file();
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(program).is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn desktop_entry_exec_target_exists(contents: &str) -> bool {
    parse_desktop_exec_program(contents).is_some_and(|prog| desktop_exec_program_exists(&prog))
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn sanitize_desktop_identifier(identifier: &str) -> Result<String, String> {
    let trimmed = identifier.trim();
    if trimmed.is_empty() {
        return Err("application identifier must not be empty".to_string());
    }
    let clean: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean == "." || clean == ".." {
        return Err(format!("invalid application identifier {identifier:?}"));
    }
    Ok(clean)
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_scheme_registered_in_dir(apps_dir: &Path, scheme: &str) -> Result<bool, String> {
    let suffix = format!("-{scheme}-handler.desktop");
    let expected_mime = format!("x-scheme-handler/{scheme}");
    let entries = match std::fs::read_dir(apps_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed reading {}: {e}", apps_dir.display())),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.ends_with(&suffix) {
            if let Ok(contents) = std::fs::read_to_string(entry.path()) {
                if contents.contains(&expected_mime) && desktop_entry_exec_target_exists(&contents)
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn write_linux_scheme_desktop_entry(
    apps_dir: &Path,
    exe: &Path,
    scheme: &str,
    app_name: &str,
    identifier: &str,
) -> Result<String, String> {
    validate_scheme(scheme)?;
    let clean_id = sanitize_desktop_identifier(identifier)?;
    let exe_str = exe
        .to_str()
        .ok_or_else(|| "executable path is not valid UTF-8".to_string())?;
    let clean_name: String = if app_name.trim().is_empty() {
        clean_id.clone()
    } else {
        app_name
            .trim()
            .chars()
            .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
            .collect()
    };
    let escaped_name = crate::autostart::escape_desktop_entry_string(&clean_name);

    let quoted_exe = crate::autostart::format_desktop_entry_exec_word(exe_str)?;
    let desktop_filename = format!("{clean_id}-{scheme}-handler.desktop");
    let desktop_path = apps_dir.join(&desktop_filename);
    let contents = format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={escaped_name}\nExec={quoted_exe} %u\nStartupNotify=false\nTerminal=false\nNoDisplay=true\nMimeType=x-scheme-handler/{scheme};\n"
    );
    crate::autostart::atomic_write_text(&desktop_path, &contents)?;
    Ok(desktop_filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_scheme_urls_skips_argv0_and_matches_case_insensitively() {
        let argv = [
            "automater-lite://ignored-because-argv0",
            "--start-hidden",
            "AUTOMATER-LITE://auth/callback?code=123&state=abc",
            "https://automater.ai/ignored",
            "🚀non-ascii-flag",
            "automater+dev://open/workspace",
        ];
        let urls = extract_scheme_urls(argv, &["automater-lite", "automater+dev"]);
        assert_eq!(
            urls,
            vec![
                "AUTOMATER-LITE://auth/callback?code=123&state=abc".to_string(),
                "automater+dev://open/workspace".to_string(),
            ]
        );
    }

    #[test]
    fn scheme_validation_enforces_rfc3986_lowercase_grammar() {
        assert!(validate_scheme("automater-lite").is_ok());
        assert!(validate_scheme("a+b.c-1").is_ok());

        assert!(validate_scheme("").is_err());
        assert!(validate_scheme("Automater").is_err());
        assert!(validate_scheme("1automater").is_err());
        assert!(validate_scheme("-automater").is_err());
        assert!(validate_scheme("auto_mater").is_err());
        assert!(validate_scheme("auto/mater").is_err());
    }

    #[test]
    fn linux_desktop_scheme_registration_quotes_exec_and_roundtrips_detection() {
        let dir = std::env::temp_dir().join(format!(
            "automater-deeplink-test-{}-{}",
            std::process::id(),
            crate::rand::random_u64().unwrap()
        ));
        let app_dir = dir.join("Example App");
        std::fs::create_dir_all(&app_dir).unwrap();
        let fake_exe = app_dir.join("Example 100%.AppImage");
        std::fs::write(&fake_exe, b"#!/bin/sh\n").unwrap();

        let apps_dir = dir.join("applications");
        assert!(!is_scheme_registered_in_dir(&apps_dir, "automater-lite").unwrap());

        let filename = write_linux_scheme_desktop_entry(
            &apps_dir,
            &fake_exe,
            "example-app",
            "Example App",
            "com.example.app",
        )
        .unwrap();
        assert_eq!(filename, "com.example.app-example-app-handler.desktop");
        assert!(is_scheme_registered_in_dir(&apps_dir, "example-app").unwrap());
        assert!(!is_scheme_registered_in_dir(&apps_dir, "other-scheme").unwrap());

        let contents = std::fs::read_to_string(apps_dir.join(&filename)).unwrap();
        assert!(contents.contains("Example 100%%.AppImage\" %u\n"));
        assert!(contents.contains("MimeType=x-scheme-handler/example-app;\n"));
        assert_eq!(
            parse_desktop_exec_program(&contents).as_deref(),
            fake_exe.to_str()
        );

        // Moving/deleting the AppImage must cause stale registration detection to return false!
        std::fs::remove_file(&fake_exe).unwrap();
        assert!(!is_scheme_registered_in_dir(&apps_dir, "example-app").unwrap());

        // Double-escaped special chars (quote, dollar, backtick, backslash) round-trip
        #[cfg(unix)]
        {
            let special_exe = app_dir.join("App \"$1\"\\`v`.AppImage");
            std::fs::write(&special_exe, b"#!/bin/sh\n").unwrap();
            let special_file = write_linux_scheme_desktop_entry(
                &apps_dir,
                &special_exe,
                "special-app",
                "Special App",
                "com.example.special",
            )
            .unwrap();
            let special_contents = std::fs::read_to_string(apps_dir.join(&special_file)).unwrap();
            assert_eq!(
                parse_desktop_exec_program(&special_contents).as_deref(),
                special_exe.to_str()
            );
            assert!(is_scheme_registered_in_dir(&apps_dir, "special-app").unwrap());
        }

        // Control chars in executable path are rejected
        assert!(write_linux_scheme_desktop_entry(
            &apps_dir,
            Path::new("/opt/bad\nExec=/bin/sh"),
            "example-app",
            "Example App",
            "com.example.app",
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn linux_applications_dir_prefers_absolute_xdg_data_home_over_home() {
        use std::ffi::OsStr;
        assert_eq!(
            resolve_linux_applications_dir(
                Some(OsStr::new("/xdg/data")),
                Some(OsStr::new("/u/alice"))
            )
            .unwrap(),
            PathBuf::from("/xdg/data/applications")
        );
        // Relative XDG_DATA_HOME ignored per XDG Base Directory Spec
        assert_eq!(
            resolve_linux_applications_dir(
                Some(OsStr::new("rel/data")),
                Some(OsStr::new("/u/alice"))
            )
            .unwrap(),
            PathBuf::from("/u/alice/.local/share/applications")
        );
        assert_eq!(
            resolve_linux_applications_dir(None, Some(OsStr::new("/u/alice"))).unwrap(),
            PathBuf::from("/u/alice/.local/share/applications")
        );
        assert!(resolve_linux_applications_dir(None, None).is_err());
    }
}
