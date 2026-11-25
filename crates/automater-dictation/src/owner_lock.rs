//! `dictation-owner.lock`: the one machine-wide dictation (microphone) seat
//! every Automater app shares. Same rule as Desktop's
//! `dictation-owner-service.ts`; change both together. The file name, JSON
//! shape, stale timeout and heartbeat interval are a cross-app contract.
//!
//! First claim = synced exclusive create; rewrites go through
//! `write_atomically`. A dead owner pid or a heartbeat older than its stale
//! timeout is stale. An unparseable lock (torn, NUL-filled, unknown schema)
//! is claimable once its mtime is more than the stale timeout from now
//! either way, else [`DictationOwner::Ambiguous`].

mod platform;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub const DICTATION_OWNER_LOCK_FILE: &str = "dictation-owner.lock";
pub const STALE_TIMEOUT_MS: u64 = 30_000;
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const PROCESS_LIVENESS_CACHE_TTL: Duration = Duration::from_secs(10);

/// How an app names itself in the lock: `app_id` decides ownership (with the
/// pid), `owner_label` is what other apps show the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AppIdentity {
    pub app_id: &'static str,
    pub owner_label: &'static str,
}

/// Shared-state directories: writes go to `write_dir`; reads take the first
/// of `read_dirs` holding the file, else `write_dir`.
#[derive(Clone, Debug)]
pub struct SharedPaths {
    pub write_dir: PathBuf,
    pub read_dirs: Vec<PathBuf>,
}

impl SharedPaths {
    pub fn write_path(&self, file_name: &str) -> PathBuf {
        self.write_dir.join(file_name)
    }

