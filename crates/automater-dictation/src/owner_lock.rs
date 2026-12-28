// SPDX-License-Identifier: Apache-2.0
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

#[cfg(test)]
use automater_json::Value;
use automater_json::{JsonDeserialize, JsonSerialize};
use automater_std::err::{self as anyhow, Context, Result};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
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

#[derive(Clone, Debug, JsonDeserialize, JsonSerialize)]
#[json(rename_all = "camelCase")]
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

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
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
    thread: Option<thread::JoinHandle<()>>,
    /// Seat generation that installed this heartbeat. An older shutdown may
    /// unlink only while the seat is still on this generation.
    generation: u64,
}

struct SeatInner {
    /// Monotonic claim generation. `0` means this seat has never armed a heartbeat.
    generation: u64,
    runtime: Option<OwnerHeartbeatRuntime>,
}

/// Sleep `total`, but wake within 50 ms of `shutdown` so stop/shutdown can join.
fn heartbeat_pause(shutdown: &AtomicBool, total: Duration) -> bool {
    let slice = Duration::from_millis(50);
    let started = Instant::now();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return true;
        }
        let left = total.saturating_sub(started.elapsed());
        if left.is_zero() {
            return shutdown.load(Ordering::SeqCst);
        }
        thread::sleep(slice.min(left));
    }
}

