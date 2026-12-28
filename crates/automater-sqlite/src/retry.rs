use std::time::{Duration, Instant};

/// Configuration for bounded `SQLITE_BUSY` / `SQLITE_LOCKED` retries on
/// [`crate::Connection::execute_batch`], [`crate::Connection::transaction`], and
/// [`crate::Statement::step_row`] (which invokes `sqlite3_reset` before retrying
/// so SQLite never degrades into `SQLITE_MISUSE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusyRetryPolicy {
    /// Total attempts before returning `SQLITE_BUSY` / `SQLITE_LOCKED`
    /// (`1` disables Rust-level retries).
    pub max_attempts: usize,
    /// Linear sleep unit for statement/batch retries (`backoff_unit * (attempt + 1)`),
    /// clamped by any active [`crate::WriteWaitGuard`] deadline.
    pub backoff_unit: Duration,
    /// Linear sleep unit for [`crate::Connection::transaction`] (`BEGIN IMMEDIATE;`)
    /// retries, clamped by any active [`crate::WriteWaitGuard`] deadline.
    pub transaction_backoff_unit: Duration,
}

impl BusyRetryPolicy {
    /// Single-attempt policy (no Rust-level backoff retries).
    pub const NONE: Self = Self {
        max_attempts: 1,
        backoff_unit: Duration::ZERO,
        transaction_backoff_unit: Duration::ZERO,
    };

    /// Bounded retry policy with `sqlite3_reset` + linear backoff on busy errors.
    pub const fn bounded_reset(max_attempts: usize, backoff_unit: Duration) -> Self {
        Self {
            max_attempts: if max_attempts == 0 { 1 } else { max_attempts },
            backoff_unit,
            transaction_backoff_unit: backoff_unit,
        }
    }

    /// Override the `BEGIN IMMEDIATE;` transaction retry backoff unit.
    pub const fn with_transaction_backoff_unit(mut self, unit: Duration) -> Self {
        self.transaction_backoff_unit = unit;
        self
    }
}

impl Default for BusyRetryPolicy {
    fn default() -> Self {
        Self::NONE
    }
}

/// Bounded exponential-backoff retry for `SQLITE_BUSY`-class failures on
/// self-contained, re-runnable operations (such as transactions).
///
/// Non-busy errors pass through immediately on the first failure.
pub fn retry_on_busy<T, E, F, P, C>(
    max_retries: u32,
    base_delay: Duration,
    mut is_busy: P,
    mut on_retry: C,
    mut operation: F,
) -> std::result::Result<T, E>
where
    F: FnMut() -> std::result::Result<T, E>,
    P: FnMut(&E) -> bool,
    C: FnMut(u32, Duration, Duration, &E),
{
    let mut attempt: u32 = 0;
    loop {
        let started = Instant::now();
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < max_retries && is_busy(&error) => {
                attempt += 1;
                let factor = 1_u32 << (attempt - 1).min(6);
                let delay = base_delay.saturating_mul(factor);
                on_retry(attempt, started.elapsed(), delay, &error);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Bounded fixed-interval wait for a `SQLITE_BUSY`-class writer lock to clear
/// within `budget`. Non-busy errors pass through immediately.
pub fn wait_out_busy<T, E, F, P, C>(
    budget: Duration,
    interval: Duration,
    mut is_busy: P,
    mut on_retry: C,
    mut operation: F,
) -> std::result::Result<T, E>
where
    F: FnMut() -> std::result::Result<T, E>,
    P: FnMut(&E) -> bool,
    C: FnMut(u32, &E),
{
    let deadline = Instant::now() + budget;
    let mut attempt: u32 = 0;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if is_busy(&error) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(error);
                }
                attempt += 1;
                on_retry(attempt, &error);
                let pause = interval.min(deadline.saturating_duration_since(now));
                if !pause.is_zero() {
                    std::thread::sleep(pause);
                }
                if Instant::now() >= deadline {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
}
