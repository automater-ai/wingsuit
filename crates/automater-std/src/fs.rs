//! File locking helpers backed by Rust 1.89+ `std::fs::File` locks.

use std::fs::{File, TryLockError};
use std::io;

/// Attempt an exclusive non-blocking lock on `file`.
/// Returns `Ok(true)` if acquired, `Ok(false)` if another holder currently owns the lock.
pub fn try_lock_exclusive(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Acquire an exclusive blocking lock on `file`.
pub fn lock_exclusive(file: &File) -> io::Result<()> {
    file.lock()
}

/// Attempt a shared non-blocking lock on `file`.
/// Returns `Ok(true)` if acquired, `Ok(false)` if an exclusive lock is held.
pub fn try_lock_shared(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Acquire a shared blocking lock on `file`.
pub fn lock_shared(file: &File) -> io::Result<()> {
    file.lock_shared()
}

/// Release any lock held by `file`.
pub fn unlock(file: &File) -> io::Result<()> {
    file.unlock()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn exclusive_and_shared_locks_coordinate_and_unlock() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "automater-std-lock-{}-{nonce}.lock",
            std::process::id()
        ));

        let f1 = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .unwrap();
        let f2 = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();

        assert!(try_lock_exclusive(&f1).unwrap());
        assert!(!try_lock_exclusive(&f2).unwrap());
        assert!(!try_lock_shared(&f2).unwrap());

        unlock(&f1).unwrap();
        assert!(try_lock_exclusive(&f2).unwrap());
        unlock(&f2).unwrap();

        assert!(try_lock_shared(&f1).unwrap());
        assert!(try_lock_shared(&f2).unwrap());
        unlock(&f1).unwrap();
        unlock(&f2).unwrap();

        drop(f1);
        drop(f2);
        let _ = std::fs::remove_file(&path);
    }
}