impl Drop for OwnerHeartbeatRuntime {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// This app's seat at the lock: its identity and the heartbeat that keeps a
/// lock it holds fresh. `on_beat` runs on the heartbeat thread after each
/// rewrite, with the beat count.
pub struct OwnerSeat {
    identity: AppIdentity,
    on_beat: Arc<dyn Fn(u64) + Send + Sync>,
    /// Claims, heartbeat publication, detach and unlink share this mutex.
    /// The heartbeat never holds it during staging, fsync or callbacks.
    inner: Arc<Mutex<SeatInner>>,
    #[cfg(test)]
    live_heartbeats: Arc<AtomicUsize>,
    /// Test rendezvous: invoked after the old heartbeat has been joined and
    /// before this generation decides whether it may unlink the lock file.
    #[cfg(test)]
    before_unlink: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test rendezvous: invoked after a stop decision has detached only the
    /// generation it observed, and before that runtime is joined. One-shot so
    /// a claim running inside the hook does not pause on the same seat.
    #[cfg(test)]
    after_detach: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Run the next heartbeat's first tick immediately and pause it after fsync.
    #[cfg(test)]
    before_publish: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Drop for OwnerSeat {
    fn drop(&mut self) {
        // The heartbeat holds its own reference to inner. Detach and join it
        // while the seat still owns that state, leaving the file as before.
        self.stop_heartbeat();
    }
}

enum OwnerPoll {
    Done(DictationOwner),
    /// `runtime` is the heartbeat whose generation matched the stop decision,
    /// taken under that same mutex. `None` when that generation had no
    /// heartbeat. Joined only after the mutex is released.
    Stop(DictationOwner, Option<OwnerHeartbeatRuntime>),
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
            inner: Arc::new(Mutex::new(SeatInner {
                generation: 0,
                runtime: None,
            })),
            #[cfg(test)]
            live_heartbeats: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            before_unlink: Mutex::new(None),
            #[cfg(test)]
            after_detach: Mutex::new(None),
            #[cfg(test)]
            before_publish: Mutex::new(None),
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
    ///
    /// Reading the lock and arming a heartbeat share `inner` with unlink, so
    /// a shutdown that already joined its old heartbeat cannot delete a file
    /// this call still considers ours.
    ///
    /// A stop detaches only the heartbeat generation observed in that same
    /// lock acquisition. A claim that arms a newer generation after the lock
    /// is released is not joined here.
    pub fn owner_at(&self, shared_state: &SharedPaths) -> Result<DictationOwner> {
        let lock_path = shared_state.read_path(DICTATION_OWNER_LOCK_FILE);
        let decision = {
            let mut guard = self.lock_inner()?;
            match read_owner_lock(&lock_path) {
                OwnerLockRead::Missing => {
                    OwnerPoll::Stop(DictationOwner::None, Self::detach_observed(&mut guard))
                }
                OwnerLockRead::Unreadable => {
                    let owner = if unreadable_lock_is_stale(&lock_path) {
                        DictationOwner::None
                    } else {
                        DictationOwner::Ambiguous
                    };
                    OwnerPoll::Stop(owner, Self::detach_observed(&mut guard))
                }
                OwnerLockRead::Valid(lock) if self.owns(&lock) => {
                    self.arm_if_idle(&mut guard, lock_path)?;
                    OwnerPoll::Done(DictationOwner::ThisApp)
                }
                OwnerLockRead::Valid(lock) => {
                    let owner = if is_lock_stale(&lock) {
                        DictationOwner::None
                    } else {
                        DictationOwner::Foreign
                    };
                    OwnerPoll::Stop(owner, Self::detach_observed(&mut guard))
                }
            }
        };
        match decision {
            OwnerPoll::Done(owner) => Ok(owner),
            OwnerPoll::Stop(owner, runtime) => {
                #[cfg(test)]
                self.pause_after_detach();
                drop(runtime);
                Ok(owner)
            }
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
        let mut guard = self.lock_inner()?;
        // Re-read under the lifecycle lock. Shutdown unlinks under the same
        // lock and only for its own generation, so this write cannot land and
        // then lose the file to the shutdown that was already in flight.
        match read_owner_lock(&lock_path) {
            OwnerLockRead::Valid(existing) => {
                if self.owns(&existing) {
                    self.arm_if_idle(&mut guard, lock_path)?;
                    return Ok(DictationOwner::ThisApp);
                }
                if !is_lock_stale(&existing) {
                    return Ok(DictationOwner::Foreign);
                }
                self.supersede_lock(&mut guard, &lock_path, reason)?;
                Ok(DictationOwner::ThisApp)
            }
            OwnerLockRead::Unreadable if !unreadable_lock_is_stale(&lock_path) => {
                Ok(DictationOwner::Ambiguous)
            }
            OwnerLockRead::Unreadable => {
                self.supersede_lock(&mut guard, &lock_path, reason)?;
                Ok(DictationOwner::ThisApp)
            }
            OwnerLockRead::Missing => {
                let claim = self.make_lock(reason, now_rfc3339()?);
                if !create_lock_exclusive(&lock_path, &claim, self.identity)? {
                    drop(guard);
                    return self.owner_at(shared_state);
                }
                self.arm_if_idle(&mut guard, lock_path)?;
                Ok(DictationOwner::ThisApp)
            }
        }
    }

    /// The user's explicit Take over: writes this app's lock whoever holds
    /// the seat, then heartbeats it.
    pub fn take_over_at(&self, shared_state: &SharedPaths, reason: &str) -> Result<()> {
        fs::create_dir_all(&shared_state.write_dir)?;
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        let mut guard = self.lock_inner()?;
        self.supersede_lock(&mut guard, &lock_path, reason)
    }

    /// Stops the heartbeat and removes the lock if this app holds it.
    ///
    /// The generation is read and that generation's runtime is detached under
    /// one lock. A claim that installs a newer heartbeat after this returns
    /// the mutex is left running; the generation check on unlink keeps its file.
    pub fn release_at(&self, shared_state: &SharedPaths) -> Result<()> {
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        let (generation, runtime) = {
            let mut guard = self.lock_inner()?;
            let generation = guard
                .runtime
                .as_ref()
                .map(|runtime| runtime.generation)
                .unwrap_or(guard.generation);
            let runtime = Self::detach_if_generation(&mut guard, generation);
            (generation, runtime)
        };
        #[cfg(test)]
        self.pause_after_detach();
        drop(runtime);
        self.unlink_owned_if_generation(generation, &lock_path)
    }

    /// App exit: stops the heartbeat and removes the lock it was keeping, if
    /// this generation still owns it. The heartbeat thread is joined first so
    /// it cannot rewrite the lock after this returns. A claim that armed a
    /// newer generation during that join keeps its file.
    pub fn shutdown(&self) {
        let Some(runtime) = self.detach_current_runtime() else {
            return;
        };
        let generation = runtime.generation;
        let lock_path = runtime.lock_path.clone();
        drop(runtime);
        #[cfg(test)]
        self.pause_before_unlink();
        let _ = self.unlink_owned_if_generation(generation, &lock_path);
    }

    pub fn start_heartbeat(&self, lock_path: PathBuf) -> Result<()> {
        let mut guard = self.lock_inner()?;
        self.arm_if_idle(&mut guard, lock_path)
    }

    pub fn stop_heartbeat(&self) {
        // Drop joins the thread outside the mutex. `on_beat` must not call
        // back into the seat; Mini's hook does not. The generation is read
        // and compared in the same acquisition, so this stops only the
        // heartbeat that was current when the call began.
        drop(self.detach_current_runtime());
    }

    pub fn heartbeat_active(&self) -> bool {
        self.inner
            .lock()
            .map(|guard| guard.runtime.is_some())
            .unwrap_or(false)
    }

    #[cfg(test)]
    fn testing_pause_before_unlink(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.before_unlink.lock().expect("before-unlink hook") = Some(Arc::new(hook));
    }

    #[cfg(test)]
    fn testing_clear_before_unlink(&self) {
        *self.before_unlink.lock().expect("before-unlink hook") = None;
    }

    #[cfg(test)]
    fn testing_pause_after_detach(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.after_detach.lock().expect("after-detach hook") = Some(Arc::new(hook));
    }

    #[cfg(test)]
    fn testing_clear_after_detach(&self) {
        *self.after_detach.lock().expect("after-detach hook") = None;
    }

    #[cfg(test)]
    fn pause_before_unlink(&self) {
        let hook = self
            .before_unlink
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// One-shot. The claim that runs while the stale operation is paused also
    /// calls back into the seat; leaving the hook in place would deadlock on
    /// the same barrier.
    #[cfg(test)]
    fn pause_after_detach(&self) {
        let hook = self
            .after_detach
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(hook) = hook {
            hook();
        }
    }

    fn lock_inner(&self) -> Result<std::sync::MutexGuard<'_, SeatInner>> {
        self.inner
            .lock()
            .map_err(|_| anyhow::anyhow!("voice owner runtime lock poisoned"))
    }

    fn make_lock(&self, reason: &str, now: String) -> DictationOwnerLock {
        DictationOwnerLock {
            version: 1,
            app_id: self.identity.app_id.to_string(),
            owner_label: Some(self.identity.owner_label.to_string()),
            pid: process::id(),
            started_at: now.clone(),
            heartbeat_at: now,
            stale_timeout_ms: Some(STALE_TIMEOUT_MS),
            takeover_reason: Some(reason.to_string()),
        }
    }

    fn supersede_lock(&self, guard: &mut SeatInner, lock_path: &Path, reason: &str) -> Result<()> {
        let claim = self.make_lock(reason, now_rfc3339()?);
        write_lock(lock_path, &claim)?;
        self.arm_if_idle(guard, lock_path.to_path_buf())
    }

    fn arm_if_idle(&self, guard: &mut SeatInner, lock_path: PathBuf) -> Result<()> {
        if guard.runtime.is_some() {
            return Ok(());
        }
        // The new thread must acquire inner before publishing. Install its
        // generation only after spawn succeeds, still under the claim lock.
        let generation = guard.generation.wrapping_add(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = shutdown.clone();
        let thread_lock_path = lock_path.clone();
        let inner = Arc::clone(&self.inner);
        let identity = self.identity;
        let on_beat = Arc::clone(&self.on_beat);
        #[cfg(test)]
        let live_heartbeats = Arc::clone(&self.live_heartbeats);
        #[cfg(test)]
        let mut before_publish = self
            .before_publish
            .lock()
            .expect("before-publish hook")
            .take();
        let handle = thread::Builder::new()
            .name("voice-owner-heartbeat".into())
            .spawn(move || {
                #[cfg(test)]
                struct LiveGuard(Arc<AtomicUsize>);
                #[cfg(test)]
                impl Drop for LiveGuard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                #[cfg(test)]
                live_heartbeats.fetch_add(1, Ordering::SeqCst);
                #[cfg(test)]
                let _live = LiveGuard(live_heartbeats);
                let mut beat: u64 = 0;
                loop {
                    let interval = HEARTBEAT_INTERVAL;
                    #[cfg(test)]
                    let interval = if before_publish.is_some() {
                        Duration::ZERO
                    } else {
                        interval
                    };
                    if heartbeat_pause(&thread_shutdown, interval) {
                        break;
                    }
                    let Some(mut lock) = read_lock(&thread_lock_path) else {
                        break;
                    };
                    if !is_owned_by(identity, &lock) {
                        break;
                    }
                    let Ok(next_heartbeat) = now_rfc3339() else {
                        continue;
                    };
                    lock.heartbeat_at = next_heartbeat;
                    lock.stale_timeout_ms = Some(STALE_TIMEOUT_MS);
                    let published = write_lock_if(&thread_lock_path, &lock, || {
                        #[cfg(test)]
                        if let Some(hook) = before_publish.take() {
                            hook();
                        }
                        // Keep the generation check and rename indivisible
                        // with respect to detach, another claim and unlink.
                        let guard = inner.lock().ok()?;
                        (guard.generation == generation && !thread_shutdown.load(Ordering::SeqCst))
                            .then_some(guard)
                    });
                    match published {
                        Ok(true) => {
                            beat += 1;
                            on_beat(beat);
                        }
                        Ok(false) => break,
                        Err(_) => continue,
                    }
                }
            })
            .with_context(|| format!("spawn {} voice owner heartbeat", identity.owner_label))?;
        guard.generation = generation;
        guard.runtime = Some(OwnerHeartbeatRuntime {
            shutdown,
            lock_path,
            thread: Some(handle),
            generation,
        });
        Ok(())
    }

    /// Generation currently installed, whether or not a heartbeat is running.
    fn observed_generation(guard: &SeatInner) -> u64 {
        guard
            .runtime
            .as_ref()
            .map(|runtime| runtime.generation)
            .unwrap_or(guard.generation)
    }

    /// Detach the heartbeat only when it is still the generation observed for
    /// this decision. A newer claim's runtime stays in the seat. The caller
    /// joins the returned thread after releasing `inner`.
    fn detach_if_generation(
        guard: &mut SeatInner,
        expected_generation: u64,
    ) -> Option<OwnerHeartbeatRuntime> {
        let matches = guard
            .runtime
            .as_ref()
            .is_some_and(|runtime| runtime.generation == expected_generation);
        if !matches {
            return None;
        }
        let runtime = guard.runtime.take().expect("matching heartbeat");
        runtime.shutdown.store(true, Ordering::SeqCst);
        Some(runtime)
    }

    fn detach_observed(guard: &mut SeatInner) -> Option<OwnerHeartbeatRuntime> {
        let expected = Self::observed_generation(guard);
        Self::detach_if_generation(guard, expected)
    }

    fn detach_current_runtime(&self) -> Option<OwnerHeartbeatRuntime> {
        let mut guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        Self::detach_observed(&mut guard)
    }

    fn unlink_owned_if_generation(&self, generation: u64, lock_path: &Path) -> Result<()> {
        let guard = self.lock_inner()?;
        if guard.generation != generation || guard.runtime.is_some() {
            return Ok(());
        }
        if read_lock(lock_path)
            .as_ref()
            .map(|lock| self.owns(lock))
            .unwrap_or(false)
        {
            fs::remove_file(lock_path).with_context(|| {
                format!(
                    "remove {} voice owner lock {}",
                    self.identity.owner_label,
                    lock_path.display()
                )
            })?;
        }
        Ok(())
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
        Ok(bytes) => automater_json::from_slice(&bytes)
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
    file.write_all(&automater_json::to_vec_pretty(lock)?)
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
    // Claims already hold the seat mutex throughout the write.
    write_lock_if(path, lock, || Some(())).map(|_| ())
}

fn write_lock_if<G>(
    path: &Path,
    lock: &DictationOwnerLock,
    begin_publish: impl FnOnce() -> Option<G>,
) -> Result<bool> {
    // Temp + fsync + replace: an unclean shutdown leaves the old lock or the
    // new one, never a torn one.
    platform::write_atomically(path, &automater_json::to_vec_pretty(lock)?, begin_publish)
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
    let Ok(age_ms) = automater_std::time::age_millis_since_rfc3339(&lock.heartbeat_at) else {
        return true;
    };
    age_ms > i128::from(lock.stale_timeout_ms.unwrap_or(STALE_TIMEOUT_MS))
}

fn now_rfc3339() -> Result<String> {
    Ok(automater_std::time::now_rfc3339())
}

fn display_path(path: &Path) -> String {
    // automater_std::path::simplified strips Windows \\?\ verbatim prefixes (Tauri path APIs can return
    // them canonicalized), so shown and engine-bound paths stay plain.
    automater_std::path::simplified(path)
        .to_string_lossy()
        .to_string()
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
        let status =
            OwnerSeat::new(TEST_APP).status(Path::new("/tmp/dictation-owner.lock"), None, false);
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
            started_at: automater_std::time::now_rfc3339(),
            heartbeat_at: automater_std::time::now_rfc3339(),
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
        let now = automater_std::time::now_rfc3339();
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
        assert!(
            raw.starts_with("{\n  \"version\": 1,\n  \"appId\": "),
            "{raw}"
        );
        let lock: Value = automater_json::from_str(&raw).expect("parse lock");
        let mut keys: Vec<&str> = lock
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "appId",
                "heartbeatAt",
                "ownerLabel",
                "pid",
                "staleTimeoutMs",
                "startedAt",
                "takeoverReason",
                "version"
            ]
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
        assert_eq!(
            fs::read(&lock_path).expect("read torn lock"),
            TORN_OWNER_LOCK
        );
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

    #[test]
    fn shutdown_joins_the_heartbeat_and_does_not_rewrite_the_lock() {
        let scratch = ScratchDir::new("hb-join");
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        for _ in 0..5 {
            let seat = OwnerSeat::new(TEST_APP);
            assert_eq!(
                seat.claim_at(&shared_state, "soak").expect("claim"),
                DictationOwner::ThisApp
            );
            let started = Instant::now();
            seat.shutdown();
            assert_eq!(
                seat.live_heartbeats.load(Ordering::SeqCst),
                0,
                "heartbeat leaked"
            );
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "heartbeat shutdown took {:?}",
                started.elapsed()
            );
        }
        assert!(
            read_lock(&shared_state.write_path(DICTATION_OWNER_LOCK_FILE)).is_none(),
            "shutdown left the dictation lock behind"
        );
    }

    #[test]
    fn stale_heartbeat_cannot_publish_after_new_generation_shuts_down() {
        let scratch = ScratchDir::new("stale-heartbeat");
        let shared = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let path = shared.write_path(DICTATION_OWNER_LOCK_FILE);
        let seat = OwnerSeat::new(TEST_APP);
        let (staged, ready) = std::sync::mpsc::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        let timeout = Duration::from_secs(5);
        *seat.before_publish.lock().unwrap() = Some(Box::new(move || {
            staged.send(()).unwrap();
            paused.recv_timeout(timeout).expect("resume heartbeat");
        }));
        assert_eq!(
            seat.claim_at(&shared, "first").unwrap(),
            DictationOwner::ThisApp
        );
        ready.recv_timeout(timeout).expect("heartbeat staged");
        assert_eq!(seat.live_heartbeats.load(Ordering::SeqCst), 1);

        // Hold the detached runtime as a stopping caller would while joining.
        // A second claim and shutdown can both complete during that join.
        let first = seat.detach_current_runtime().expect("first heartbeat");
        seat.take_over_at(&shared, "second").expect("second claim");
        assert_eq!(seat.lock_inner().unwrap().generation, first.generation + 1);
        assert_eq!(
            read_lock(&path).unwrap().takeover_reason.as_deref(),
            Some("second")
        );
        seat.shutdown();
        assert!(!path.exists());

        resume.send(()).unwrap();
        drop(first);
        assert_eq!(seat.live_heartbeats.load(Ordering::SeqCst), 0);
        assert!(!path.exists(), "stale heartbeat recreated the lock");
        assert_eq!(
            fs::read_dir(&scratch.path).unwrap().count(),
            0,
            "staged file leaked"
        );
    }

    /// Shutdown joins the old heartbeat, then unlinks. A claim that runs in
    /// that window must not end as `heartbeat_active` with no lock file.
    #[test]
    fn claim_during_shutdown_keeps_the_new_lock_and_heartbeat() {
        let scratch = ScratchDir::new("claim-during-shutdown");
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let proceed = std::sync::Arc::new(std::sync::Barrier::new(2));
        let seat = std::sync::Arc::new(OwnerSeat::new(TEST_APP));
        let entered_hook = std::sync::Arc::clone(&entered);
        let proceed_hook = std::sync::Arc::clone(&proceed);
        seat.testing_pause_before_unlink(move || {
            entered_hook.wait();
            proceed_hook.wait();
        });

        assert_eq!(
            seat.claim_at(&shared_state, "setup").expect("setup claim"),
            DictationOwner::ThisApp
        );
        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        assert!(lock_path.exists());
        assert!(seat.heartbeat_active());

        let seat_shutdown = std::sync::Arc::clone(&seat);
        let shutdown_thread = std::thread::spawn(move || seat_shutdown.shutdown());

        entered.wait();
        assert!(
            !seat.heartbeat_active(),
            "shutdown must stop the old heartbeat before it considers unlink"
        );

        // If this claim panics, Drop still releases the shutdown thread.
        let release = BarrierRelease {
            barrier: std::sync::Arc::clone(&proceed),
            armed: std::sync::atomic::AtomicBool::new(true),
        };
        assert_eq!(
            seat.claim_at(&shared_state, "reclaim").expect("reclaim"),
            DictationOwner::ThisApp
        );
        assert!(
            seat.heartbeat_active(),
            "reclaim must arm a heartbeat before the older shutdown unlinks"
        );
        assert!(
            lock_path.exists(),
            "reclaim must own the lock file before the older shutdown unlinks"
        );
        release.release();
        shutdown_thread.join().expect("shutdown thread");

        assert!(
            seat.heartbeat_active(),
            "newer claim kept a heartbeat after the older shutdown returned"
        );
        assert!(
            lock_path.exists(),
            "older shutdown unlinked a lock file owned by a newer claim (heartbeat_active with no lock file)"
        );
        let lock = read_lock(&lock_path).expect("lock file still readable");
        assert!(seat.owns(&lock));

        seat.testing_clear_before_unlink();
        seat.shutdown();
        assert!(!seat.heartbeat_active());
        assert!(
            !lock_path.exists(),
            "the generation that still owns the seat must unlink on shutdown"
        );
    }

    fn assert_reclaimed_seat_survives(seat: &OwnerSeat, lock_path: &Path) {
        let owns = read_lock(lock_path).is_some_and(|lock| seat.owns(&lock));
        assert!(
            owns,
            "stale stop unlinked or replaced the lock claimed while it was paused"
        );
        assert!(
            seat.heartbeat_active(),
            "stale stop joined the heartbeat a newer claim had armed"
        );
    }

    /// Lite stops the heartbeat and then releases. The release reads its
    /// generation before a newer claim arms. That stale release must not
    /// detach the new heartbeat or unlink its file.
    #[test]
    fn claim_during_release_keeps_the_new_lock_and_heartbeat() {
        let scratch = ScratchDir::new("claim-during-release");
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let proceed = std::sync::Arc::new(std::sync::Barrier::new(2));
        let seat = std::sync::Arc::new(OwnerSeat::new(TEST_APP));
        assert_eq!(
            seat.claim_at(&shared_state, "setup").expect("setup claim"),
            DictationOwner::ThisApp
        );
        // Same order as Lite: stop the heartbeat, then release.
        seat.stop_heartbeat();

        let entered_hook = std::sync::Arc::clone(&entered);
        let proceed_hook = std::sync::Arc::clone(&proceed);
        seat.testing_pause_after_detach(move || {
            entered_hook.wait();
            proceed_hook.wait();
        });

        let seat_release = std::sync::Arc::clone(&seat);
        let release_paths = shared_state.clone();
        let release_thread = std::thread::spawn(move || {
            seat_release.release_at(&release_paths).expect("release");
        });

        entered.wait();
        let release = BarrierRelease {
            barrier: std::sync::Arc::clone(&proceed),
            armed: std::sync::atomic::AtomicBool::new(true),
        };
        assert_eq!(
            seat.claim_at(&shared_state, "reclaimed").expect("reclaim"),
            DictationOwner::ThisApp
        );
        assert!(
            seat.heartbeat_active(),
            "reclaim must arm a heartbeat before the stale release joins"
        );
        release.release();
        release_thread.join().expect("release thread");

        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        assert_reclaimed_seat_survives(&seat, &lock_path);

        seat.testing_clear_after_detach();
        seat.shutdown();
        assert!(!seat.heartbeat_active());
        assert!(
            !lock_path.exists(),
            "the generation that still owns the seat must unlink on shutdown"
        );
    }

    /// `owner_at` decides the seat is free, then a claim arms a heartbeat
    /// before the poll joins. The poll must not stop that newer heartbeat.
    #[test]
    fn claim_during_owner_poll_keeps_the_new_lock_and_heartbeat() {
        let scratch = ScratchDir::new("claim-during-poll");
        let shared_state = SharedPaths {
            write_dir: scratch.path.clone(),
            read_dirs: vec![scratch.path.clone()],
        };
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let proceed = std::sync::Arc::new(std::sync::Barrier::new(2));
        let seat = std::sync::Arc::new(OwnerSeat::new(TEST_APP));
        let entered_hook = std::sync::Arc::clone(&entered);
        let proceed_hook = std::sync::Arc::clone(&proceed);
        seat.testing_pause_after_detach(move || {
            entered_hook.wait();
            proceed_hook.wait();
        });

        let seat_poll = std::sync::Arc::clone(&seat);
        let poll_paths = shared_state.clone();
        let poll_thread = std::thread::spawn(move || {
            assert_eq!(
                seat_poll.owner_at(&poll_paths).expect("poll"),
                DictationOwner::None
            );
        });

        entered.wait();
        let release = BarrierRelease {
            barrier: std::sync::Arc::clone(&proceed),
            armed: std::sync::atomic::AtomicBool::new(true),
        };
        assert_eq!(
            seat.claim_at(&shared_state, "reclaimed").expect("reclaim"),
            DictationOwner::ThisApp
        );
        assert!(seat.heartbeat_active());
        release.release();
        poll_thread.join().expect("poll thread");

        let lock_path = shared_state.write_path(DICTATION_OWNER_LOCK_FILE);
        assert_reclaimed_seat_survives(&seat, &lock_path);

        seat.testing_clear_after_detach();
        seat.shutdown();
        assert!(!seat.heartbeat_active());
        assert!(
            !lock_path.exists(),
            "the generation that still owns the seat must unlink on shutdown"
        );
    }

    /// `Barrier::wait` from Drop if the reclaim asserts fail, so the shutdown
    /// thread cannot sit on `proceed` forever.
    struct BarrierRelease {
        barrier: std::sync::Arc<std::sync::Barrier>,
        armed: std::sync::atomic::AtomicBool,
    }

    impl BarrierRelease {
        fn release(self) {
            self.armed.store(false, Ordering::SeqCst);
            self.barrier.wait();
        }
    }

    impl Drop for BarrierRelease {
        fn drop(&mut self) {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.barrier.wait();
            }
        }
    }
}
