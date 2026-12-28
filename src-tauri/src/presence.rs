// SPDX-License-Identifier: MPL-2.0
//! Automater Lite and Automater Desktop outrank Mini for dictation (decided
//! 2026-11-13). Whether either runs is read from a file each keeps
//! rewriting; Mini only reads them. A file being there proves nothing: Lite's
//! must be recent and name a live process, Desktop's heartbeat must be
//! fresh. Automater Core writes neither, so Core alone never counts.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use automater_std::time::{format_description::well_known::Rfc3339, OffsetDateTime};

/// Under `~/.automater`: Lite's voice endpoint, `{app: "lite", pid,
/// updatedAt, …}`, written at start, every 5 min after, removed on quit.
pub const LITE_ENDPOINT_FILE: &str = "voice/endpoints/lite.json";
/// In the shared state dir: `{updatedAtMs, …}`, written by Desktop every 5 s
/// while it runs and removed when it stops.
pub const DESKTOP_HEARTBEAT_FILE: &str = "desktop-heartbeat.json";
/// Lite's own limit for its endpoint files (two missed rewrites and some).
const LITE_MAX_AGE: Duration = Duration::from_secs(12 * 60);
/// The limit Core and Desktop read Desktop's heartbeat with (four beats).
const DESKTOP_MAX_AGE: Duration = Duration::from_secs(20);
/// A time this far ahead of Mini's clock still counts.
const FUTURE_SLACK: Duration = Duration::from_secs(1);
/// Both files are a few hundred bytes; anything bigger is not theirs.
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ranked {
    Lite,
    Desktop,
}

impl Ranked {
    /// The name the app gives itself in the dictation seat's lock.
    pub fn label(self) -> &'static str {
        match self {
            Self::Lite => "Automater Lite",
            Self::Desktop => "Automater Desktop",
        }
    }
}

/// One running higher-ranked app. Lite's file names its process; Desktop's
/// heartbeat names none, so a Desktop is the same one while its heartbeat
/// stays fresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Presence {
    pub app: Ranked,
    pub pid: Option<u32>,
}

/// Lite, from its endpoint file: it names `lite`, its `updatedAt` is within
/// [`LITE_MAX_AGE`] of `now`, and `alive` says its pid runs.
pub fn from_lite_endpoint(contents: &[u8], now: SystemTime, alive: impl Fn(u32) -> bool) -> Option<Presence> {
    let value: Value = serde_json::from_slice(contents).ok()?;
    if value.get("app")?.as_str()? != "lite" {
        return None;
    }
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok().filter(|pid| *pid != 0)?;
    let updated = OffsetDateTime::parse(value.get("updatedAt")?.as_str()?, &Rfc3339).ok()?;
    (fresh(updated.into(), now, LITE_MAX_AGE) && alive(pid)).then_some(Presence { app: Ranked::Lite, pid: Some(pid) })
}

/// Desktop, from its heartbeat: `updatedAtMs` is within [`DESKTOP_MAX_AGE`] of `now`.
pub fn from_desktop_heartbeat(contents: &[u8], now: SystemTime) -> Option<Presence> {
    let value: Value = serde_json::from_slice(contents).ok()?;
    let updated = UNIX_EPOCH.checked_add(Duration::from_millis(value.get("updatedAtMs")?.as_u64()?))?;
    fresh(updated, now, DESKTOP_MAX_AGE).then_some(Presence { app: Ranked::Desktop, pid: None })
}

/// Written at most `max_age` before `now`, and at most [`FUTURE_SLACK`] after it.
fn fresh(updated: SystemTime, now: SystemTime, max_age: Duration) -> bool {
    match now.duration_since(updated) {
        Ok(age) => age <= max_age,
        Err(ahead) => ahead.duration() <= FUTURE_SLACK,
    }
}

/// The higher-ranked apps running at `now`, Lite first: Lite's file under
/// `automater_home` (`~/.automater`), Desktop's heartbeat at `desktop_heartbeat`.
pub fn read(automater_home: &Path, desktop_heartbeat: &Path, now: SystemTime) -> Vec<Presence> {
    let lite = small_file(&automater_home.join(LITE_ENDPOINT_FILE))
        .and_then(|bytes| from_lite_endpoint(&bytes, now, process_alive));
    let desktop = small_file(desktop_heartbeat).and_then(|bytes| from_desktop_heartbeat(&bytes, now));
    lite.into_iter().chain(desktop).collect()
}

