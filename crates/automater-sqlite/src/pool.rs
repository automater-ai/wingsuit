use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::connection::{Connection, OpenOptions, PendingClose};
use crate::error::{Error, Result};

struct PoolWaiter {
    id: u64,
    waker: Waker,
    deadline: Instant,
}

struct PoolState {
    idle: Vec<Connection>,
    checked_out: usize,
    live_handles: usize,
    // Keep both the native handle and its count until a retry physically closes it.
    failed_closes: Vec<(PendingClose, PoolLiveGuard)>,
    closed: bool,
    next_waiter_id: u64,
    waiters: Vec<PoolWaiter>,
    timeout_watcher_running: bool,
}

pub(crate) struct PoolLiveGuard {
    // An idle connection is owned by PoolInner. It must never keep its owner alive.
    inner: Weak<PoolInner>,
}

impl PoolLiveGuard {
    pub(crate) fn defer_close(self, db: PendingClose) {
        if let Some(inner) = self.inner.upgrade() {
            let mut state = inner.state.lock().unwrap_or_else(|p| p.into_inner());
            state.failed_closes.push((db, self));
            inner.condvar.notify_all();
        }
    }
}

impl Drop for PoolLiveGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else { return };
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.live_handles = state.live_handles.saturating_sub(1);
        if state.closed && state.checked_out == 0 && state.live_handles == 0 {
            inner.condvar.notify_all();
        }
    }
}

type OnConnectHook = Arc<dyn Fn(&mut Connection) -> Result<()> + Send + Sync>;
type BeforeAcquireHook = Arc<dyn Fn(&mut Connection) -> Result<bool> + Send + Sync>;

struct PoolInner {
    options: OpenOptions,
    max_connections: usize,
    acquire_timeout: Duration,
    after_connect: Option<OnConnectHook>,
    before_acquire: Option<BeforeAcquireHook>,
    state: Mutex<PoolState>,
    condvar: Condvar,
}

impl PoolInner {
    fn open_reserved(&self, guard: PoolLiveGuard) -> Result<Connection> {
        let mut conn = Connection::open_with(&self.options)?;
        conn.set_pool_live_guard(guard);
        if let Some(hook) = &self.after_connect {
            hook(&mut conn)?;
        }
        Ok(conn)
    }
}

/// A lightweight, synchronous, thread-safe SQLite connection pool.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<PoolInner>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("filename", &self.inner.options.filename)
            .field("max_connections", &self.inner.max_connections)
            .finish()
    }
}

