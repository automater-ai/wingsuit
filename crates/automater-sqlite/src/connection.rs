use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libsqlite3_sys as ffi;

use crate::error::{busy_budget_exceeded, is_busy_code, Error, Result};
use crate::retry::BusyRetryPolicy;
use crate::value::{FromSql, OwnedValue, Row, SqlValue, ToSql};

/// How aggressively [`Connection::wal_checkpoint`] moves WAL frames back into the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointMode {
    /// `SQLITE_CHECKPOINT_PASSIVE`: never waits on readers or writers and never
    /// invokes the busy handler.
    Passive,
    /// `SQLITE_CHECKPOINT_TRUNCATE` with a zero-wait `sqlite3_busy_timeout(0)`
    /// guard so a busy reader snapshot returns `WalCheckpointResult { busy: true, .. }`
    /// immediately instead of holding the checkpoint lock for the connection busy timeout.
    Truncate,
}

/// Outcome reported by [`Connection::wal_checkpoint`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalCheckpointResult {
    /// True when SQLite reported `SQLITE_BUSY` / `SQLITE_LOCKED`.
    pub busy: bool,
    /// Total frames currently in the WAL (`-1` if not in WAL mode).
    pub log_frames: i32,
    /// Frames checkpointed into the main database (`-1` if not in WAL mode).
    pub checkpointed_frames: i32,
}

/// SQLite journal mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalMode {
    Delete,
    Truncate,
    Persist,
    Memory,
    Wal,
    Off,
}

impl JournalMode {
    pub fn as_str(self) -> &'static str {
        match self {
            JournalMode::Delete => "DELETE",
            JournalMode::Truncate => "TRUNCATE",
            JournalMode::Persist => "PERSIST",
            JournalMode::Memory => "MEMORY",
            JournalMode::Wal => "WAL",
            JournalMode::Off => "OFF",
        }
    }
}

/// SQLite synchronous setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Synchronous {
    Off,
    Normal,
    Full,
    Extra,
}

impl Synchronous {
    pub fn as_str(self) -> &'static str {
        match self {
            Synchronous::Off => "OFF",
            Synchronous::Normal => "NORMAL",
            Synchronous::Full => "FULL",
            Synchronous::Extra => "EXTRA",
        }
    }
}

/// Configuration for opening a SQLite [`Connection`].
#[derive(Clone, Debug)]
pub struct OpenOptions {
    pub(crate) filename: PathBuf,
    pub(crate) in_memory: bool,
    pub(crate) read_only: bool,
    pub(crate) immutable: bool,
    pub(crate) create_if_missing: bool,
    pub(crate) busy_timeout: Option<Duration>,
    pub(crate) busy_retry_policy: BusyRetryPolicy,
    pub(crate) journal_mode: Option<JournalMode>,
    pub(crate) synchronous: Option<Synchronous>,
    pub(crate) foreign_keys: Option<bool>,
    pub(crate) pragmas: Vec<(String, String)>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenOptions {
    pub fn new() -> Self {
        Self {
            filename: PathBuf::from(":memory:"),
            in_memory: false,
            read_only: false,
            immutable: false,
            create_if_missing: false,
            busy_timeout: Some(Duration::from_secs(5)),
            busy_retry_policy: BusyRetryPolicy::NONE,
            journal_mode: None,
            synchronous: None,
            foreign_keys: None,
            pragmas: Vec::new(),
        }
    }

    pub fn filename(mut self, path: impl AsRef<Path>) -> Self {
        let p = path.as_ref();
        self.in_memory = p == Path::new(":memory:");
        self.filename = p.to_path_buf();
        self
    }

    pub fn in_memory(mut self) -> Self {
        self.in_memory = true;
        self.filename = PathBuf::from(":memory:");
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn immutable(mut self, immutable: bool) -> Self {
        self.immutable = immutable;
        self
    }

    pub fn create_if_missing(mut self, create: bool) -> Self {
        self.create_if_missing = create;
        self
    }

    pub fn busy_timeout(mut self, timeout: Duration) -> Self {
        self.busy_timeout = Some(timeout);
        self
    }

    pub fn busy_retry_policy(mut self, policy: BusyRetryPolicy) -> Self {
        self.busy_retry_policy = policy;
        self
    }

    pub fn journal_mode(mut self, mode: JournalMode) -> Self {
        self.journal_mode = Some(mode);
        self
    }

    pub fn synchronous(mut self, sync: Synchronous) -> Self {
        self.synchronous = Some(sync);
        self
    }

    pub fn foreign_keys(mut self, on: bool) -> Self {
        self.foreign_keys = Some(on);
        self
    }

    pub fn query_only(self, on: bool) -> Self {
        self.pragma("query_only", if on { "ON" } else { "OFF" })
    }

    pub fn pragma(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.pragmas.push((key.into(), value.into()));
        self
    }

    pub fn get_filename(&self) -> &Path {
        &self.filename
    }

    pub fn open(&self) -> Result<Connection> {
        Connection::open_with(self)
    }
}

/// Execution metadata returned by [`Connection::execute_detailed`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecuteResult {
    pub rows_affected: u64,
    pub last_insert_rowid: i64,
}

type ProgressCallback = Box<dyn FnMut() -> bool + Send + 'static>;

unsafe extern "C" fn progress_trampoline(ctx: *mut c_void) -> c_int {
    if ctx.is_null() {
        return 0;
    }
    let cb = &mut *(ctx as *mut ProgressCallback);
    // SQLite interrupts the running operation when the callback returns non-zero.
    // sqlx's `set_progress_handler` closure returns `true` to continue, `false` to interrupt.
    if cb() { 0 } else { 1 }
}

#[derive(Clone, Copy)]
struct RawDb(*mut ffi::sqlite3);

// `sqlite3_interrupt` is documented by SQLite as thread-safe on an open connection.
// Access is synchronized via `Mutex<Option<RawDb>>` and cleared before `sqlite3_close`.
unsafe impl Send for RawDb {}
unsafe impl Sync for RawDb {}

/// Thread-safe handle to interrupt an in-flight SQLite operation on a [`Connection`].
#[derive(Clone)]
pub struct InterruptHandle {
    raw: Arc<Mutex<Option<RawDb>>>,
}

impl InterruptHandle {
    /// Invoke `sqlite3_interrupt` if the underlying connection is still open.
    pub fn interrupt(&self) {
        let guard = self.raw.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(db) = *guard {
            unsafe {
                ffi::sqlite3_interrupt(db.0);
            }
        }
    }
}

/// A synchronous, RAII-managed SQLite connection directly over `libsqlite3-sys`.
pub struct Connection {
    raw: *mut ffi::sqlite3,
    interrupt_raw: Arc<Mutex<Option<RawDb>>>,
    progress_cb: Option<Box<ProgressCallback>>,
    /// Underlying connection busy timeout (outside active `WriteWaitGuard` / zero-wait overrides).
    base_busy_timeout_ms: Cell<c_int>,
    /// Effective ceiling passed to `sqlite3_busy_timeout` (min of base and active write-wait guards).
    busy_timeout_ms: Cell<c_int>,
    /// Earliest deadline across all currently active [`WriteWaitGuard`]s.
    write_deadline: Cell<Option<Instant>>,
    /// Active [`WriteWaitGuard`] entries `(id, deadline, cap_ms)` so out-of-order drops stay exact.
    active_write_waits: RefCell<Vec<(u64, Instant, c_int)>>,
    next_wait_guard_id: Cell<u64>,
    /// Count of active zero-wait checkpoint overrides.
    active_zero_waits: Cell<usize>,
    /// Configured bounded retry policy on `SQLITE_BUSY` / `SQLITE_LOCKED`.
    retry_policy: Cell<BusyRetryPolicy>,
    /// Tracks physical handle lifetime for pooled connections after `sqlite3_close`.
    pool_live_guard: Option<crate::pool::PoolLiveGuard>,
}

// SQLite is opened with SQLITE_OPEN_FULLMUTEX (serialized threading mode),
// so moving a Connection across threads is safe.
unsafe impl Send for Connection {}

impl Connection {
    /// Open a read-write SQLite database at `path` (creating parent dirs and the file if missing),
    /// with WAL journal mode, `synchronous = NORMAL`, `foreign_keys = ON`, and a 5s busy timeout.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        OpenOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(JournalMode::Wal)
            .synchronous(Synchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
            .open()
    }