/// The file's bytes; `None` when it is missing, unreadable or too big.
fn small_file(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// Whether `pid` runs: the system's answer on Windows (the owner lock's own
/// check).
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: the handle is used and closed here only.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let read = GetExitCodeProcess(process, &mut code).is_ok();
        let _ = CloseHandle(process);
        read && code == STILL_ACTIVE.0 as u32
    }
}

/// Whether `pid` runs: `/proc/<pid>/stat` is there and not a zombie's.
#[cfg(target_os = "linux")]
pub fn process_alive(pid: u32) -> bool {
    // `pid (name) state …`: the name may hold `)`, so the state follows the last one.
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.trim_start().chars().next()))
        .is_some_and(|state| !matches!(state, 'Z' | 'X'))
}

/// macOS: the standard library cannot ask, so the file's age alone decides.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn process_alive(_pid: u32) -> bool {
    true
}

/// Three-state Automater Lite presence for Mini's UI portal (separate from
/// [`read`], which governs dictation-seat coexistence).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LitePresence {
    Running,
    Installed,
    #[default]
    Absent,
}

/// Relative path under the shared state dir where Lite writes its wake metadata.
pub const LITE_APP_WAKE_FILE: &str = "app-wake/lite.json";
/// Relative path under the shared state dir where Desktop writes its wake metadata.
pub const DESKTOP_APP_WAKE_FILE: &str = "app-wake/desktop.json";
/// Relative path under the shared state dir where Automater Core writes its live daemon descriptor.
pub const CORE_DAEMON_FILE: &str = "daemon.json";
/// Tight loopback health-check budget on macOS so a force-killed Lite isn't stale.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const LITE_HEALTH_TIMEOUT: Duration = Duration::from_millis(250);
/// Tight loopback TCP probe budget for verifying a live Automater Core daemon port.
const CORE_TCP_TIMEOUT: Duration = Duration::from_millis(150);

/// Detected status of the local Automater Core background engine (`daemon.json`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorePresenceSnapshot {
    pub state: LitePresence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    pub capabilities_count: usize,
    pub has_computer_control: bool,
    pub has_archive: bool,
    pub has_usage: bool,
    pub has_voice_engine: bool,
}

/// Detects whether Automater Core (`automater-core`) is running, installed, or absent.
pub fn detect_core_presence(
    shared_dir: &Path,
    wake_shared_dir: &Path,
    probe_os: bool,
) -> CorePresenceSnapshot {
    detect_core_presence_with(
        shared_dir,
        wake_shared_dir,
        probe_os,
        process_alive,
        loopback_port_open,
    )
}

fn detect_core_presence_with(
    shared_dir: &Path,
    wake_shared_dir: &Path,
    probe_os: bool,
    alive: impl Fn(u32) -> bool,
    port_open: impl Fn(u16) -> bool,
) -> CorePresenceSnapshot {
    if let Some(bytes) = small_file(&shared_dir.join(CORE_DAEMON_FILE)) {
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            let pid = value
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|p| *p != 0);
            let port = value
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .filter(|p| *p != 0);
            if let (Some(pid), Some(port)) = (pid, port) {
                if alive(pid) && port_open(port) {
                    let caps: Vec<&str> = value
                        .get("capabilities")
                        .and_then(Value::as_array)
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let has_cap = |prefix: &str| caps.iter().any(|c| c.starts_with(prefix));
                    return CorePresenceSnapshot {
                        state: LitePresence::Running,
                        pid: Some(pid),
                        port: Some(port),
                        protocol_version: value
                            .get("protocolVersion")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        capabilities_count: caps.len(),
                        has_computer_control: has_cap("computer-control."),
                        has_archive: has_cap("archive."),
                        has_usage: has_cap("usage."),
                        has_voice_engine: has_cap("voice.engine."),
                    };
                }
            }
        }
    }

    if core_sidecar_installed(wake_shared_dir, probe_os) {
        return CorePresenceSnapshot {
            state: LitePresence::Installed,
            ..Default::default()
        };
    }

    CorePresenceSnapshot::default()
}

fn loopback_port_open(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, CORE_TCP_TIMEOUT).is_ok()
}

