// SPDX-License-Identifier: MPL-2.0
//! Automater Lite and Automater Desktop outrank Mini for dictation (decided
//! 2026-11-13). Whether either runs is read from a file each keeps
//! rewriting; Mini only reads them. A file being there proves nothing: Lite's
//! must be recent and name a live process, Desktop's heartbeat must be
//! fresh. Automater Core writes neither, so Core alone never counts.

use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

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

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn this_process_is_alive_and_a_dead_pid_is_not() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(DEAD_PID));
    }
}