    /// Open an isolated in-memory SQLite database with `foreign_keys = ON`.
    pub fn open_in_memory() -> Result<Self> {
        OpenOptions::new()
            .in_memory()
            .foreign_keys(true)
            .open()
    }

    /// Open a SQLite connection configured by [`OpenOptions`].
    pub fn open_with(options: &OpenOptions) -> Result<Self> {
        let mut flags = ffi::SQLITE_OPEN_FULLMUTEX;
        if options.read_only {
            flags |= ffi::SQLITE_OPEN_READONLY;
        } else {
            flags |= ffi::SQLITE_OPEN_READWRITE;
            if options.create_if_missing || options.in_memory {
                flags |= ffi::SQLITE_OPEN_CREATE;
            }
        }

        let mut target = if options.in_memory {
            options.filename.to_string_lossy().into_owned()
        } else {
            options
                .filename
                .to_str()
                .ok_or_else(|| Error::InvalidInput("sqlite path is not valid UTF-8".to_string()))?
                .to_string()
        };

        if options.immutable && !options.in_memory {
            flags |= ffi::SQLITE_OPEN_URI;
            if target.starts_with("file:") {
                if !target.contains("immutable=") {
                    target.push_str(if target.contains('?') { "&immutable=1" } else { "?immutable=1" });
                }
            } else {
                target = format!("file:{target}?immutable=1");
            }
        } else if target.starts_with("file:") {
            flags |= ffi::SQLITE_OPEN_URI;
        }

        let c_target = CString::new(target.as_str())
            .map_err(|_| Error::InvalidInput("sqlite path contains NUL byte".to_string()))?;

        let mut raw: *mut ffi::sqlite3 = ptr::null_mut();
        // SAFETY: c_target is NUL-terminated; raw receives the connection handle.
        let rc = unsafe { ffi::sqlite3_open_v2(c_target.as_ptr(), &mut raw, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let err = if raw.is_null() {
                Error::Sqlite {
                    code: rc,
                    extended_code: rc,
                    message: format!("sqlite3_open_v2 failed with code {rc}"),
                }
            } else {
                let err = last_error(raw, rc);
                unsafe {
                    ffi::sqlite3_close(raw);
                }
                err
            };
            return Err(err);
        }

        // Enable extended result codes so constraint/corruption details are preserved.
        unsafe {
            ffi::sqlite3_extended_result_codes(raw, 1);
        }

        let initial_busy_ms = options
            .busy_timeout
            .map(|t| t.as_millis().min(c_int::MAX as u128) as c_int)
            .unwrap_or(0);

        let conn = Self {
            raw,
            interrupt_raw: Arc::new(Mutex::new(Some(RawDb(raw)))),
            progress_cb: None,
            base_busy_timeout_ms: Cell::new(initial_busy_ms),
            busy_timeout_ms: Cell::new(initial_busy_ms),
            write_deadline: Cell::new(None),
            active_write_waits: RefCell::new(Vec::new()),
            next_wait_guard_id: Cell::new(1),
            active_zero_waits: Cell::new(0),
            retry_policy: Cell::new(options.busy_retry_policy),
            pool_live_guard: None,
        };

        if options.busy_timeout.is_some() {
            unsafe {
                ffi::sqlite3_busy_timeout(conn.raw, initial_busy_ms);
            }
        }

        if let Some(mode) = options.journal_mode {
            if !options.read_only {
                conn.execute_batch(&format!("PRAGMA journal_mode = {};", mode.as_str()))?;
            }
        }
        if let Some(sync) = options.synchronous {
            if !options.read_only {
                conn.execute_batch(&format!("PRAGMA synchronous = {};", sync.as_str()))?;
            }
        }
        if let Some(fk) = options.foreign_keys {
            conn.execute_batch(&format!("PRAGMA foreign_keys = {};", if fk { "ON" } else { "OFF" }))?;
        }
        for (k, v) in &options.pragmas {
            conn.execute_batch(&format!("PRAGMA {k} = {v};"))?;
        }

        Ok(conn)
    }

    pub(crate) fn set_pool_live_guard(&mut self, guard: crate::pool::PoolLiveGuard) {
        self.pool_live_guard = Some(guard);
    }

    /// Return the underlying `sqlite3` pointer.
    pub fn as_raw_handle(&self) -> NonNull<ffi::sqlite3> {
        NonNull::new(self.raw).expect("sqlite3 handle is non-null while Connection is alive")
    }

    /// Register a progress handler invoked every `num_ops` virtual machine instructions.
    /// Returning `false` from `handler` interrupts the running SQLite operation.
    pub fn set_progress_handler<F>(&mut self, num_ops: c_int, handler: F)
    where
        F: FnMut() -> bool + Send + 'static,
    {
        let boxed: Box<ProgressCallback> = Box::new(Box::new(handler));
        let ctx = (&*boxed as *const ProgressCallback) as *mut c_void;
        self.progress_cb = Some(boxed);
        unsafe {
            ffi::sqlite3_progress_handler(self.raw, num_ops, Some(progress_trampoline), ctx);
        }
    }

    /// Clear any registered progress handler.
    pub fn clear_progress_handler(&mut self) {
        unsafe {
            ffi::sqlite3_progress_handler(self.raw, 0, None, ptr::null_mut());
        }
        self.progress_cb = None;
    }

    /// Returns `true` if a transaction is currently active on this connection.
    pub fn is_in_transaction(&self) -> bool {
        // SAFETY: self.raw is a valid open handle.
        unsafe { ffi::sqlite3_get_autocommit(self.raw) == 0 }
    }

    /// Number of rows modified by the most recent INSERT, UPDATE, or DELETE statement.
    pub fn changes(&self) -> u64 {
        unsafe { ffi::sqlite3_changes64(self.raw).max(0) as u64 }
    }

    /// Rowid of the most recent successful INSERT.
    pub fn last_insert_rowid(&self) -> i64 {
        unsafe { ffi::sqlite3_last_insert_rowid(self.raw) }
    }

    /// Configure the bounded retry policy used on `SQLITE_BUSY` / `SQLITE_LOCKED`.
    pub fn set_busy_retry_policy(&self, policy: BusyRetryPolicy) {
        self.retry_policy.set(policy);
    }

    /// Return the active bounded retry policy.
    pub fn busy_retry_policy(&self) -> BusyRetryPolicy {
        self.retry_policy.get()
    }

    /// Cap write-lock waits at `budget` (and never above the connection's current
    /// busy-timeout ceiling) until the returned [`WriteWaitGuard`] drops.
    ///
    /// Both `sqlite3_busy_timeout` and Rust retry backoffs obey the deadline,
    /// and active guards are tracked independently so even out-of-order drops
    /// preserve the tightest remaining deadline/ceiling and restore the live
    /// underlying timeout once all guards drop.
    pub fn bound_write_waits(&self, budget: Duration) -> WriteWaitGuard<'_> {
        let id = self.push_write_wait_token(budget);
        WriteWaitGuard { conn: self, id }
    }

