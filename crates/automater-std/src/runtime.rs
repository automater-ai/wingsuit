//! Minimal pure-`std` async execution utilities (`block_on`, `spawn_blocking`, `sleep`).
//!
//! Keeps downstream non-HTTP crates free of external async runtime dependencies.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

struct ThreadSignal {
    thread: std::thread::Thread,
    notified: AtomicBool,
}

impl Wake for ThreadSignal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.notified.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

/// Drive a `Future` to completion on the current thread using `std::thread::park`.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let signal = Arc::new(ThreadSignal {
        thread: std::thread::current(),
        notified: AtomicBool::new(false),
    });
    let waker = Waker::from(Arc::clone(&signal));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(future);

    loop {
        signal.notified.store(false, Ordering::Release);
        if let Poll::Ready(output) = fut.as_mut().poll(&mut cx) {
            return output;
        }
        while !signal.notified.swap(false, Ordering::AcqRel) {
            std::thread::park();
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct JoinError;

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("blocking task panicked")
    }
}

impl std::error::Error for JoinError {}

struct BlockingSlot<T> {
    result: Option<Result<T, JoinError>>,
    waker: Option<Waker>,
}

pub struct BlockingHandle<T> {
    slot: Arc<Mutex<BlockingSlot<T>>>,
}

impl<T> Future for BlockingHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(res) = guard.result.take() {
            Poll::Ready(res)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Run a synchronous closure on a dedicated OS thread and await its result.
pub fn spawn_blocking<F, T>(f: F) -> BlockingHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let slot = Arc::new(Mutex::new(BlockingSlot {
        result: None,
        waker: None,
    }));
    let slot_bg = Arc::clone(&slot);
    if let Err(_) = std::thread::Builder::new()
        .name("automater-blocking".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
                .map_err(|_| JoinError);
            let mut guard = slot_bg.lock().unwrap_or_else(|e| e.into_inner());
            guard.result = Some(outcome);
            if let Some(waker) = guard.waker.take() {
                waker.wake();
            }
        })
    {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.result = Some(Err(JoinError));
    }
    BlockingHandle { slot }
}

struct SleepState {
    ready: bool,
    cancelled: bool,
    waker: Option<Waker>,
}

pub struct Sleep {
    deadline: Instant,
    state: Arc<(Mutex<SleepState>, Condvar)>,
    started: bool,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let now = Instant::now();
        if now >= self.deadline {
            return Poll::Ready(());
        }
        let state = Arc::clone(&self.state);
        {
            let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
            if guard.ready {
                return Poll::Ready(());
            }
            guard.waker = Some(cx.waker().clone());
        }
        if !self.started {
            self.started = true;
            let deadline = self.deadline;
            let state_bg = Arc::clone(&self.state);
            let _ = std::thread::Builder::new()
                .name("automater-sleep".into())
                .spawn(move || {
                    let mut guard = state_bg.0.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if guard.cancelled {
                            return;
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            guard.ready = true;
                            if let Some(waker) = guard.waker.take() {
                                drop(guard);
                                waker.wake();
                            }
                            return;
                        }
                        let (ng, _) = state_bg.1.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                        guard = ng;
                    }
                });
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        let mut guard = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.cancelled = true;
        self.state.1.notify_all();
    }
}

/// Sleep asynchronously for `duration` using pure `std` timing.
pub fn sleep(duration: Duration) -> Sleep {
    Sleep {
        deadline: Instant::now() + duration,
        state: Arc::new((
            Mutex::new(SleepState {
                ready: duration.is_zero(),
                cancelled: false,
                waker: None,
            }),
            Condvar::new(),
        )),
        started: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_on_spawn_blocking_and_sleep_work_without_tokio() {
        let out = block_on(async {
            let v = spawn_blocking(|| 21 * 2).await.unwrap();
            sleep(Duration::from_millis(5)).await;
            v
        });
        assert_eq!(out, 42);
    }
}