fn core_sidecar_installed(wake_shared_dir: &Path, probe_os: bool) -> bool {
    let exe_name = if cfg!(windows) {
        "automater-core.exe"
    } else {
        "automater-core"
    };
    if let Some(lite_exe) = app_wake_lite_executable(wake_shared_dir) {
        if let Some(dir) = lite_exe.parent() {
            if is_executable_file(&dir.join(exe_name)) {
                return true;
            }
        }
    }
    if probe_os {
        #[cfg(windows)]
        {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                if is_executable_file(&PathBuf::from(local).join("Automater Lite").join(exe_name)) {
                    return true;
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            if is_executable_file(Path::new("/usr/libexec/automater-companion/automater-core")) {
                return true;
            }
        }
    }
    false
}

/// Detects whether Automater Desktop is currently running, installed on disk, or absent.
/// In `#[cfg(test)]` builds this only inspects `shared_dir` and `desktop_heartbeat`.
pub fn detect_desktop_install(
    shared_dir: &Path,
    desktop_heartbeat: &Path,
    now: SystemTime,
) -> LitePresence {
    detect_desktop_install_with_os(shared_dir, desktop_heartbeat, now, !cfg!(test))
}

/// Same as [`detect_desktop_install`], with explicit control over whether global OS
/// installation probes run.
pub fn detect_desktop_install_with_os(
    shared_dir: &Path,
    desktop_heartbeat: &Path,
    now: SystemTime,
    probe_os: bool,
) -> LitePresence {
    if small_file(desktop_heartbeat)
        .and_then(|bytes| from_desktop_heartbeat(&bytes, now))
        .is_some()
    {
        return LitePresence::Running;
    }
    if app_wake_desktop_executable(shared_dir).is_some() {
        return LitePresence::Installed;
    }
    if probe_os && os_desktop_executable().is_some() {
        return LitePresence::Installed;
    }
    LitePresence::Absent
}

/// Reads `<shared_dir>/app-wake/desktop.json` and returns a validated executable
/// file path from `executable`, `path`, or `exe` when present and executable.
pub fn app_wake_desktop_executable(shared_dir: &Path) -> Option<PathBuf> {
    let bytes = small_file(&shared_dir.join(DESKTOP_APP_WAKE_FILE))?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let raw = value
        .get("executable")
        .or_else(|| value.get("path"))
        .or_else(|| value.get("exe"))
        .and_then(Value::as_str)?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    is_executable_file(&path).then_some(path)
}

/// Detects whether Automater Lite is currently running, installed on disk, or absent.
/// In `#[cfg(test)]` builds this only inspects `automater_home` and `shared_dir`,
/// skipping global OS registry/application scans so tests remain 100% deterministic.
pub fn detect_lite_install(automater_home: &Path, shared_dir: &Path, now: SystemTime) -> LitePresence {
    detect_lite_install_with_os(automater_home, shared_dir, now, !cfg!(test))
}

/// Same as [`detect_lite_install`], with explicit control over whether global OS
/// installation probes (Registry / `/Applications` / `xdg-mime`) run.
pub fn detect_lite_install_with_os(
    automater_home: &Path,
    shared_dir: &Path,
    now: SystemTime,
    probe_os: bool,
) -> LitePresence {
    if lite_endpoint_running(automater_home, now) {
        return LitePresence::Running;
    }
    if app_wake_lite_executable(shared_dir).is_some() {
        return LitePresence::Installed;
    }
    if probe_os && os_lite_installed() {
        return LitePresence::Installed;
    }
    LitePresence::Absent
}

fn lite_endpoint_running(automater_home: &Path, now: SystemTime) -> bool {
    let Some(bytes) = small_file(&automater_home.join(LITE_ENDPOINT_FILE)) else {
        return false;
    };
    if from_lite_endpoint(&bytes, now, process_alive).is_none() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        return lite_endpoint_health_ok(&bytes, LITE_HEALTH_TIMEOUT);
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// Validates that a Lite endpoint JSON carries a valid loopback `http://127.0.0.1:`
/// URL and responds `2xx` to `GET /health` within `timeout`. Missing or non-loopback
/// URLs fail closed (never bypassed).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn lite_endpoint_health_ok(bytes: &[u8], timeout: Duration) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some(url) = value.get("url").and_then(Value::as_str) else {
        return false;
    };
    loopback_health_ok(url, timeout)
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Reads `<shared_dir>/app-wake/lite.json` and returns a validated executable
/// file path from `executable`, `path`, or `exe` when that file exists on disk
/// and is executable.
pub fn app_wake_lite_executable(shared_dir: &Path) -> Option<PathBuf> {
    let bytes = small_file(&shared_dir.join(LITE_APP_WAKE_FILE))?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let raw = value
        .get("executable")
        .or_else(|| value.get("path"))
        .or_else(|| value.get("exe"))
        .and_then(Value::as_str)?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    is_executable_file(&path).then_some(path)
}

/// Strict loopback-only `GET /health` check for `http://127.0.0.1:<port>`.
/// Reads the status line in a bounded loop until `\r\n`, EOF, or `timeout`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn loopback_health_ok(url: &str, timeout: Duration) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let port_str = rest.split('/').next().unwrap_or("");
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    if port == 0 {
        return false;
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = std::time::Instant::now() + timeout;
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(timeout));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = Vec::with_capacity(64);
    let mut chunk = [0u8; 64];
    while buf.len() < 256 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(2).any(|w| w == b"\r\n") {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let head = std::str::from_utf8(&buf).unwrap_or("");
    head.starts_with("HTTP/1.1 2") || head.starts_with("HTTP/1.0 2")
}

/// Extracts the executable path from a Windows URL-handler command line
/// (strips surrounding quotes and trailing `%1` / arguments).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn extract_command_executable(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let end = after_quote.find('"')?;
        let exe = after_quote[..end].trim();
        return (!exe.is_empty()).then_some(exe);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let end = idx + 4;
        if trimmed.len() == end
            || trimmed[end..].starts_with(char::is_whitespace)
        {
            return Some(&trimmed[..end]);
        }
    }
    trimmed.split_whitespace().next().filter(|part| !part.is_empty())
}