    /// Execute `f` with a scoped write-wait budget installed on this connection.
    pub fn with_write_wait_budget<T>(&self, budget: Duration, f: impl FnOnce(&Self) -> T) -> T {
        let _guard = self.bound_write_waits(budget);
        f(self)
    }

    pub(crate) fn push_write_wait_token(&self, budget: Duration) -> u64 {
        self.refresh_base_busy_timeout_if_unpinned();
        let id = self.next_wait_guard_id.get();
        self.next_wait_guard_id.set(id.wrapping_add(1).max(1));
        let base = self.base_busy_timeout_ms.get().max(0) as u128;
        let cap_ms = budget.as_millis().min(base).min(c_int::MAX as u128) as c_int;
        let deadline = Instant::now() + budget;
        self.active_write_waits
            .borrow_mut()
            .push((id, deadline, cap_ms));
        self.recompute_effective_timeouts();
        id
    }

    pub(crate) fn pop_write_wait_token(&self, id: u64) {
        {
            let mut waits = self.active_write_waits.borrow_mut();
            if let Some(pos) = waits.iter().rposition(|entry| entry.0 == id) {
                waits.remove(pos);
            }
        }
        self.recompute_effective_timeouts();
    }

    /// Checkpoint the WAL using zero-wait semantics for both `Truncate` and
    /// any lazy schema-probe initialization on fresh connections.
    ///
    /// - [`CheckpointMode::Passive`] never waits on readers or writers and never
    ///   invokes the busy handler.
    /// - [`CheckpointMode::Truncate`] installs a temporary `sqlite3_busy_timeout(0)`
    ///   guard so a held reader snapshot returns `WalCheckpointResult { busy: true, .. }`
    ///   immediately instead of pinning the checkpoint lock for the connection's
    ///   busy timeout.
    pub fn wal_checkpoint(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        self.wal_checkpoint_inner(mode, true)
    }

    /// Checkpoint the WAL while preserving the connection's configured `busy_timeout`.
    ///
    /// Intended for dedicated private shutdown connections after shared pools have
    /// already closed.
    pub fn wal_checkpoint_blocking(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        self.wal_checkpoint_inner(mode, false)
    }

    fn wal_checkpoint_inner(
        &self,
        mode: CheckpointMode,
        zero_wait: bool,
    ) -> Result<WalCheckpointResult> {
        let flag = match mode {
            CheckpointMode::Passive => ffi::SQLITE_CHECKPOINT_PASSIVE,
            CheckpointMode::Truncate => ffi::SQLITE_CHECKPOINT_TRUNCATE,
        };
        let _zero_wait = match mode {
            CheckpointMode::Truncate if zero_wait => Some(self.push_zero_wait()),
            _ => None,
        };
        let mut log_frames: c_int = 0;
        let mut checkpointed_frames: c_int = 0;
        // SAFETY: self.raw is a live sqlite3 handle. Null zDb checkpoints all attached DBs.
        let mut rc = unsafe {
            ffi::sqlite3_wal_checkpoint_v2(
                self.raw,
                ptr::null(),
                flag,
                &mut log_frames,
                &mut checkpointed_frames,
            )
        };
        // A freshly opened connection that has not yet executed a statement has not
        // opened the pager/WAL file (`log_frames == -1 && checkpointed_frames == -1`).
        // Touch `PRAGMA schema_version;` once under zero-wait protection (when
        // `zero_wait` is true, covering both PASSIVE and TRUNCATE) to open the
        // pager/WAL without stalling on contention, then retry.
        if rc == ffi::SQLITE_OK && log_frames < 0 && checkpointed_frames < 0 {
            let _probe_zero_wait = if zero_wait && self.active_zero_waits.get() == 0 {
                Some(self.push_zero_wait())
            } else {
                None
            };
            if let Err(err) = self.execute_batch_inner("PRAGMA schema_version;", false) {
                if err.is_busy() {
                    return Ok(WalCheckpointResult {
                        busy: true,
                        log_frames,
                        checkpointed_frames,
                    });
                }
                return Err(err);
            }
            drop(_probe_zero_wait);
            rc = unsafe {
                ffi::sqlite3_wal_checkpoint_v2(
                    self.raw,
                    ptr::null(),
                    flag,
                    &mut log_frames,
                    &mut checkpointed_frames,
                )
            };
        }
        if rc == ffi::SQLITE_OK {
            return Ok(WalCheckpointResult {
                busy: false,
                log_frames,
                checkpointed_frames,
            });
        }
        if is_busy_code(rc) {
            return Ok(WalCheckpointResult {
                busy: true,
                log_frames,
                checkpointed_frames,
            });
        }
        Err(last_error(self.raw, rc))
    }