impl Pool {
    /// Create a new pool with the given [`OpenOptions`], `max_connections`, and `acquire_timeout`.
    /// Immediately opens and validates one connection to fail fast on bad paths or corrupt DBs.
    pub fn connect_with(
        options: OpenOptions,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> Result<Self> {
        Self::connect_with_hooks(options, max_connections, acquire_timeout, None, None)
    }

    pub(crate) fn connect_with_hooks(
        options: OpenOptions,
        max_connections: u32,
        acquire_timeout: Duration,
        after_connect: Option<OnConnectHook>,
        before_acquire: Option<BeforeAcquireHook>,
    ) -> Result<Self> {
        let mut first = Connection::open_with(&options)?;
        if let Some(hook) = &after_connect {
            hook(&mut first)?;
        }
        // Plain `:memory:` databases are per-connection; keep a single shared connection
        // so all queries through the pool observe the same in-memory database.
        let effective_max = if options.in_memory && options.filename == Path::new(":memory:") {
            1
        } else {
            max_connections.max(1) as usize
        };
        let inner = Arc::new(PoolInner {
            options,
            max_connections: effective_max,
            acquire_timeout,
            after_connect,
            before_acquire,
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                checked_out: 0,
                live_handles: 1,
                failed_closes: Vec::new(),
                closed: false,
                next_waiter_id: 1,
                waiters: Vec::new(),
                timeout_watcher_running: false,
            }),
            condvar: Condvar::new(),
        });
        first.set_pool_live_guard(PoolLiveGuard {
            inner: Arc::downgrade(&inner),
        });
        inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .idle
            .push(first);
        Ok(Self { inner })
    }

    /// Create a lazy pool without immediately opening a connection.
    pub fn connect_lazy_with(
        options: OpenOptions,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> Self {
        Self::connect_lazy_with_hooks(options, max_connections, acquire_timeout, None, None)
    }

    pub(crate) fn connect_lazy_with_hooks(
        options: OpenOptions,
        max_connections: u32,
        acquire_timeout: Duration,
        after_connect: Option<OnConnectHook>,
        before_acquire: Option<BeforeAcquireHook>,
    ) -> Self {
        let effective_max = if options.in_memory && options.filename == Path::new(":memory:") {
            1
        } else {
            max_connections.max(1) as usize
        };
        Self {
            inner: Arc::new(PoolInner {
                options,
                max_connections: effective_max,
                acquire_timeout,
                after_connect,
                before_acquire,
                state: Mutex::new(PoolState {
                    idle: Vec::new(),
                    checked_out: 0,
                    live_handles: 0,
                    failed_closes: Vec::new(),
                    closed: false,
                    next_waiter_id: 1,
                    waiters: Vec::new(),
                    timeout_watcher_running: false,
                }),
                condvar: Condvar::new(),
            }),
        }
    }

    /// Acquire a connection from the pool, blocking up to `acquire_timeout`.
    pub fn acquire(&self) -> Result<PooledConnection> {
        let deadline = Instant::now() + self.inner.acquire_timeout;
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        loop {
            if state.closed {
                return Err(Error::PoolClosed);
            }
            if let Some(mut conn) = state.idle.pop() {
                state.checked_out += 1;
                if let Some(hook) = self.inner.before_acquire.clone() {
                    drop(state);
                    let keep = hook(&mut conn).unwrap_or(false);
                    if keep {
                        return Ok(PooledConnection {
                            pool: Arc::clone(&self.inner),
                            conn: Some(conn),
                        });
                    }
                    // Drop rejected handle outside `state` lock so `PoolLiveGuard::drop`
                    // decrements `live_handles` after `sqlite3_close` completes.
                    drop(conn);
                    let waiter = {
                        state = self
                            .inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.checked_out = state.checked_out.saturating_sub(1);
                        if state.closed && state.checked_out == 0 && state.live_handles == 0 {
                            self.inner.condvar.notify_all();
                        } else {
                            self.inner.condvar.notify_one();
                        }
                        pop_one_waiter(&mut state)
                    };
                    if let Some(w) = waiter {
                        w.wake();
                    }
                    continue;
                }
                return Ok(PooledConnection {
                    pool: Arc::clone(&self.inner),
                    conn: Some(conn),
                });
            }
            if state.checked_out < self.inner.max_connections {
                state.checked_out += 1;
                state.live_handles += 1;
                let live_guard = PoolLiveGuard {
                    inner: Arc::downgrade(&self.inner),
                };
                drop(state);
                let opened = self.inner.open_reserved(live_guard);
                match opened {
                    Ok(conn) => {
                        return Ok(PooledConnection {
                            pool: Arc::clone(&self.inner),
                            conn: Some(conn),
                        });
                    }
                    Err(err) => {
                        let waiter = {
                            let mut guard = self
                                .inner
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.checked_out = guard.checked_out.saturating_sub(1);
                            if guard.closed && guard.checked_out == 0 && guard.live_handles == 0 {
                                self.inner.condvar.notify_all();
                            } else {
                                self.inner.condvar.notify_one();
                            }
                            pop_one_waiter(&mut guard)
                        };
                        if let Some(w) = waiter {
                            w.wake();
                        }
                        return Err(err);
                    }
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::PoolTimedOut);
            }
            let wait = deadline.saturating_duration_since(now);
            let (guard, timeout_res) = self
                .inner
                .condvar
                .wait_timeout(state, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if timeout_res.timed_out() && state.idle.is_empty() && state.checked_out >= self.inner.max_connections {
                return Err(Error::PoolTimedOut);
            }
        }
    }

    /// Attempt to acquire a connection without blocking.
    pub fn try_acquire(&self) -> Option<PooledConnection> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if state.closed {
                return None;
            }
            if let Some(mut conn) = state.idle.pop() {
                state.checked_out += 1;
                if let Some(hook) = self.inner.before_acquire.clone() {
                    drop(state);
                    let keep = hook(&mut conn).unwrap_or(false);
                    if keep {
                        return Some(PooledConnection {
                            pool: Arc::clone(&self.inner),
                            conn: Some(conn),
                        });
                    }
                    drop(conn);
                    let waiter = {
                        state = self
                            .inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.checked_out = state.checked_out.saturating_sub(1);
                        if state.closed && state.checked_out == 0 && state.live_handles == 0 {
                            self.inner.condvar.notify_all();
                        } else {
                            self.inner.condvar.notify_one();
                        }
                        pop_one_waiter(&mut state)
                    };
                    if let Some(w) = waiter {
                        w.wake();
                    }
                    continue;
                }
                return Some(PooledConnection {
                    pool: Arc::clone(&self.inner),
                    conn: Some(conn),
                });
            }
            if state.checked_out < self.inner.max_connections {
                state.checked_out += 1;
                state.live_handles += 1;
                let live_guard = PoolLiveGuard {
                    inner: Arc::downgrade(&self.inner),
                };
                drop(state);
                let opened = self.inner.open_reserved(live_guard);
                return match opened {
                    Ok(conn) => Some(PooledConnection {
                        pool: Arc::clone(&self.inner),
                        conn: Some(conn),
                    }),
                    Err(_) => {
                        let waiter = {
                            let mut guard = self
                                .inner
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.checked_out = guard.checked_out.saturating_sub(1);
                            if guard.closed && guard.checked_out == 0 && guard.live_handles == 0 {
                                self.inner.condvar.notify_all();
                            } else {
                                self.inner.condvar.notify_one();
                            }
                            pop_one_waiter(&mut guard)
                        };
                        if let Some(w) = waiter {
                            w.wake();
                        }
                        None
                    }
                };
            }
            return None;
        }
    }

    pub(crate) fn acquire_timeout(&self) -> Duration {
        self.inner.acquire_timeout
    }

    /// Create a pollable, non-blocking acquisition state for async consumers.
    ///
    /// Connection opening (`Connection::open_with`) and pool hooks (`before_acquire`,
    /// `after_connect`) are offloaded onto a worker thread so polling never blocks
    /// the async executor. Dropping [`PoolAcquire`] unregisters any pending waiter
    /// so cancelled futures never consume wakeups.
    pub(crate) fn acquire_async(&self, deadline: Instant) -> PoolAcquire {
        PoolAcquire {
            pool: self.clone(),
            deadline,
            waiter_id: None,
            in_flight: None,
        }
    }

    pub(crate) fn cancel_waiter(&self, waiter_id: u64) {
        let next_waiter = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(pos) = state.waiters.iter().position(|w| w.id == waiter_id) {
                state.waiters.remove(pos);
                None
            } else if !state.closed
                && (!state.idle.is_empty() || state.checked_out < self.inner.max_connections)
            {
                pop_one_waiter(&mut state)
            } else {
                None
            }
        };
        if let Some(w) = next_waiter {
            w.wake();
        }
    }

    fn ensure_timeout_watcher(&self, state: &mut PoolState) {
        if !state.timeout_watcher_running {
            state.timeout_watcher_running = true;
            let inner = Arc::clone(&self.inner);
            std::thread::spawn(move || {
                loop {
                    let expired = {
                        let mut guard = inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if guard.closed || guard.waiters.is_empty() {
                            guard.timeout_watcher_running = false;
                            break;
                        }
                        let now = Instant::now();
                        let mut expired = Vec::new();
                        let mut remaining = Vec::new();
                        for waiter in std::mem::take(&mut guard.waiters) {
                            if waiter.deadline <= now {
                                expired.push(waiter.waker);
                            } else {
                                remaining.push(waiter);
                            }
                        }
                        guard.waiters = remaining;
                        if !expired.is_empty() {
                            expired
                        } else if let Some(min_dl) =
                            guard.waiters.iter().map(|w| w.deadline).min()
                        {
                            let wait = min_dl.saturating_duration_since(Instant::now());
                            if !wait.is_zero() {
                                let _ = inner.condvar.wait_timeout(guard, wait);
                            }
                            continue;
                        } else {
                            guard.timeout_watcher_running = false;
                            break;
                        }
                    };
                    for w in expired {
                        w.wake();
                    }
                }
            });
        }
    }

    pub fn connect_options(&self) -> &OpenOptions {
        &self.inner.options
    }

    pub fn is_closed(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .closed
    }

    /// Close the pool, dropping all idle connections and rejecting future acquires.
    pub fn close(&self) {
        let (idle, waiters) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            self.inner.condvar.notify_all();
            let waiters: Vec<Waker> = std::mem::take(&mut state.waiters)
                .into_iter()
                .map(|w| w.waker)
                .collect();
            (std::mem::take(&mut state.idle), waiters)
        };
        drop(idle);
        for w in waiters {
            w.wake();
        }
    }

    /// Close the pool and wait up to `timeout` for all currently checked-out
    /// and detached SQLite connections to be physically closed. Returns
    /// `Err(Error::PoolTimedOut)` if any handle remains open at the deadline.
    /// A failed SQLite close is retried once per drain and its error propagated
    /// if still pinned. Finalize the outstanding statement before draining again.
    pub fn close_and_drain(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        self.close();
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.checked_out > 0 || state.live_handles > 0 {
            if let Some((mut db, guard)) = state.failed_closes.pop() {
                // Both sqlite3_close and the guard's destructor must run unlocked.
                drop(state);
                if let Err(error) = db.try_close() {
                    guard.defer_close(db);
                    return Err(error);
                }
                drop(guard);
                state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::PoolTimedOut);
            }
            let wait = deadline.saturating_duration_since(now);
            let (guard, timeout_res) = self
                .inner
                .condvar
                .wait_timeout(state, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if timeout_res.timed_out() && (state.checked_out > 0 || state.live_handles > 0) {
                return Err(Error::PoolTimedOut);
            }
        }
        Ok(())
    }
}