    pub fn read_path(&self, file_name: &str) -> PathBuf {
        self.read_dirs
            .iter()
            .map(|dir| dir.join(file_name))
            .find(|path| path.exists())
            .unwrap_or_else(|| self.write_path(file_name))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DictationOwner {
    ThisApp,
    Foreign,
    None,
    Ambiguous,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationOwnerLock {
    pub version: u8,
    pub app_id: String,
    pub owner_label: Option<String>,
    pub pid: u32,
    pub started_at: String,
    pub heartbeat_at: String,
    pub stale_timeout_ms: Option<u64>,
    pub takeover_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DictationOwnerStatus {
    pub lock_path: String,
    pub current_owner: Option<DictationOwnerLock>,
    pub owned_by_this_app: bool,
    pub stale: bool,
    pub can_takeover: bool,
    pub heartbeat_active: bool,
    pub message: Option<String>,
}

struct OwnerHeartbeatRuntime {
    shutdown: Arc<AtomicBool>,
    lock_path: PathBuf,
}

/// This app's seat at the lock: its identity and the heartbeat that keeps a
/// lock it holds fresh. `on_beat` runs on the heartbeat thread after each
/// rewrite, with the beat count.
pub struct OwnerSeat {
    identity: AppIdentity,
    on_beat: Arc<dyn Fn(u64) + Send + Sync>,
    owner_runtime: Mutex<Option<OwnerHeartbeatRuntime>>,
}

impl OwnerSeat {
    pub fn new(identity: AppIdentity) -> Self {
        Self::with_beat_hook(identity, |_| {})
    }

    pub fn with_beat_hook(
        identity: AppIdentity,
        on_beat: impl Fn(u64) + Send + Sync + 'static,
    ) -> Self {
        Self {
            identity,
            on_beat: Arc::new(on_beat),
            owner_runtime: Mutex::new(None),
        }
    }

    pub fn identity(&self) -> AppIdentity {
        self.identity
    }

    /// The lock names this app and this process.
    pub fn owns(&self, lock: &DictationOwnerLock) -> bool {
        is_owned_by(self.identity, lock)
    }

    /// Who holds the seat now. Keeps the heartbeat running while this app
    /// holds it and stops it otherwise.
    pub fn owner_at(&self, shared_state: &SharedPaths) -> Result<DictationOwner> {
        let lock_path = shared_state.read_path(DICTATION_OWNER_LOCK_FILE);
        let lock = match read_owner_lock(&lock_path) {
            OwnerLockRead::Valid(lock) => lock,
            OwnerLockRead::Missing => {
                self.stop_heartbeat();
                return Ok(DictationOwner::None);
            }
            OwnerLockRead::Unreadable => {
                self.stop_heartbeat();
                return Ok(if unreadable_lock_is_stale(&lock_path) {
                    DictationOwner::None
                } else {
                    DictationOwner::Ambiguous
                });
            }
        };
        if self.owns(&lock) {
            if !self.heartbeat_active() {
                self.start_heartbeat(lock_path)?;
            }
            return Ok(DictationOwner::ThisApp);
        }
        self.stop_heartbeat();
        if is_lock_stale(&lock) {
            Ok(DictationOwner::None)
        } else {
            Ok(DictationOwner::Foreign)
        }
    }

    /// Claims a free or stale seat; a live owner or an ambiguous lock wins.
    pub fn claim_at(&self, shared_state: &SharedPaths, reason: &str) -> Result<DictationOwner> {
        match self.owner_at(shared_state)? {
            DictationOwner::ThisApp => return Ok(DictationOwner::ThisApp),
            DictationOwner::Foreign => return Ok(DictationOwner::Foreign),
            DictationOwner::Ambiguous => return Ok(DictationOwner::Ambiguous),
            DictationOwner::None => {}
        }

        fs::create_dir_all(&shared_state.write_dir).with_context(|| {
            format!(
                "create shared voice state {}",
                shared_state.write_dir.display()
            )
        })?;
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        let now = now_rfc3339()?;
        let claim = DictationOwnerLock {
            version: 1,
            app_id: self.identity.app_id.to_string(),
            owner_label: Some(self.identity.owner_label.to_string()),
            pid: process::id(),
            started_at: now.clone(),
            heartbeat_at: now,
            stale_timeout_ms: Some(STALE_TIMEOUT_MS),
            takeover_reason: Some(reason.to_string()),
        };
        // Re-read immediately before writing to avoid clobbering an owner that
        // heartbeated, or a claim being written, since the check above.
        match read_owner_lock(&lock_path) {
            OwnerLockRead::Valid(existing) => {
                if self.owns(&existing) {
                    if !self.heartbeat_active() {
                        self.start_heartbeat(lock_path)?;
                    }
                    return Ok(DictationOwner::ThisApp);
                }
                if !is_lock_stale(&existing) {
                    return Ok(DictationOwner::Foreign);
                }
                write_lock(&lock_path, &claim)?;
            }
            OwnerLockRead::Unreadable if !unreadable_lock_is_stale(&lock_path) => {
                return Ok(DictationOwner::Ambiguous);
            }
            OwnerLockRead::Unreadable => write_lock(&lock_path, &claim)?,
            OwnerLockRead::Missing => {
                if !create_lock_exclusive(&lock_path, &claim, self.identity)? {
                    return self.owner_at(shared_state);
                }
            }
        }
        self.start_heartbeat(lock_path)?;
        Ok(DictationOwner::ThisApp)
    }

    /// The user's explicit Take over: writes this app's lock whoever holds
    /// the seat, then heartbeats it.
    pub fn take_over_at(&self, shared_state: &SharedPaths, reason: &str) -> Result<()> {
        fs::create_dir_all(&shared_state.write_dir)?;
        let started_at = now_rfc3339()?;
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        write_lock(
            &lock_path,
            &DictationOwnerLock {
                version: 1,
                app_id: self.identity.app_id.to_string(),
                owner_label: Some(self.identity.owner_label.to_string()),
                pid: process::id(),
                started_at,
                heartbeat_at: now_rfc3339()?,
                stale_timeout_ms: Some(STALE_TIMEOUT_MS),
                takeover_reason: Some(reason.to_string()),
            },
        )?;
        self.start_heartbeat(lock_path)
    }

    /// Stops the heartbeat and removes the lock if this app holds it.
    pub fn release_at(&self, shared_state: &SharedPaths) -> Result<()> {
        self.stop_heartbeat();
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        if read_lock(&lock_path)
            .as_ref()
            .map(|lock| self.owns(lock))
            .unwrap_or(false)
        {
            fs::remove_file(&lock_path).with_context(|| {
                format!(
                    "remove {} voice owner lock {}",
                    self.identity.owner_label,
                    lock_path.display()
                )
            })?;
        }
        Ok(())
    }

    /// App exit: stops the heartbeat and removes the lock it was keeping, if
    /// this app still holds it.
    pub fn shutdown(&self) {
        let runtime = self
            .owner_runtime
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(runtime) = runtime {
            runtime.shutdown.store(true, Ordering::SeqCst);
            if read_lock(&runtime.lock_path)
                .as_ref()
                .map(|lock| self.owns(lock))
                .unwrap_or(false)
            {
                let _ = fs::remove_file(&runtime.lock_path);
            }
        }
    }

    pub fn start_heartbeat(&self, lock_path: PathBuf) -> Result<()> {
        let mut guard = self
            .owner_runtime
            .lock()
            .map_err(|_| anyhow::anyhow!("voice owner runtime lock poisoned"))?;
        if guard.is_some() {
            return Ok(());
        }
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = shutdown.clone();
        let thread_lock_path = lock_path.clone();
        let identity = self.identity;
        let on_beat = Arc::clone(&self.on_beat);
        thread::Builder::new()
            .name("voice-owner-heartbeat".into())
            .spawn(move || {
                let mut beat: u64 = 0;
                loop {
                    thread::sleep(HEARTBEAT_INTERVAL);
                    if thread_shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some(mut lock) = read_lock(&thread_lock_path) else {
                        break;
                    };
                    if !is_owned_by(identity, &lock) {
                        break;
                    }
                    if let Ok(next_heartbeat) = now_rfc3339() {
                        lock.heartbeat_at = next_heartbeat;
                        lock.stale_timeout_ms = Some(STALE_TIMEOUT_MS);
                        let _ = write_lock(&thread_lock_path, &lock);
                    }
                    beat += 1;
                    on_beat(beat);
                }
            })
            .with_context(|| format!("spawn {} voice owner heartbeat", identity.owner_label))?;
        *guard = Some(OwnerHeartbeatRuntime {
            shutdown,
            lock_path,
        });
        Ok(())
    }

    pub fn stop_heartbeat(&self) {
        if let Ok(mut guard) = self.owner_runtime.lock() {
            if let Some(runtime) = guard.take() {
                runtime.shutdown.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn heartbeat_active(&self) -> bool {
        self.owner_runtime
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    /// What the seat tells the user about `lock`.
    pub fn status(
        &self,
        lock_path: &Path,
        lock: Option<DictationOwnerLock>,
        heartbeat_active: bool,
    ) -> DictationOwnerStatus {
        let stale = lock.as_ref().map(is_lock_stale).unwrap_or(false);
        let owned_by_this_app = lock.as_ref().map(|lock| self.owns(lock)).unwrap_or(false);
        let can_takeover = lock.is_none() || owned_by_this_app || stale;
        let message = match (&lock, owned_by_this_app, stale) {
            // Nothing to tell anyone: the seat is free, and a take takes it.
            (None, _, _) => None,
            (Some(lock), true, _) => Some(format!(
                "{} owns dictation on this machine.",
                lock.owner_label.as_deref().unwrap_or(&lock.app_id)
            )),
            (Some(lock), false, true) => Some(format!(
                "{} has a stale dictation lock that can be recovered.",
                lock.owner_label.as_deref().unwrap_or(&lock.app_id)
            )),
            (Some(lock), false, false) => Some(format!(
                "{} currently owns dictation.",
                lock.owner_label.as_deref().unwrap_or(&lock.app_id)
            )),
        };
        DictationOwnerStatus {
            lock_path: display_path(lock_path),
            current_owner: lock,
            owned_by_this_app,
            stale,
            can_takeover,
            heartbeat_active,
            message,
        }
    }
}

fn is_owned_by(identity: AppIdentity, lock: &DictationOwnerLock) -> bool {
    lock.app_id == identity.app_id && lock.pid == process::id()
}

/// What `dictation-owner.lock` holds.
enum OwnerLockRead {
    Missing,
    Valid(DictationOwnerLock),
    /// Present but not a lock: a torn write, NUL fill or unknown schema.
    Unreadable,
}

fn read_owner_lock(path: &Path) -> OwnerLockRead {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_or(OwnerLockRead::Unreadable, OwnerLockRead::Valid),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => OwnerLockRead::Missing,
        Err(_) => OwnerLockRead::Unreadable,
    }
}

/// The lock at `path`, or `None` when it is missing or unreadable.
pub fn read_lock(path: &Path) -> Option<DictationOwnerLock> {
    match read_owner_lock(path) {
        OwnerLockRead::Valid(lock) => Some(lock),
        OwnerLockRead::Missing | OwnerLockRead::Unreadable => None,
    }
}

/// Shared with Desktop (`dictation-owner-service.ts` `isUnreadableLockStale`):
/// a live owner rewrites its lock every heartbeat, so an unreadable lock whose
/// mtime is more than the stale timeout from now, either way, has no live
/// writer. Closer than that it may be a claim still being written, so it
/// stays ambiguous.
fn unreadable_lock_is_stale(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            let now = SystemTime::now();
            let distance = now
                .duration_since(modified)
                .unwrap_or_else(|ahead| ahead.duration());
            distance > Duration::from_millis(STALE_TIMEOUT_MS)
        })
}

/// First claim: exclusive create, synced before it returns. `false` when
/// another app's lock got there first.
fn create_lock_exclusive(
    path: &Path,
    lock: &DictationOwnerLock,
    identity: AppIdentity,
) -> Result<bool> {
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "create {} voice owner lock {}",
                    identity.owner_label,
                    path.display()
                )
            })
        }
    };
    file.write_all(&serde_json::to_vec_pretty(lock)?)
        .and_then(|()| file.sync_all())
        .with_context(|| {
            format!(
                "create {} voice owner lock {}",
                identity.owner_label,
                path.display()
            )
        })?;
    Ok(true)
}