    fn query_live_busy_timeout_ms(&self) -> Option<c_int> {
        const SQL: &str = "PRAGMA busy_timeout;";
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        // SAFETY: self.raw is live; SQL is valid UTF-8 with explicit length.
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(
                self.raw,
                SQL.as_ptr() as *const c_char,
                SQL.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != ffi::SQLITE_OK || stmt.is_null() {
            if !stmt.is_null() {
                unsafe { ffi::sqlite3_finalize(stmt); }
            }
            return None;
        }
        let step_rc = unsafe { ffi::sqlite3_step(stmt) };
        let val = if step_rc == ffi::SQLITE_ROW {
            Some(unsafe { ffi::sqlite3_column_int(stmt, 0) }.max(0))
        } else {
            None
        };
        unsafe {
            ffi::sqlite3_finalize(stmt);
        }
        val
    }

    fn refresh_base_busy_timeout_if_unpinned(&self) {
        if self.active_write_waits.borrow().is_empty() && self.active_zero_waits.get() == 0 {
            if let Some(live_ms) = self.query_live_busy_timeout_ms() {
                self.base_busy_timeout_ms.set(live_ms);
                self.busy_timeout_ms.set(live_ms);
            }
        }
    }

    fn recompute_effective_timeouts(&self) {
        let base = self.base_busy_timeout_ms.get().max(0);
        let (earliest_deadline, tightest_cap) = {
            let waits = self.active_write_waits.borrow();
            let deadline = waits.iter().map(|w| w.1).min();
            let cap = waits.iter().map(|w| w.2).min().unwrap_or(base);
            (deadline, cap)
        };
        self.write_deadline.set(earliest_deadline);
        self.busy_timeout_ms.set(tightest_cap);
        let sqlite_ms = if self.active_zero_waits.get() > 0 {
            0
        } else {
            tightest_cap
        };
        // SAFETY: self.raw is a live sqlite3 handle owned by this connection.
        unsafe {
            ffi::sqlite3_busy_timeout(self.raw, sqlite_ms);
        }
    }

    fn push_zero_wait(&self) -> ZeroWaitGuard<'_> {
        self.refresh_base_busy_timeout_if_unpinned();
        self.active_zero_waits.set(self.active_zero_waits.get() + 1);
        self.recompute_effective_timeouts();
        ZeroWaitGuard { conn: self }
    }

    fn is_budgeted(&self) -> bool {
        self.write_deadline.get().is_some()
    }

    fn write_wait_expired(&self) -> bool {
        self.write_deadline
            .get()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    fn limit_attempt(&self) -> Option<AttemptTimeoutGuard<'_>> {
        if self.active_zero_waits.get() > 0 {
            return None;
        }
        let deadline = self.write_deadline.get()?;
        let ceiling = self.busy_timeout_ms.get().max(0);
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(c_int::MAX as u128) as c_int;
        let ms = remaining.min(ceiling).max(0);
        // SAFETY: self.raw is live for `'conn`.
        unsafe {
            ffi::sqlite3_busy_timeout(self.raw, ms);
        }
        Some(AttemptTimeoutGuard {
            conn: self,
            restore_ms: ceiling,
        })
    }

    fn sleep_busy_backoff(&self, attempt: usize, unit: Duration) {
        if unit.is_zero() {
            return;
        }
        let mut pause = unit.saturating_mul(attempt.saturating_add(1) as u32);
        if let Some(deadline) = self.write_deadline.get() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            pause = pause.min(left);
        }
        std::thread::sleep(pause);
    }

    fn prepare_next_with_retry(
        &self,
        remaining: &str,
        allow_retry: bool,
    ) -> Result<(Option<Statement<'_>>, usize)> {
        let policy = self.retry_policy.get();
        let can_retry = allow_retry && !self.is_budgeted() && self.busy_timeout_ms.get() > 0;
        let max_attempts = if can_retry {
            policy.max_attempts.max(1)
        } else {
            1
        };
        for attempt in 0..max_attempts {
            let attempt_guard = self.limit_attempt();
            let mut stmt_raw: *mut ffi::sqlite3_stmt = ptr::null_mut();
            let mut tail: *const c_char = ptr::null();
            // SAFETY: self.raw is valid; remaining bytes are passed with explicit byte length.
            let rc = unsafe {
                ffi::sqlite3_prepare_v2(
                    self.raw,
                    remaining.as_ptr() as *const c_char,
                    remaining.len() as c_int,
                    &mut stmt_raw,
                    &mut tail,
                )
            };
            if rc == ffi::SQLITE_OK {
                let consumed = if tail.is_null() {
                    remaining.len()
                } else {
                    (tail as usize).saturating_sub(remaining.as_ptr() as usize)
                };
                let stmt = if stmt_raw.is_null() {
                    None
                } else {
                    Some(Statement {
                        raw: stmt_raw,
                        db: self.raw,
                        conn: self,
                        columns: None,
                        has_yielded_row: false,
                        _borrow: PhantomData,
                    })
                };
                return Ok((stmt, consumed));
            }
            drop(attempt_guard);
            if is_busy_code(rc) {
                if self.write_wait_expired() {
                    return Err(busy_budget_exceeded());
                }
                if attempt + 1 < max_attempts && !self.is_budgeted() && self.busy_timeout_ms.get() > 0 {
                    self.sleep_busy_backoff(attempt, policy.backoff_unit);
                    continue;
                }
            }
            return Err(last_error(self.raw, rc));
        }
        unreachable!()
    }