fn pop_one_waiter(state: &mut PoolState) -> Option<Waker> {
    if state.waiters.is_empty() {
        None
    } else {
        Some(state.waiters.remove(0).waker)
    }
}

enum InFlightOutcome {
    Ready(Result<PooledConnection>),
    Retry,
}

struct InFlightState {
    outcome: Option<InFlightOutcome>,
    waker: Option<Waker>,
    cancelled: bool,
}

fn deliver_in_flight(shared: &Arc<Mutex<InFlightState>>, outcome: InFlightOutcome) {
    let (waker, orphaned) = {
        let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
        if guard.cancelled {
            (None, Some(outcome))
        } else {
            guard.outcome = Some(outcome);
            (guard.waker.take(), None)
        }
    };
    drop(orphaned);
    if let Some(w) = waker {
        w.wake();
    }
}

/// Pollable connection acquisition state with cancellation-safe waiter registration
/// and worker-thread offloading for blocking open/hook work.
pub(crate) struct PoolAcquire {
    pool: Pool,
    deadline: Instant,
    waiter_id: Option<u64>,
    in_flight: Option<Arc<Mutex<InFlightState>>>,
}

impl PoolAcquire {
    pub(crate) fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Result<PooledConnection>> {
        loop {
            if let Some(in_flight) = &self.in_flight {
                let outcome = {
                    let mut guard = in_flight.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(outcome) = guard.outcome.take() {
                        Some(outcome)
                    } else {
                        guard.waker = Some(cx.waker().clone());
                        None
                    }
                };
                match outcome {
                    Some(InFlightOutcome::Ready(res)) => {
                        self.in_flight = None;
                        return Poll::Ready(res);
                    }
                    Some(InFlightOutcome::Retry) => {
                        self.in_flight = None;
                        continue;
                    }
                    None => return Poll::Pending,
                }
            }

            let mut state = self
                .pool
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let clear_waiter = |waiter_id: &mut Option<u64>, state: &mut PoolState| {
                if let Some(id) = waiter_id.take() {
                    if let Some(pos) = state.waiters.iter().position(|w| w.id == id) {
                        state.waiters.remove(pos);
                    }
                }
            };

            if state.closed {
                clear_waiter(&mut self.waiter_id, &mut state);
                return Poll::Ready(Err(Error::PoolClosed));
            }

            if let Some(mut conn) = state.idle.pop() {
                clear_waiter(&mut self.waiter_id, &mut state);
                state.checked_out += 1;
                if let Some(hook) = self.pool.inner.before_acquire.clone() {
                    drop(state);
                    let shared = Arc::new(Mutex::new(InFlightState {
                        outcome: None,
                        waker: Some(cx.waker().clone()),
                        cancelled: false,
                    }));
                    self.in_flight = Some(Arc::clone(&shared));
                    let inner = Arc::clone(&self.pool.inner);
                    std::thread::spawn(move || {
                        let keep = hook(&mut conn).unwrap_or(false);
                        if keep {
                            let pooled = PooledConnection {
                                pool: inner,
                                conn: Some(conn),
                            };
                            deliver_in_flight(&shared, InFlightOutcome::Ready(Ok(pooled)));
                        } else {
                            drop(conn);
                            let waiter = {
                                let mut guard = inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                guard.checked_out = guard.checked_out.saturating_sub(1);
                                if guard.closed && guard.checked_out == 0 && guard.live_handles == 0 {
                                    inner.condvar.notify_all();
                                } else {
                                    inner.condvar.notify_one();
                                }
                                pop_one_waiter(&mut guard)
                            };
                            if let Some(w) = waiter {
                                w.wake();
                            }
                            deliver_in_flight(&shared, InFlightOutcome::Retry);
                        }
                    });
                    return Poll::Pending;
                }
                return Poll::Ready(Ok(PooledConnection {
                    pool: Arc::clone(&self.pool.inner),
                    conn: Some(conn),
                }));
            }

            if state.checked_out < self.pool.inner.max_connections {
                clear_waiter(&mut self.waiter_id, &mut state);
                state.checked_out += 1;
                state.live_handles += 1;
                let live_guard = PoolLiveGuard {
                    inner: Arc::downgrade(&self.pool.inner),
                };
                drop(state);
                let shared = Arc::new(Mutex::new(InFlightState {
                    outcome: None,
                    waker: Some(cx.waker().clone()),
                    cancelled: false,
                }));
                self.in_flight = Some(Arc::clone(&shared));
                let inner = Arc::clone(&self.pool.inner);
                std::thread::spawn(move || {
                    let opened = inner.open_reserved(live_guard);
                    match opened {
                        Ok(conn) => {
                            let pooled = PooledConnection {
                                pool: inner,
                                conn: Some(conn),
                            };
                            deliver_in_flight(&shared, InFlightOutcome::Ready(Ok(pooled)));
                        }
                        Err(err) => {
                            let waiter = {
                                let mut guard = inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                guard.checked_out = guard.checked_out.saturating_sub(1);
                                if guard.closed && guard.checked_out == 0 && guard.live_handles == 0 {
                                    inner.condvar.notify_all();
                                } else {
                                    inner.condvar.notify_one();
                                }
                                pop_one_waiter(&mut guard)
                            };
                            if let Some(w) = waiter {
                                w.wake();
                            }
                            deliver_in_flight(&shared, InFlightOutcome::Ready(Err(err)));
                        }
                    }
                });
                return Poll::Pending;
            }

            if Instant::now() >= self.deadline {
                clear_waiter(&mut self.waiter_id, &mut state);
                return Poll::Ready(Err(Error::PoolTimedOut));
            }

            let id = match self.waiter_id {
                Some(id) => id,
                None => {
                    let id = state.next_waiter_id;
                    state.next_waiter_id = state.next_waiter_id.wrapping_add(1).max(1);
                    self.waiter_id = Some(id);
                    id
                }
            };
            if let Some(existing) = state.waiters.iter_mut().find(|w| w.id == id) {
                existing.waker = cx.waker().clone();
                existing.deadline = self.deadline;
            } else {
                state.waiters.push(PoolWaiter {
                    id,
                    waker: cx.waker().clone(),
                    deadline: self.deadline,
                });
            }
            self.pool.ensure_timeout_watcher(&mut state);
            return Poll::Pending;
        }
    }
}