fn write_lock(path: &Path, lock: &DictationOwnerLock) -> Result<()> {
    // Temp + fsync + replace: an unclean shutdown leaves the old lock or the
    // new one, never a torn one.
    platform::write_atomically(path, &serde_json::to_vec_pretty(lock)?)
        .with_context(|| format!("write owner lock {}", path.display()))
}

#[derive(Clone, Copy)]
struct ProcessLivenessCacheEntry {
    checked_at: Instant,
    running: bool,
}

static PROCESS_LIVENESS_CACHE: OnceLock<Mutex<HashMap<u32, ProcessLivenessCacheEntry>>> =
    OnceLock::new();

fn process_is_running_cached(pid: u32) -> bool {
    let now = Instant::now();
    let cache = PROCESS_LIVENESS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(&pid) {
            if now.duration_since(entry.checked_at) < PROCESS_LIVENESS_CACHE_TTL {
                return entry.running;
            }
        }
    }

    let running = platform::process_is_running(pid);
    if let Ok(mut guard) = cache.lock() {
        guard.retain(|_, entry| now.duration_since(entry.checked_at) < PROCESS_LIVENESS_CACHE_TTL);
        guard.insert(
            pid,
            ProcessLivenessCacheEntry {
                checked_at: now,
                running,
            },
        );
    }
    running
}