    /// Execute one or more semicolon-separated SQL statements without parameter binding.
    ///
    /// Statements are prepared and stepped individually so a `SQLITE_BUSY` retry on
    /// a later statement never re-executes earlier already-committed statements.
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        self.execute_batch_inner(sql, true)
    }

    fn execute_batch_inner(&self, sql: &str, allow_retry: bool) -> Result<()> {
        if sql.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("SQL contains NUL byte".to_string()));
        }
        let mut remaining = sql;
        while !remaining.trim().is_empty() {
            let (stmt_opt, consumed) = self.prepare_next_with_retry(remaining, allow_retry)?;
            if let Some(mut stmt) = stmt_opt {
                stmt.step_done_with_retry(allow_retry)?;
            }
            if consumed == 0 || consumed >= remaining.len() {
                break;
            }
            remaining = &remaining[consumed..];
        }
        if sql_mentions_busy_timeout(sql) {
            self.refresh_base_busy_timeout_if_unpinned();
        }
        Ok(())
    }

    /// Prepare a single SQL statement.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        if sql.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("SQL contains NUL byte".to_string()));
        }
        let attempt_guard = self.limit_attempt();
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        // SAFETY: self.raw is valid; sql bytes are passed with explicit byte length.
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(
                self.raw,
                sql.as_ptr() as *const c_char,
                sql.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        drop(attempt_guard);
        if rc != ffi::SQLITE_OK {
            if is_busy_code(rc) && self.write_wait_expired() {
                return Err(busy_budget_exceeded());
            }
            return Err(last_error(self.raw, rc));
        }
        // Empty / comment-only SQL produces SQLITE_OK with a null stmt.
        Ok(Statement {
            raw: stmt,
            db: self.raw,
            conn: self,
            columns: None,
            has_yielded_row: false,
            _borrow: PhantomData,
        })
    }

    /// Execute a parameterized SQL statement and return the number of rows affected.
    pub fn execute(&self, sql: &str, params: &[&dyn ToSql]) -> Result<u64> {
        Ok(self.execute_detailed(sql, params)?.rows_affected)
    }

    /// Execute a parameterized SQL statement (supports multi-statement SQL when params are empty)
    /// and return rows affected + last_insert_rowid.
    pub fn execute_detailed(&self, sql: &str, params: &[&dyn ToSql]) -> Result<ExecuteResult> {
        if sql.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("SQL contains NUL byte".to_string()));
        }
        if params.is_empty() {
            let mut remaining = sql;
            let mut total_changes = 0u64;
            while !remaining.trim().is_empty() {
                let (stmt_opt, consumed) = self.prepare_next_with_retry(remaining, true)?;
                if let Some(mut stmt) = stmt_opt {
                    stmt.step_done()?;
                    total_changes = total_changes.saturating_add(self.changes());
                }
                if consumed == 0 || consumed >= remaining.len() {
                    break;
                }
                remaining = &remaining[consumed..];
            }
            if sql_mentions_busy_timeout(sql) {
                self.refresh_base_busy_timeout_if_unpinned();
            }
            return Ok(ExecuteResult {
                rows_affected: total_changes,
                last_insert_rowid: self.last_insert_rowid(),
            });
        }
        let mut stmt = self.prepare(sql)?;
        if stmt.raw.is_null() {
            return Ok(ExecuteResult::default());
        }
        stmt.bind_all(params)?;
        stmt.step_done()?;
        if sql_mentions_busy_timeout(sql) {
            self.refresh_base_busy_timeout_if_unpinned();
        }
        Ok(ExecuteResult {
            rows_affected: self.changes(),
            last_insert_rowid: self.last_insert_rowid(),
        })
    }

    /// Execute a parameterized statement using a slice of [`OwnedValue`]s.
    pub(crate) fn execute_owned(&self, sql: &str, params: &[OwnedValue]) -> Result<ExecuteResult> {
        let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
        self.execute_detailed(sql, &refs)
    }

    /// Query all rows as [`Row`]s.
    pub fn query_rows(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Vec<Row>> {
        let mut stmt = self.prepare(sql)?;
        if stmt.raw.is_null() {
            return Ok(Vec::new());
        }
        stmt.bind_all(params)?;
        let mut rows = Vec::new();
        while stmt.step_row()? {
            rows.push(stmt.read_row());
        }
        drop(stmt);
        if sql_mentions_busy_timeout(sql) {
            self.refresh_base_busy_timeout_if_unpinned();
        }
        Ok(rows)
    }

    pub(crate) fn query_rows_owned(&self, sql: &str, params: &[OwnedValue]) -> Result<Vec<Row>> {
        let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
        self.query_rows(sql, &refs)
    }

    /// Prepare a statement and bind owned parameters for incremental `sqlite3_step` streaming.
    pub(crate) fn prepare_raw_owned(
        &self,
        sql: &str,
        params: &[OwnedValue],
    ) -> Result<RawStatement> {
        if sql.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("SQL contains NUL byte".to_string()));
        }
        let attempt_guard = self.limit_attempt();
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        // SAFETY: self.raw is valid; sql bytes are passed with explicit byte length.
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(
                self.raw,
                sql.as_ptr() as *const c_char,
                sql.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        drop(attempt_guard);
        if rc != ffi::SQLITE_OK {
            if is_busy_code(rc) && self.write_wait_expired() {
                return Err(busy_budget_exceeded());
            }
            return Err(last_error(self.raw, rc));
        }
        let raw_stmt = RawStatement {
            raw: stmt,
            db: self.raw,
            columns: None,
            has_yielded_row: false,
            write_deadline: self.write_deadline.get(),
            busy_ceiling_ms: self.busy_timeout_ms.get().max(0),
            zero_wait: self.active_zero_waits.get() > 0,
        };
        if !raw_stmt.raw.is_null() {
            let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
            bind_raw_all(raw_stmt.raw, raw_stmt.db, &refs)?;
        }
        Ok(raw_stmt)
    }

    /// Query all rows and map each row through `f`.
    pub fn query_map<T, F>(&self, sql: &str, params: &[&dyn ToSql], mut f: F) -> Result<Vec<T>>
    where
        F: FnMut(&Row) -> Result<T>,
    {
        let mut stmt = self.prepare(sql)?;
        if stmt.raw.is_null() {
            return Ok(Vec::new());
        }
        stmt.bind_all(params)?;
        let mut out = Vec::new();
        while stmt.step_row()? {
            let row = stmt.read_row();
            out.push(f(&row)?);
        }
        Ok(out)
    }

    /// Query exactly one row, returning `Err(Error::RowNotFound)` if no rows match.
    pub fn query_row<T, F>(&self, sql: &str, params: &[&dyn ToSql], f: F) -> Result<T>
    where
        F: FnOnce(&Row) -> Result<T>,
    {
        self.query_optional(sql, params, f)?
            .ok_or(Error::RowNotFound)
    }

    /// Query at most one row, returning `Ok(None)` if no rows match.
    pub fn query_optional<T, F>(&self, sql: &str, params: &[&dyn ToSql], f: F) -> Result<Option<T>>
    where
        F: FnOnce(&Row) -> Result<T>,
    {
        let mut stmt = self.prepare(sql)?;
        if stmt.raw.is_null() {
            return Ok(None);
        }
        stmt.bind_all(params)?;
        if stmt.step_row()? {
            let row = stmt.read_row();
            Ok(Some(f(&row)?))
        } else {
            Ok(None)
        }
    }

    /// Query a single scalar value from column 0 of the first row.
    pub fn query_scalar<T>(&self, sql: &str, params: &[&dyn ToSql]) -> Result<T>
    where
        for<'r> T: FromSql<'r>,
    {
        self.query_row(sql, params, |row| row.try_get(0))
    }

    /// Query an optional single scalar value from column 0 of the first row.
    pub fn query_scalar_optional<T>(&self, sql: &str, params: &[&dyn ToSql]) -> Result<Option<T>>
    where
        for<'r> T: FromSql<'r>,
    {
        self.query_optional(sql, params, |row| row.try_get(0))
    }

    /// Execute `f` inside a `BEGIN IMMEDIATE` transaction, rolling back on error.
    ///
    /// When a [`BusyRetryPolicy`] is configured (and no [`WriteWaitGuard`] budget
    /// is active and `busy_timeout > 0`), retries `BEGIN IMMEDIATE;` on
    /// `SQLITE_BUSY` / `SQLITE_LOCKED` with bounded backoff.
    pub fn transaction<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Self) -> Result<T>,
    {
        let policy = self.retry_policy.get();
        let max_attempts = if !self.is_budgeted() && self.busy_timeout_ms.get() > 0 {
            policy.max_attempts.max(1)
        } else {
            1
        };
        for attempt in 0..max_attempts {
            match self.execute_batch_inner("BEGIN IMMEDIATE;", false) {
                Ok(()) => break,
                Err(err) if err.is_busy() && attempt + 1 < max_attempts => {
                    self.sleep_busy_backoff(attempt, policy.transaction_backoff_unit);
                }
                Err(err) => return Err(err),
            }
        }
        match f(self) {
            Ok(val) => {
                if let Err(err) = self.execute_batch("COMMIT;") {
                    let _ = self.execute_batch("ROLLBACK;");
                    return Err(err);
                }
                Ok(val)
            }
            Err(err) => {
                let _ = self.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }

    /// Begin a transaction (or nested `SAVEPOINT` if already in a transaction) with RAII rollback.
    pub fn begin(&self) -> Result<Transaction<'_>> {
        if self.is_in_transaction() {
            let name = format!("automater_sp_{:p}", self as *const Self);
            self.execute_batch(&format!("SAVEPOINT \"{name}\";"))?;
            Ok(Transaction {
                conn: self,
                savepoint: Some(name),
                finished: false,
            })
        } else {
            self.execute_batch("BEGIN;")?;
            Ok(Transaction {
                conn: self,
                savepoint: None,
                finished: false,
            })
        }
    }

    /// Obtain a thread-safe handle that can invoke `sqlite3_interrupt` on this connection.
    pub fn interrupt_handle(&self) -> InterruptHandle {
        InterruptHandle {
            raw: Arc::clone(&self.interrupt_raw),
        }
    }

    /// Explicitly close the connection.
    pub fn close(mut self) -> Result<()> {
        self.close_handle()
    }

    fn close_handle(&mut self) -> Result<()> {
        if self.raw.is_null() {
            return Ok(());
        }
        *self.interrupt_raw.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.clear_progress_handler();
        let mut db = PendingClose(RawDb(std::mem::replace(&mut self.raw, ptr::null_mut())));
        if let Err(error) = db.try_close() {
            // SQLITE_BUSY leaves the handle open. Transfer ownership together
            // with its live count, including on implicit close from Drop.
            if let Some(guard) = self.pool_live_guard.take() {
                guard.defer_close(db);
            }
            return Err(error);
        }
        drop(self.pool_live_guard.take());
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.close_handle();
    }
}

