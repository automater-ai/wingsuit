// SPDX-License-Identifier: MIT
//! Minimal, safe RAII wrapper around `libsqlite3-sys` (=0.30.1, bundled FTS5).
//! Keeps SQLite synchronous and Tokio-free while unifying on the exact
//! workspace `libsqlite3-sys` ABI without adding new crates.

use crate::types::{IndexError, Result};
use libsqlite3_sys as ffi;
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::time::Duration;

const BUSY_TIMEOUT_MS: c_int = 5_000;
const MAX_BUSY_RETRIES: usize = 6;

pub enum SqlValue<'a> {
    Null,
    Int(i64),
    Text(&'a str),
}

pub struct Connection {
    raw: *mut ffi::sqlite3,
}

// SQLite is compiled with FULLMUTEX/serialized default in libsqlite3-sys;
// owning Connection across threads is safe when synchronized by a Mutex.
unsafe impl Send for Connection {}

impl Connection {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let path_str = path.to_str().ok_or_else(|| {
            IndexError::InvalidRequest("index path is not valid UTF-8".to_string())
        })?;
        let conn = Self::open_raw(
            path_str,
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_FULLMUTEX,
        )?;
        conn.configure_pragmas()?;
        Ok(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Self::open_raw(
            ":memory:",
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_FULLMUTEX,
        )?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(conn)
    }

    fn open_raw(target: &str, flags: c_int) -> Result<Self> {
        let c_target = CString::new(target)
            .map_err(|_| IndexError::InvalidRequest("sqlite path contains NUL byte".to_string()))?;
        let mut raw: *mut ffi::sqlite3 = ptr::null_mut();
        // SAFETY: c_target is NUL-terminated; raw receives the connection handle.
        let rc = unsafe { ffi::sqlite3_open_v2(c_target.as_ptr(), &mut raw, flags, ptr::null()) };
        if rc != ffi::SQLITE_OK {
            let msg = if raw.is_null() {
                format!("sqlite3_open_v2 failed with code {rc}")
            } else {
                let text = last_error_message(raw);
                unsafe {
                    ffi::sqlite3_close(raw);
                }
                text
            };
            return Err(IndexError::Sqlite {
                code: rc,
                message: msg,
            });
        }
        // SAFETY: raw is a live sqlite3 handle.
        unsafe {
            ffi::sqlite3_busy_timeout(raw, BUSY_TIMEOUT_MS);
        }
        Ok(Self { raw })
    }