/// A dead owner pid, an unparseable heartbeat, or a heartbeat older than the
/// lock's own stale timeout (default [`STALE_TIMEOUT_MS`]).
pub fn is_lock_stale(lock: &DictationOwnerLock) -> bool {
    // Dead owner process → always stale. Heartbeat alone is not enough: a
    // force-killed Lite stops writing the lock, but a concurrent start within
    // `staleTimeoutMs` previously treated the corpse as Foreign and skipped
    // global-shortcut registration (MASTER-PC 2026-08-05: Ctrl+Alt+Space dead
    // while lock still named a dead automater-companion pid).
    // Cache the expensive Windows OpenProcess probe. A process that dies just
    // after a live result is rechecked within 10s (plus the 2s owner monitor),
    // keeping dead-lock healing inside the ~15s correctness bound.
    if !process_is_running_cached(lock.pid) {
        return true;
    }
    let Ok(heartbeat_at) = OffsetDateTime::parse(&lock.heartbeat_at, &Rfc3339) else {
        return true;
    };
    let age_ms = (OffsetDateTime::now_utc() - heartbeat_at).whole_milliseconds();
    age_ms > i128::from(lock.stale_timeout_ms.unwrap_or(STALE_TIMEOUT_MS))
}

fn now_rfc3339() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .context("format RFC3339 timestamp")
}