/// Sole owner of a handle removed from Connection, with callbacks disconnected.
pub(crate) struct PendingClose(RawDb);

impl PendingClose {
    pub(crate) fn try_close(&mut self) -> Result<()> {
        let RawDb(raw) = &mut self.0;
        // SAFETY: sqlite3_close leaves ownership with us on failure.
        let rc = unsafe { ffi::sqlite3_close(*raw) };
        if rc != ffi::SQLITE_OK {
            return Err(Error::Sqlite {
                code: rc,
                extended_code: rc,
                message: format!("sqlite3_close failed with code {rc}"),
            });
        }
        *raw = ptr::null_mut();
        Ok(())
    }
}

impl Drop for PendingClose {
    fn drop(&mut self) {
        let RawDb(raw) = self.0;
        if !raw.is_null() {
            // No pool remains to retry. The bundled SQLite exports close_v2
            // but libsqlite3-sys omits it. It defers cleanup until the last
            // statement/backup is gone, so it must never signal a pool drain.
            unsafe extern "C" {
                fn sqlite3_close_v2(db: *mut ffi::sqlite3) -> c_int;
            }
            // SAFETY: this is the last owner of the still-open handle.
            unsafe { sqlite3_close_v2(raw) };
        }
    }
}

/// RAII transaction guard that automatically rolls back on drop if not committed.
pub struct Transaction<'conn> {
    conn: &'conn Connection,
    savepoint: Option<String>,
    finished: bool,
}

impl<'conn> Transaction<'conn> {
    pub fn commit(mut self) -> Result<()> {
        self.finished = true;
        match &self.savepoint {
            Some(sp) => self.conn.execute_batch(&format!("RELEASE SAVEPOINT \"{sp}\";")),
            None => self.conn.execute_batch("COMMIT;"),
        }
    }

    pub fn rollback(mut self) -> Result<()> {
        self.finished = true;
        match &self.savepoint {
            Some(sp) => self
                .conn
                .execute_batch(&format!("ROLLBACK TO SAVEPOINT \"{sp}\"; RELEASE SAVEPOINT \"{sp}\";")),
            None => self.conn.execute_batch("ROLLBACK;"),
        }
    }
}

impl<'conn> std::ops::Deref for Transaction<'conn> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.finished {
            match &self.savepoint {
                Some(sp) => {
                    let _ = self.conn.execute_batch(&format!(
                        "ROLLBACK TO SAVEPOINT \"{sp}\"; RELEASE SAVEPOINT \"{sp}\";"
                    ));
                }
                None => {
                    let _ = self.conn.execute_batch("ROLLBACK;");
                }
            }
        }
    }
}

struct ZeroWaitGuard<'conn> {
    conn: &'conn Connection,
}

impl Drop for ZeroWaitGuard<'_> {
    fn drop(&mut self) {
        self.conn
            .active_zero_waits
            .set(self.conn.active_zero_waits.get().saturating_sub(1));
        self.conn.recompute_effective_timeouts();
    }
}

struct AttemptTimeoutGuard<'conn> {
    conn: &'conn Connection,
    restore_ms: c_int,
}