impl Drop for PoolAcquire {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            self.pool.cancel_waiter(id);
        }
        if let Some(in_flight) = self.in_flight.take() {
            let orphaned = {
                let mut guard = in_flight.lock().unwrap_or_else(|p| p.into_inner());
                guard.cancelled = true;
                guard.waker = None;
                guard.outcome.take()
            };
            drop(orphaned);
        }
    }
}

/// A connection checked out from a [`Pool`]; returned automatically on drop.
pub struct PooledConnection {
    pool: Arc<PoolInner>,
    conn: Option<Connection>,
}

impl PooledConnection {
    /// Detach the connection from the pool without returning it (e.g., on explicit close).
    ///
    /// Note: the detached `Connection` keeps its physical [`PoolLiveGuard`] until
    /// [`Connection::close`] or `Drop` completes, so [`Pool::close_and_drain`] waits
    /// until the underlying SQLite handle is actually closed.
    pub fn detach(mut self) -> Connection {
        let conn = self.conn.take().expect("PooledConnection already detached");
        let waiter = {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.checked_out = state.checked_out.saturating_sub(1);
            if state.closed && state.checked_out == 0 && state.live_handles == 0 {
                self.pool.condvar.notify_all();
            } else {
                self.pool.condvar.notify_one();
            }
            pop_one_waiter(&mut state)
        };
        if let Some(w) = waiter {
            w.wake();
        }
        conn
    }
}

impl Deref for PooledConnection {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("PooledConnection alive")
    }
}

impl DerefMut for PooledConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("PooledConnection alive")
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        // Ensure any abandoned transaction is rolled back before reusing the connection.
        if conn.is_in_transaction() {
            let _ = conn.execute_batch("ROLLBACK;");
        }
        let (waiter, close_conn) = {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.checked_out = state.checked_out.saturating_sub(1);
            let close_conn = if !state.closed {
                state.idle.push(conn);
                self.pool.condvar.notify_one();
                None
            } else {
                self.pool.condvar.notify_one();
                Some(conn)
            };
            (pop_one_waiter(&mut state), close_conn)
        };
        // Drop closed connection outside `state` lock so `sqlite3_close` completes BEFORE
        // `PoolLiveGuard::drop` decrements `live_handles` and wakes `close_and_drain`.
        drop(close_conn);
        if let Some(w) = waiter {
            w.wake();
        }
    }
}