fn display_path(path: &Path) -> String {
    // dunce strips Windows \\?\ verbatim prefixes (Tauri path APIs can return
    // them canonicalized), so shown and engine-bound paths stay plain.
    dunce::simplified(path).to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    const TEST_APP: AppIdentity = AppIdentity {
        app_id: "ai.automater.test",
        owner_label: "Automater Test",
    };

    static SCRATCH_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct ScratchDir {
        path: PathBuf,
    }

    impl ScratchDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "automater-dictation-{label}-{}-{}",
                process::id(),
                SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create scratch dir");
            Self { path }
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// L-N-5: "No app currently owns dictation." sat on the Voice tab, meaning nothing.
    #[test]
    fn a_free_dictation_seat_has_nothing_to_say() {
        let status = OwnerSeat::new(TEST_APP).status(
            Path::new("/tmp/dictation-owner.lock"),
            None,
            false,
        );
        assert!(status.can_takeover);
        assert_eq!(status.message, None);
    }

    #[test]
    fn dictation_lock_is_stale_when_owner_pid_is_dead() {
        // Force-killed Lite leaves a lock with a fresh heartbeat but a dead
        // pid — that must be recoverable immediately, not after 30s.
        let lock = DictationOwnerLock {
            version: 1,
            app_id: TEST_APP.app_id.to_string(),
            owner_label: Some(TEST_APP.owner_label.to_string()),
            pid: 4_294_967_294, // almost-u32::MAX — not a live process
            started_at: OffsetDateTime::now_utc().format(&Rfc3339).expect("format"),
            heartbeat_at: OffsetDateTime::now_utc().format(&Rfc3339).expect("format"),
            stale_timeout_ms: Some(STALE_TIMEOUT_MS),
            takeover_reason: Some("test".into()),
        };
        assert!(
            is_lock_stale(&lock),
            "dead pid must make the lock stale even with a fresh heartbeat"
        );
    }

    #[test]
    fn dictation_lock_is_not_stale_for_this_live_process() {
        let now = OffsetDateTime::now_utc().format(&Rfc3339).expect("format");
        let lock = DictationOwnerLock {
            version: 1,
            app_id: TEST_APP.app_id.to_string(),
            owner_label: Some(TEST_APP.owner_label.to_string()),
            pid: std::process::id(),
            started_at: now.clone(),
            heartbeat_at: now,
            stale_timeout_ms: Some(STALE_TIMEOUT_MS),
            takeover_reason: None,
        };
        assert!(
            !is_lock_stale(&lock),
            "live self pid with fresh heartbeat must not be stale"
        );
    }

    /// Desktop's `dictation-owner-service.ts` reads these exact keys.
    #[test]
    fn dictation_lock_claim_writes_the_shape_desktop_reads() {
        let scratch = ScratchDir::new("dictation-lock-shape");
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let seat = OwnerSeat::new(TEST_APP);
        assert_eq!(
            seat.claim_at(&shared_state, "test").expect("claim"),
            DictationOwner::ThisApp
        );
        seat.stop_heartbeat();
        let raw = fs::read_to_string(shared_state.write_path(DICTATION_OWNER_LOCK_FILE))
            .expect("read lock");
        assert!(raw.starts_with("{\n  \"version\": 1,\n  \"appId\": "), "{raw}");
        let lock: serde_json::Value = serde_json::from_str(&raw).expect("parse lock");
        let mut keys: Vec<&str> = lock.as_object().expect("object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["appId", "heartbeatAt", "ownerLabel", "pid", "staleTimeoutMs", "startedAt", "takeoverReason", "version"]
        );
        assert_eq!(lock["appId"], TEST_APP.app_id);
        assert_eq!(lock["ownerLabel"], TEST_APP.owner_label);
        assert_eq!(lock["pid"], process::id());
        assert_eq!(lock["staleTimeoutMs"], 30_000);
        assert_eq!(lock["takeoverReason"], "test");
    }

    /// What the 2026-10-15 unclean shutdown left behind: the lock's size, not its bytes.
    const TORN_OWNER_LOCK: [u8; 282] = [0; 282];

    fn torn_owner_lock(label: &str, modified: SystemTime) -> (ScratchDir, SharedPaths, PathBuf) {
        let scratch = ScratchDir::new(label);
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        fs::write(&lock_path, TORN_OWNER_LOCK).expect("write torn lock");
        File::options()
            .write(true)
            .open(&lock_path)
            .and_then(|file| file.set_modified(modified))
            .expect("date torn lock");
        (scratch, shared_state, lock_path)
    }

    #[test]
    fn torn_owner_lock_older_than_the_stale_timeout_is_reclaimed() {
        let (_scratch, shared_state, lock_path) = torn_owner_lock(
            "torn-owner-lock-stale",
            SystemTime::now() - Duration::from_millis(STALE_TIMEOUT_MS + 1_000),
        );
        let seat = OwnerSeat::new(TEST_APP);

        assert_eq!(
            seat.owner_at(&shared_state).expect("owner"),
            DictationOwner::None
        );
        assert_eq!(
            seat.claim_at(&shared_state, "test").expect("claim"),
            DictationOwner::ThisApp
        );
        seat.stop_heartbeat();
        assert!(read_lock(&lock_path).is_some_and(|lock| seat.owns(&lock)));
    }

    #[test]
    fn torn_owner_lock_younger_than_the_stale_timeout_stays_ambiguous() {
        let (_scratch, shared_state, lock_path) = torn_owner_lock(
            "torn-owner-lock-fresh",
            SystemTime::now() - Duration::from_secs(1),
        );
        let seat = OwnerSeat::new(TEST_APP);

        assert_eq!(
            seat.owner_at(&shared_state).expect("owner"),
            DictationOwner::Ambiguous
        );
        assert_eq!(
            seat.claim_at(&shared_state, "test").expect("claim"),
            DictationOwner::Ambiguous
        );
        assert_eq!(fs::read(&lock_path).expect("read torn lock"), TORN_OWNER_LOCK);
    }

    #[test]
    fn torn_owner_lock_dated_ahead_of_a_stepped_back_clock_is_reclaimed() {
        let (_scratch, shared_state, _lock_path) = torn_owner_lock(
            "torn-owner-lock-future",
            SystemTime::now() + Duration::from_millis(STALE_TIMEOUT_MS + 1_000),
        );
        let seat = OwnerSeat::new(TEST_APP);

        assert_eq!(
            seat.claim_at(&shared_state, "test").expect("claim"),
            DictationOwner::ThisApp
        );
        seat.stop_heartbeat();
    }
}