impl Drop for AttemptTimeoutGuard<'_> {
    fn drop(&mut self) {
        let ms = if self.conn.active_zero_waits.get() > 0 {
            0
        } else {
            self.restore_ms
        };
        // SAFETY: `conn` is borrowed for `'conn` and owns `self.conn.raw`.
        unsafe {
            ffi::sqlite3_busy_timeout(self.conn.raw, ms);
        }
    }
}

/// RAII guard installed by [`Connection::bound_write_waits`]. Removes this guard's
/// entry from the connection's active wait set on drop and recomputes the tightest
/// remaining deadline/ceiling (restoring the underlying timeout when empty).
pub struct WriteWaitGuard<'conn> {
    conn: &'conn Connection,
    id: u64,
}

impl Drop for WriteWaitGuard<'_> {
    fn drop(&mut self) {
        self.conn.pop_write_wait_token(self.id);
    }
}

/// A prepared SQLite statement.
pub struct Statement<'conn> {
    raw: *mut ffi::sqlite3_stmt,
    db: *mut ffi::sqlite3,
    conn: &'conn Connection,
    columns: Option<Arc<Vec<String>>>,
    has_yielded_row: bool,
    _borrow: PhantomData<&'conn Connection>,
}

impl<'conn> Statement<'conn> {
    pub fn reset(&mut self) {
        self.has_yielded_row = false;
        if !self.raw.is_null() {
            unsafe {
                ffi::sqlite3_reset(self.raw);
                ffi::sqlite3_clear_bindings(self.raw);
            }
        }
    }

    pub fn bind_all(&mut self, params: &[&dyn ToSql]) -> Result<()> {
        if self.raw.is_null() {
            return Ok(());
        }
        bind_raw_all(self.raw, self.db, params)
    }

    pub fn step_row(&mut self) -> Result<bool> {
        self.step_row_with_retry(true)
    }

    fn step_row_with_retry(&mut self, allow_retry: bool) -> Result<bool> {
        if self.raw.is_null() {
            return Ok(false);
        }
        let policy = self.conn.retry_policy.get();
        let can_retry_busy = allow_retry
            && !self.has_yielded_row
            && !self.conn.is_budgeted()
            && self.conn.busy_timeout_ms.get() > 0;
        let max_attempts = if can_retry_busy {
            policy.max_attempts.max(1)
        } else {
            1
        };
        for attempt in 0..max_attempts {
            let attempt_guard = self.conn.limit_attempt();
            // SAFETY: self.raw is a valid prepared statement.
            let rc = unsafe { ffi::sqlite3_step(self.raw) };
            match rc {
                ffi::SQLITE_ROW => {
                    self.has_yielded_row = true;
                    return Ok(true);
                }
                ffi::SQLITE_DONE => return Ok(false),
                code if is_busy_code(code) => {
                    drop(attempt_guard);
                    if !self.has_yielded_row {
                        // `SQLITE_BUSY` leaves the statement unusable until reset.
                        // Stepping again without resetting returns `SQLITE_MISUSE`.
                        unsafe {
                            ffi::sqlite3_reset(self.raw);
                        }
                    }
                    if self.conn.write_wait_expired() {
                        return Err(busy_budget_exceeded());
                    }
                    if !self.has_yielded_row
                        && allow_retry
                        && attempt + 1 < max_attempts
                        && !self.conn.is_budgeted()
                        && self.conn.busy_timeout_ms.get() > 0
                    {
                        self.conn.sleep_busy_backoff(attempt, policy.backoff_unit);
                        continue;
                    }
                    return Err(last_error(self.db, code));
                }
                code => return Err(last_error(self.db, code)),
            }
        }
        unreachable!()
    }

    pub fn step_done(&mut self) -> Result<()> {
        self.step_done_with_retry(true)
    }

    fn step_done_with_retry(&mut self, allow_retry: bool) -> Result<()> {
        while self.step_row_with_retry(allow_retry)? {}
        Ok(())
    }

    pub fn read_row(&mut self) -> Row {
        read_row_from_raw(self.raw, &mut self.columns)
    }

    /// Zero-allocation `INTEGER` read from column `col` after [`Statement::step_row`] returns `true`.
    pub fn column_i64(&self, col: usize) -> i64 {
        // SAFETY: caller reads after SQLITE_ROW.
        unsafe { ffi::sqlite3_column_int64(self.raw, col as c_int) }
    }

    /// Zero-allocation optional `TEXT` read from column `col` after [`Statement::step_row`] returns `true`.
    pub fn column_opt_text(&self, col: usize) -> Option<String> {
        let idx = col as c_int;
        // SAFETY: caller reads after SQLITE_ROW.
        unsafe {
            if ffi::sqlite3_column_type(self.raw, idx) == ffi::SQLITE_NULL {
                return None;
            }
            let ptr = ffi::sqlite3_column_text(self.raw, idx);
            if ptr.is_null() {
                return None;
            }
            let len = ffi::sqlite3_column_bytes(self.raw, idx).max(0) as usize;
            let slice = std::slice::from_raw_parts(ptr, len);
            Some(String::from_utf8_lossy(slice).into_owned())
        }
    }