    fn configure_pragmas(&self) -> Result<()> {
        self.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;",
        )
    }

    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        let c_sql = CString::new(sql)
            .map_err(|_| IndexError::InvalidRequest("SQL contains NUL byte".to_string()))?;
        for attempt in 0..MAX_BUSY_RETRIES {
            let mut errmsg: *mut c_char = ptr::null_mut();
            // SAFETY: raw is valid and c_sql is NUL-terminated.
            let rc = unsafe {
                ffi::sqlite3_exec(self.raw, c_sql.as_ptr(), None, ptr::null_mut(), &mut errmsg)
            };
            if rc == ffi::SQLITE_OK {
                return Ok(());
            }
            let message = if !errmsg.is_null() {
                // SAFETY: SQLite allocates errmsg with sqlite3_malloc.
                let s = unsafe { CStr::from_ptr(errmsg).to_string_lossy().into_owned() };
                unsafe {
                    ffi::sqlite3_free(errmsg as *mut c_void);
                }
                s
            } else {
                last_error_message(self.raw)
            };
            if is_busy(rc) && attempt + 1 < MAX_BUSY_RETRIES {
                std::thread::sleep(Duration::from_millis(25 * (attempt as u64 + 1)));
                continue;
            }
            return Err(IndexError::Sqlite { code: rc, message });
        }
        unreachable!()
    }

    pub fn execute(&self, sql: &str, params: &[SqlValue<'_>]) -> Result<usize> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        stmt.step_done()?;
        // SAFETY: raw is valid.
        let changes = unsafe { ffi::sqlite3_changes(self.raw) };
        Ok(changes.max(0) as usize)
    }

    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let c_sql = CString::new(sql)
            .map_err(|_| IndexError::InvalidRequest("SQL contains NUL byte".to_string()))?;
        let mut stmt: *mut ffi::sqlite3_stmt = ptr::null_mut();
        // SAFETY: raw is valid; c_sql is NUL-terminated.
        let rc = unsafe {
            ffi::sqlite3_prepare_v2(
                self.raw,
                c_sql.as_ptr(),
                sql.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != ffi::SQLITE_OK || stmt.is_null() {
            return Err(IndexError::Sqlite {
                code: rc,
                message: last_error_message(self.raw),
            });
        }
        Ok(Statement {
            raw: stmt,
            db: self.raw,
            _borrow: PhantomData,
        })
    }

    pub fn query_one_i64(&self, sql: &str, params: &[SqlValue<'_>]) -> Result<Option<i64>> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        if stmt.step_row()? {
            Ok(Some(stmt.col_i64(0)))
        } else {
            Ok(None)
        }
    }

    pub fn query_one_text(&self, sql: &str, params: &[SqlValue<'_>]) -> Result<Option<String>> {
        let mut stmt = self.prepare(sql)?;
        stmt.bind_all(params)?;
        if stmt.step_row()? {
            Ok(stmt.col_opt_text(0))
        } else {
            Ok(None)
        }
    }

    /// Execute `f` inside a `BEGIN IMMEDIATE` transaction with bounded retry
    /// on `SQLITE_BUSY` / `SQLITE_LOCKED`.
    pub fn transaction<F, T>(&self, mut f: F) -> Result<T>
    where
        F: FnMut(&Self) -> Result<T>,
    {
        for attempt in 0..MAX_BUSY_RETRIES {
            match self.execute_batch("BEGIN IMMEDIATE;") {
                Ok(()) => break,
                Err(IndexError::Sqlite { code, .. })
                    if is_busy(code) && attempt + 1 < MAX_BUSY_RETRIES =>
                {
                    std::thread::sleep(Duration::from_millis(30 * (attempt as u64 + 1)));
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
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: owned connection handle.
            unsafe {
                ffi::sqlite3_close(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

pub struct Statement<'conn> {
    raw: *mut ffi::sqlite3_stmt,
    db: *mut ffi::sqlite3,
    _borrow: PhantomData<&'conn Connection>,
}

impl<'conn> Statement<'conn> {
    pub fn reset(&mut self) {
        // SAFETY: stmt is live.
        unsafe {
            ffi::sqlite3_reset(self.raw);
            ffi::sqlite3_clear_bindings(self.raw);
        }
    }

    pub fn bind_all(&mut self, params: &[SqlValue<'_>]) -> Result<()> {
        for (idx, value) in params.iter().enumerate() {
            let pos = (idx + 1) as c_int;
            // SAFETY: stmt is live and SQLITE_TRANSIENT instructs SQLite to copy text.
            let rc = unsafe {
                match value {
                    SqlValue::Null => ffi::sqlite3_bind_null(self.raw, pos),
                    SqlValue::Int(n) => ffi::sqlite3_bind_int64(self.raw, pos, *n),
                    SqlValue::Text(s) => ffi::sqlite3_bind_text(
                        self.raw,
                        pos,
                        s.as_ptr() as *const c_char,
                        s.len() as c_int,
                        ffi::SQLITE_TRANSIENT(),
                    ),
                }
            };
            if rc != ffi::SQLITE_OK {
                return Err(IndexError::Sqlite {
                    code: rc,
                    message: last_error_message(self.db),
                });
            }
        }
        Ok(())
    }

    pub fn step_row(&mut self) -> Result<bool> {
        for attempt in 0..MAX_BUSY_RETRIES {
            // SAFETY: stmt is live.
            let rc = unsafe { ffi::sqlite3_step(self.raw) };
            match rc {
                ffi::SQLITE_ROW => return Ok(true),
                ffi::SQLITE_DONE => return Ok(false),
                code if is_busy(code) && attempt + 1 < MAX_BUSY_RETRIES => {
                    std::thread::sleep(Duration::from_millis(25 * (attempt as u64 + 1)));
                }
                code => {
                    return Err(IndexError::Sqlite {
                        code,
                        message: last_error_message(self.db),
                    });
                }
            }
        }
        unreachable!()
    }

    pub fn step_done(&mut self) -> Result<()> {
        while self.step_row()? {}
        Ok(())
    }

    pub fn col_i64(&self, col: c_int) -> i64 {
        // SAFETY: caller reads after SQLITE_ROW.
        unsafe { ffi::sqlite3_column_int64(self.raw, col) }
    }

    pub fn col_opt_text(&self, col: c_int) -> Option<String> {
        // SAFETY: caller reads after SQLITE_ROW.
        unsafe {
            if ffi::sqlite3_column_type(self.raw, col) == ffi::SQLITE_NULL {
                return None;
            }
            let ptr = ffi::sqlite3_column_text(self.raw, col);
            if ptr.is_null() {
                return None;
            }
            let len = ffi::sqlite3_column_bytes(self.raw, col).max(0) as usize;
            let slice = std::slice::from_raw_parts(ptr, len);
            Some(String::from_utf8_lossy(slice).into_owned())
        }
    }

    pub fn col_text(&self, col: c_int) -> String {
        self.col_opt_text(col).unwrap_or_default()
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: owned statement handle.
            unsafe {
                ffi::sqlite3_finalize(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

fn is_busy(code: c_int) -> bool {
    let base = code & 0xff;
    base == ffi::SQLITE_BUSY || base == ffi::SQLITE_LOCKED
}

fn last_error_message(db: *mut ffi::sqlite3) -> String {
    // SAFETY: db is a live sqlite3 handle.
    unsafe {
        let ptr = ffi::sqlite3_errmsg(db);
        if ptr.is_null() {
            "unknown sqlite error".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}