#[cfg(windows)]
fn os_lite_installed() -> bool {
    use std::ffi::c_void;
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ,
                RRF_RT_REG_SZ,
            },
        },
    };
    let subkey = HSTRING::from("Software\\Classes\\automater-lite\\shell\\open\\command");
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let query = |root: HKEY| -> Option<String> {
        let mut size: u32 = 0;
        // SAFETY: `RegGetValueW` queries the buffer size for the default value of a read-only registry key.
        let status = unsafe {
            RegGetValueW(root, &subkey, PCWSTR::null(), flags, None, None, Some(&mut size))
        };
        if status != ERROR_SUCCESS || size < 2 || size > MAX_BYTES as u32 || size % 2 != 0 {
            return None;
        }
        let mut buf = vec![0u16; (size / 2) as usize];
        // SAFETY: `buf` holds `size` bytes as reported by `RegGetValueW`.
        let status = unsafe {
            RegGetValueW(
                root,
                &subkey,
                PCWSTR::null(),
                flags,
                None,
                Some(buf.as_mut_ptr().cast::<c_void>()),
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let units = (size as usize / 2).min(buf.len());
        let end = buf[..units].iter().position(|&unit| unit == 0).unwrap_or(units);
        Some(String::from_utf16_lossy(&buf[..end]))
    };
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(query)
        .any(|command| extract_command_executable(&command).is_some_and(|exe| Path::new(exe).is_file()))
}

#[cfg(target_os = "macos")]
fn os_lite_installed() -> bool {
    if Path::new("/Applications/Automater Lite.app").exists() {
        return true;
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join("Applications").join("Automater Lite.app"))
        .is_some_and(|bundle| bundle.exists())
}

#[cfg(target_os = "linux")]
fn os_lite_installed() -> bool {
    use std::process::{Command, Stdio};
    if is_executable_file(Path::new("/usr/bin/automater-lite")) {
        return true;
    }
    let Ok(mut child) = Command::new("xdg-mime")
        .args(["query", "default", "x-scheme-handler/automater-lite"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return false;
                }
                let mut stdout = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                return !stdout.trim().is_empty();
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn os_lite_installed() -> bool {
    false
}

/// Locates an installed Automater Desktop executable or app bundle via standard OS paths.
#[cfg(windows)]
pub fn os_desktop_executable() -> Option<PathBuf> {
    use std::ffi::c_void;
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ,
                RRF_RT_REG_SZ,
            },
        },
    };
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let base = PathBuf::from(local);
        for rel in [
            "Programs\\Automater\\Automater.exe",
            "Programs\\automater-desktop\\Automater.exe",
            "Automater\\Automater.exe",
        ] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(pf) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(pf).join("Automater").join("Automater.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let subkey = HSTRING::from("Software\\Classes\\automater\\shell\\open\\command");
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let query = |root: HKEY| -> Option<String> {
        let mut size: u32 = 0;
        let status = unsafe {
            RegGetValueW(root, &subkey, PCWSTR::null(), flags, None, None, Some(&mut size))
        };
        if status != ERROR_SUCCESS || size < 2 || size > MAX_BYTES as u32 || size % 2 != 0 {
            return None;
        }
        let mut buf = vec![0u16; (size / 2) as usize];
        let status = unsafe {
            RegGetValueW(
                root,
                &subkey,
                PCWSTR::null(),
                flags,
                None,
                Some(buf.as_mut_ptr().cast::<c_void>()),
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let units = (size as usize / 2).min(buf.len());
        let end = buf[..units].iter().position(|&unit| unit == 0).unwrap_or(units);
        Some(String::from_utf16_lossy(&buf[..end]))
    };
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .filter_map(query)
        .find_map(|command| {
            let exe = extract_command_executable(&command)?;
            let path = PathBuf::from(exe);
            path.is_file().then_some(path)
        })
}

#[cfg(target_os = "macos")]
pub fn os_desktop_executable() -> Option<PathBuf> {
    let sys = PathBuf::from("/Applications/Automater.app");
    if sys.exists() {
        return Some(sys);
    }
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join("Applications").join("Automater.app"))
        .filter(|bundle| bundle.exists())
}

#[cfg(target_os = "linux")]
pub fn os_desktop_executable() -> Option<PathBuf> {
    for candidate in [
        "/usr/bin/automater",
        "/usr/bin/automater-desktop",
        "/opt/Automater/automater",
    ] {
        let path = PathBuf::from(candidate);
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    None
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn os_desktop_executable() -> Option<PathBuf> {
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use std::fs;

    /// A pid no process has.
    pub(crate) const DEAD_PID: u32 = 4_294_967_294;

    /// Lite's endpoint file, as Lite writes it, under `automater_home`.
    pub(crate) fn write_lite(automater_home: &Path, pid: u32, at: SystemTime) {
        let path = automater_home.join(LITE_ENDPOINT_FILE);
        fs::create_dir_all(path.parent().expect("endpoints dir")).expect("endpoints dir");
        fs::write(&path, lite_json(pid, at)).expect("lite.json");
    }

    fn lite_json(pid: u32, at: SystemTime) -> Vec<u8> {
        let updated_at = OffsetDateTime::from(at).format(&Rfc3339).expect("rfc3339");
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "app": "lite", "url": "http://127.0.0.1:45733", "token": "lite-token",
            "pid": pid, "deviceId": "", "updatedAt": updated_at
        }))
        .expect("json")
    }

    /// Desktop's heartbeat, as Desktop writes it, in the shared dir `shared`.
    pub(crate) fn write_desktop(shared: &Path, at: SystemTime) {
        fs::create_dir_all(shared).expect("shared");
        fs::write(shared.join(DESKTOP_HEARTBEAT_FILE), desktop_json(at)).expect("heartbeat");
    }

    fn desktop_json(at: SystemTime) -> Vec<u8> {
        let ms = at.duration_since(UNIX_EPOCH).expect("after 1970").as_millis() as u64;
        serde_json::to_vec(&serde_json::json!({
            "updatedAtMs": ms, "updatedAt": "2026-11-13T12:00:00.000Z",
            "sourceEnvironment": "packaged", "archiveOwner": "lite"
        }))
        .expect("json")
    }

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    const LITE: Presence = Presence { app: Ranked::Lite, pid: Some(4_242) };
    const DESKTOP: Presence = Presence { app: Ranked::Desktop, pid: None };

    #[test]
    fn a_live_lease_proves_lite_and_desktop_and_an_expired_one_does_not() {
        let now = SystemTime::now();
        let lite = |age: Duration| from_lite_endpoint(&lite_json(4_242, now - age), now, |_| true);
        assert_eq!(lite(Duration::ZERO), Some(LITE));
        assert_eq!(lite(seconds(11 * 60)), Some(LITE), "Lite rewrites it every 5 min");
        assert_eq!(lite(seconds(13 * 60)), None, "expired");
        assert_eq!(from_lite_endpoint(&lite_json(4_242, now + seconds(5)), now, |_| true), None, "from the future");

        let desktop = |age: Duration| from_desktop_heartbeat(&desktop_json(now - age), now);
        assert_eq!(desktop(Duration::ZERO), Some(DESKTOP));
        assert_eq!(desktop(seconds(19)), Some(DESKTOP), "Desktop beats every 5 s");
        assert_eq!(desktop(seconds(21)), None, "expired");
        assert_eq!(from_desktop_heartbeat(&desktop_json(now + Duration::from_millis(500)), now), Some(DESKTOP));
        assert_eq!(from_desktop_heartbeat(&desktop_json(now + seconds(5)), now), None, "from the future");
    }

    #[test]
    fn lites_file_counts_only_with_its_name_a_live_pid_and_a_readable_time() {
        let now = SystemTime::now();
        let live = |value: serde_json::Value| from_lite_endpoint(&serde_json::to_vec(&value).expect("json"), now, |_| true);
        let at = OffsetDateTime::from(now).format(&Rfc3339).expect("rfc3339");
        assert_eq!(live(serde_json::json!({ "app": "lite", "pid": 4_242, "updatedAt": at })), Some(LITE));
        assert_eq!(live(serde_json::json!({ "app": "desktop", "pid": 4_242, "updatedAt": at })), None);
        assert_eq!(live(serde_json::json!({ "app": "lite", "pid": 0, "updatedAt": at })), None);
        assert_eq!(live(serde_json::json!({ "app": "lite", "pid": -1, "updatedAt": at })), None);
        assert_eq!(live(serde_json::json!({ "app": "lite", "pid": 4_242 })), None, "no time is no proof");
        assert_eq!(live(serde_json::json!({ "app": "lite", "pid": 4_242, "updatedAt": "yesterday" })), None);
        assert_eq!(live(serde_json::json!({ "app": "lite", "updatedAt": at })), None);
        assert_eq!(from_lite_endpoint(&lite_json(4_242, now), now, |_| false), None, "a dead pid");
        assert_eq!(from_desktop_heartbeat(br#"{"updatedAtMs":"soon"}"#, now), None);
        assert_eq!(from_desktop_heartbeat(br#"{"updatedAtMs":18446744073709551615}"#, now), None);
    }

    #[test]
    fn missing_and_unreadable_files_prove_nothing() {
        let scratch = Scratch::new("presence-missing");
        let (home, shared) = (scratch.0.join("home"), scratch.0.join("shared"));
        let heartbeat = shared.join(DESKTOP_HEARTBEAT_FILE);
        let now = SystemTime::now();
        assert!(read(&home, &heartbeat, now).is_empty(), "missing");

        let lite = home.join(LITE_ENDPOINT_FILE);
        fs::create_dir_all(lite.parent().expect("dir")).expect("dir");
        fs::create_dir_all(&shared).expect("shared");
        for torn in [&b"{ \"app\": \"lite\", \"pid\""[..], &[0u8; 64][..], b"[]", b""] {
            fs::write(&lite, torn).expect("torn");
            fs::write(&heartbeat, torn).expect("torn");
            assert!(read(&home, &heartbeat, now).is_empty(), "{torn:?}");
        }
        // Not a file at all, or far too big to be the app's.
        fs::remove_file(&heartbeat).expect("remove");
        fs::create_dir_all(&heartbeat).expect("a directory");
        let mut big = lite_json(std::process::id(), now);
        big.resize(MAX_BYTES as usize + 1, b' ');
        fs::write(&lite, big).expect("big");
        assert!(read(&home, &heartbeat, now).is_empty());
    }

    #[test]
    fn core_alone_proves_nothing() {
        // What Core keeps in the shared dir while it runs alone: it hosts the
        // tray (whose state says `lite`, under a live lease) and its daemon.
        let scratch = Scratch::new("presence-core");
        let (home, shared) = (scratch.0.join("home"), scratch.0.join("shared"));
        let now = SystemTime::now();
        let now_ms = now.duration_since(UNIX_EPOCH).expect("after 1970").as_millis() as u64;
        fs::create_dir_all(&shared).expect("shared");
        let tray = serde_json::json!({ "owner": "lite", "generation": 3, "updatedAtMs": now_ms, "leaseExpiresAtMs": now_ms + 7_000 });
        fs::write(shared.join("tray-owner-state.json"), tray.to_string()).expect("tray state");
        let daemon = serde_json::json!({ "pid": std::process::id(), "updatedAt": OffsetDateTime::from(now).format(&Rfc3339).expect("rfc3339") });
        fs::write(shared.join("daemon.json"), daemon.to_string()).expect("daemon");
        assert!(read(&home, &shared.join(DESKTOP_HEARTBEAT_FILE), now).is_empty());
    }

    #[test]
    fn lite_and_desktop_are_read_from_their_files_lite_first() {
        let scratch = Scratch::new("presence-both");
        let (home, shared) = (scratch.0.join("home"), scratch.0.join("shared"));
        let heartbeat = shared.join(DESKTOP_HEARTBEAT_FILE);
        let now = SystemTime::now();
        write_desktop(&shared, now - seconds(3));
        assert_eq!(read(&home, &heartbeat, now), [DESKTOP]);
        write_lite(&home, std::process::id(), now - seconds(240));
        let lite = Presence { app: Ranked::Lite, pid: Some(std::process::id()) };
        assert_eq!(read(&home, &heartbeat, now), [lite, DESKTOP]);
        // Force-killed: the file stays behind, its process does not (macOS
        // goes by the file's age alone).
        write_lite(&home, DEAD_PID, now);
        if cfg!(any(windows, target_os = "linux")) {
            assert_eq!(read(&home, &heartbeat, now), [DESKTOP]);
        }
        // Desktop stopped and removed its heartbeat.
        fs::remove_file(&heartbeat).expect("stop");
        write_lite(&home, std::process::id(), now);
        assert_eq!(read(&home, &heartbeat, now), [lite]);
    }

    #[test]
    fn detects_running_installed_and_absent_automater_core() {
        let scratch = Scratch::new("presence-core-detect");
        let shared = scratch.0.join("shared");
        fs::create_dir_all(&shared).expect("shared");

        // 1. Absent when neither daemon.json nor sidecar exists.
        let absent = detect_core_presence_with(&shared, &shared, false, |_| true, |_| true);
        assert_eq!(absent.state, LitePresence::Absent);

        // 2. Running when daemon.json names a live PID and reachable loopback port.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let daemon = serde_json::json!({
            "pid": std::process::id(),
            "port": port,
            "protocolVersion": "1.0.0",
            "capabilities": ["computer-control.v1", "archive.query.v2", "usage.collect.v1", "voice.engine.v1"]
        });
        fs::write(shared.join(CORE_DAEMON_FILE), daemon.to_string()).expect("write daemon.json");
        let running = detect_core_presence(&shared, &shared, false);
        assert_eq!(running.state, LitePresence::Running);
        assert_eq!(running.pid, Some(std::process::id()));
        assert_eq!(running.port, Some(port));
        assert_eq!(running.capabilities_count, 4);
        assert!(running.has_computer_control && running.has_archive && running.has_usage && running.has_voice_engine);
        drop(listener);

        // 3. Stale PID or unreachable port never reports Running.
        let dead = detect_core_presence_with(&shared, &shared, false, |_| false, |_| true);
        assert_eq!(dead.state, LitePresence::Absent);
        let closed = detect_core_presence_with(&shared, &shared, false, |_| true, |_| false);
        assert_eq!(closed.state, LitePresence::Absent);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn this_process_is_alive_and_a_dead_pid_is_not() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(DEAD_PID));
    }

    #[test]
    fn detect_lite_install_distinguishes_running_installed_and_absent() {
        let scratch = Scratch::new("lite-install");
        let (home, shared) = (scratch.0.join("home"), scratch.0.join("shared"));
        let now = SystemTime::now();
        assert_eq!(detect_lite_install(&home, &shared, now), LitePresence::Absent);

        // An app-wake file pointing to a missing executable does not count.
        let wake = shared.join(LITE_APP_WAKE_FILE);
        fs::create_dir_all(wake.parent().expect("wake dir")).expect("wake dir");
        fs::write(&wake, serde_json::json!({ "executable": scratch.0.join("missing-lite") }).to_string())
            .expect("write missing wake");
        assert_eq!(detect_lite_install(&home, &shared, now), LitePresence::Absent);

        // Non-executable file on Unix must NOT count as installed.
        let fake_exe = scratch.0.join("automater-lite-bin");
        fs::write(&fake_exe, b"bin").expect("fake exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake_exe, fs::Permissions::from_mode(0o644)).expect("non-exec");
            fs::write(&wake, serde_json::json!({ "executable": fake_exe }).to_string()).expect("write wake");
            assert_eq!(detect_lite_install(&home, &shared, now), LitePresence::Absent);
            fs::set_permissions(&fake_exe, fs::Permissions::from_mode(0o755)).expect("exec");
        }
        // Once the executable has execute permission, Lite reports Installed (supporting executable/path/exe).
        for key in ["executable", "path", "exe"] {
            fs::write(&wake, serde_json::json!({ key: fake_exe }).to_string()).expect("write wake");
            assert_eq!(detect_lite_install(&home, &shared, now), LitePresence::Installed, "{key}");
            assert_eq!(app_wake_lite_executable(&shared).as_deref(), Some(fake_exe.as_path()));
        }

        // A live endpoint promotes Lite to Running (bind a loopback health server for macOS too).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 128];
                let _ = stream.read(&mut req);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        let updated_at = OffsetDateTime::from(now).format(&Rfc3339).expect("rfc3339");
        let endpoint_path = home.join(LITE_ENDPOINT_FILE);
        fs::create_dir_all(endpoint_path.parent().expect("dir")).expect("dir");
        fs::write(
            &endpoint_path,
            serde_json::json!({
                "version": 1,
                "app": "lite",
                "url": format!("http://127.0.0.1:{port}"),
                "token": "tok",
                "pid": std::process::id(),
                "updatedAt": updated_at
            })
            .to_string(),
        )
        .expect("write lite endpoint");
        assert_eq!(detect_lite_install(&home, &shared, now), LitePresence::Running);
        drop(server);
    }

    #[test]
    fn loopback_health_only_accepts_2xx_on_loopback_and_handles_fragmented_reads() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 128];
                let _ = stream.read(&mut buf);
                // Fragment status line across two writes to verify bounded loop reading.
                let _ = stream.write_all(b"HTTP/");
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(15));
                let _ = stream.write_all(b"1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        assert!(loopback_health_ok(&format!("http://127.0.0.1:{port}"), Duration::from_millis(500)));
        let _ = server.join();
        assert!(!loopback_health_ok("https://example.com:443", Duration::from_millis(50)));
        assert!(!loopback_health_ok("http://127.0.0.1:0", Duration::from_millis(50)));
        // Missing URL fails closed rather than bypassing health check.
        assert!(!lite_endpoint_health_ok(br#"{"app":"lite","pid":123}"#, LITE_HEALTH_TIMEOUT));
        assert!(!lite_endpoint_health_ok(br#"{"app":"lite","url":"https://evil.test"}"#, LITE_HEALTH_TIMEOUT));
    }

    #[test]
    fn command_executable_extraction_handles_quoted_and_unquoted_paths() {
        assert_eq!(
            extract_command_executable(r#""C:\Program Files\Automater Lite\automater-lite.exe" "%1""#),
            Some(r"C:\Program Files\Automater Lite\automater-lite.exe")
        );
        assert_eq!(
            extract_command_executable(r"C:\Program Files\Automater Lite\automater-lite.exe %1"),
            Some(r"C:\Program Files\Automater Lite\automater-lite.exe")
        );
        assert_eq!(extract_command_executable("/usr/bin/automater-lite %u"), Some("/usr/bin/automater-lite"));
        assert_eq!(extract_command_executable("   "), None);
    }

    #[test]
    fn detect_desktop_install_distinguishes_running_installed_and_absent() {
        let scratch = Scratch::new("desktop-install");
        let shared = scratch.0.join("shared");
        let heartbeat = shared.join(DESKTOP_HEARTBEAT_FILE);
        let now = SystemTime::now();
        assert_eq!(detect_desktop_install(&shared, &heartbeat, now), LitePresence::Absent);

        let fake_exe = scratch.0.join("automater-desktop-bin");
        fs::write(&fake_exe, b"bin").expect("fake exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake_exe, fs::Permissions::from_mode(0o755)).expect("exec");
        }
        let wake = shared.join(DESKTOP_APP_WAKE_FILE);
        fs::create_dir_all(wake.parent().expect("wake dir")).expect("wake dir");
        fs::write(&wake, serde_json::json!({ "executable": fake_exe }).to_string())
            .expect("write desktop wake");
        assert_eq!(detect_desktop_install(&shared, &heartbeat, now), LitePresence::Installed);

        write_desktop(&shared, now - seconds(3));
        assert_eq!(detect_desktop_install(&shared, &heartbeat, now), LitePresence::Running);
    }
}