    /// Zero-allocation `TEXT` read (empty string on NULL) from column `col` after [`Statement::step_row`] returns `true`.
    pub fn column_text(&self, col: usize) -> String {
        self.column_opt_text(col).unwrap_or_default()
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                ffi::sqlite3_finalize(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

/// Prepared statement handle used by incremental row streams.
///
/// The owner MUST ensure `RawStatement` is dropped (calling `sqlite3_finalize`)
/// before the associated SQLite connection is closed or returned to a pool.
pub(crate) struct RawStatement {
    raw: *mut ffi::sqlite3_stmt,
    db: *mut ffi::sqlite3,
    columns: Option<Arc<Vec<String>>>,
    has_yielded_row: bool,
    write_deadline: Option<Instant>,
    busy_ceiling_ms: c_int,
    zero_wait: bool,
}

// SAFETY: SQLite connections are opened with SQLITE_OPEN_FULLMUTEX and
// RawStatement is owned exclusively by a single cursor/stream.
unsafe impl Send for RawStatement {}

impl RawStatement {
    #[allow(dead_code)]
    pub(crate) fn next_row(&mut self) -> Result<Option<Row>> {
        if self.raw.is_null() {
            return Ok(None);
        }
        let restore_ms = if !self.zero_wait {
            self.write_deadline.map(|deadline| {
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(c_int::MAX as u128) as c_int;
                let ms = remaining.min(self.busy_ceiling_ms.max(0)).max(0);
                // SAFETY: `self.db` is valid while `RawStatement` is owned.
                unsafe {
                    ffi::sqlite3_busy_timeout(self.db, ms);
                }
                self.busy_ceiling_ms.max(0)
            })
        } else {
            None
        };
        // SAFETY: self.raw is a valid prepared statement.
        let rc = unsafe { ffi::sqlite3_step(self.raw) };
        if let Some(restore) = restore_ms {
            unsafe {
                ffi::sqlite3_busy_timeout(self.db, restore);
            }
        }
        match rc {
            ffi::SQLITE_ROW => {
                self.has_yielded_row = true;
                Ok(Some(read_row_from_raw(self.raw, &mut self.columns)))
            }
            ffi::SQLITE_DONE => Ok(None),
            code if is_busy_code(code) => {
                if !self.has_yielded_row {
                    unsafe {
                        ffi::sqlite3_reset(self.raw);
                    }
                }
                if self
                    .write_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    return Err(busy_budget_exceeded());
                }
                Err(last_error(self.db, code))
            }
            code => Err(last_error(self.db, code)),
        }
    }

    pub(crate) fn next_row_on(&mut self, conn: &Connection) -> Result<Option<Row>> {
        if self.raw.is_null() {
            return Ok(None);
        }
        let attempt_guard = conn.limit_attempt();
        // SAFETY: self.raw is a valid prepared statement.
        let rc = unsafe { ffi::sqlite3_step(self.raw) };
        drop(attempt_guard);
        match rc {
            ffi::SQLITE_ROW => {
                self.has_yielded_row = true;
                Ok(Some(read_row_from_raw(self.raw, &mut self.columns)))
            }
            ffi::SQLITE_DONE => Ok(None),
            code if is_busy_code(code) => {
                if !self.has_yielded_row {
                    unsafe {
                        ffi::sqlite3_reset(self.raw);
                    }
                }
                if conn.write_wait_expired() {
                    return Err(busy_budget_exceeded());
                }
                Err(last_error(self.db, code))
            }
            code => Err(last_error(self.db, code)),
        }
    }
}

impl Drop for RawStatement {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                ffi::sqlite3_finalize(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

fn bind_raw_all(
    raw: *mut ffi::sqlite3_stmt,
    db: *mut ffi::sqlite3,
    params: &[&dyn ToSql],
) -> Result<()> {
    for (idx, param) in params.iter().enumerate() {
        let pos = (idx + 1) as c_int;
        let val = param.to_sql();
        let rc = unsafe {
            match val {
                SqlValue::Null => ffi::sqlite3_bind_null(raw, pos),
                SqlValue::Integer(n) => ffi::sqlite3_bind_int64(raw, pos, n),
                SqlValue::Real(v) => ffi::sqlite3_bind_double(raw, pos, v),
                SqlValue::Text(s) => ffi::sqlite3_bind_text(
                    raw,
                    pos,
                    s.as_ptr() as *const c_char,
                    s.len() as c_int,
                    ffi::SQLITE_TRANSIENT(),
                ),
                SqlValue::TextBytes(b) => ffi::sqlite3_bind_text(
                    raw,
                    pos,
                    b.as_ptr() as *const c_char,
                    b.len() as c_int,
                    ffi::SQLITE_TRANSIENT(),
                ),
                SqlValue::Blob(b) => {
                    let ptr = if b.is_empty() {
                        ptr::NonNull::<u8>::dangling().as_ptr() as *const c_void
                    } else {
                        b.as_ptr() as *const c_void
                    };
                    ffi::sqlite3_bind_blob(
                        raw,
                        pos,
                        ptr,
                        b.len() as c_int,
                        ffi::SQLITE_TRANSIENT(),
                    )
                }
            }
        };
        if rc != ffi::SQLITE_OK {
            return Err(last_error(db, rc));
        }
    }
    Ok(())
}

fn read_row_from_raw(
    raw: *mut ffi::sqlite3_stmt,
    columns_cache: &mut Option<Arc<Vec<String>>>,
) -> Row {
    let col_count = unsafe { ffi::sqlite3_column_count(raw) }.max(0) as usize;
    let columns = columns_cache
        .get_or_insert_with(|| {
            let mut names = Vec::with_capacity(col_count);
            for i in 0..col_count {
                let ptr = unsafe { ffi::sqlite3_column_name(raw, i as c_int) };
                let name = if ptr.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
                };
                names.push(name);
            }
            Arc::new(names)
        })
        .clone();

    let mut values = Vec::with_capacity(col_count);
    for i in 0..col_count {
        let idx = i as c_int;
        let val = unsafe {
            match ffi::sqlite3_column_type(raw, idx) {
                ffi::SQLITE_NULL => OwnedValue::Null,
                ffi::SQLITE_INTEGER => OwnedValue::Integer(ffi::sqlite3_column_int64(raw, idx)),
                ffi::SQLITE_FLOAT => OwnedValue::Real(ffi::sqlite3_column_double(raw, idx)),
                ffi::SQLITE_TEXT => {
                    let ptr = ffi::sqlite3_column_text(raw, idx);
                    let len = ffi::sqlite3_column_bytes(raw, idx).max(0) as usize;
                    if ptr.is_null() || len == 0 {
                        OwnedValue::Text(Vec::new())
                    } else {
                        OwnedValue::Text(std::slice::from_raw_parts(ptr, len).to_vec())
                    }
                }
                ffi::SQLITE_BLOB => {
                    let ptr = ffi::sqlite3_column_blob(raw, idx) as *const u8;
                    let len = ffi::sqlite3_column_bytes(raw, idx).max(0) as usize;
                    if ptr.is_null() || len == 0 {
                        OwnedValue::Blob(Vec::new())
                    } else {
                        OwnedValue::Blob(std::slice::from_raw_parts(ptr, len).to_vec())
                    }
                }
                _ => OwnedValue::Null,
            }
        };
        values.push(val);
    }

    Row::new(columns, values)
}

fn sql_mentions_busy_timeout(sql: &str) -> bool {
    sql.as_bytes()
        .windows(12)
        .any(|w| w.eq_ignore_ascii_case(b"busy_timeout"))
}

fn last_error_message(db: *mut ffi::sqlite3) -> String {
    unsafe {
        let ptr = ffi::sqlite3_errmsg(db);
        if ptr.is_null() {
            "unknown sqlite error".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

fn last_error(db: *mut ffi::sqlite3, code: c_int) -> Error {
    let extended_code = unsafe { ffi::sqlite3_extended_errcode(db) };
    Error::Sqlite {
        code,
        extended_code: if extended_code != 0 { extended_code } else { code },
        message: last_error_message(db),
    }
}
