// SPDX-License-Identifier: MIT
//! Thin Recall adapter over `automater-sqlite` adding owner-only directory and
//! sidecar permission hardening (`0o700` / `0o600`, no symlinks).

use crate::types::{IndexError, Result};
pub(crate) use automater_sqlite::CheckpointMode;
use automater_sqlite::{
    BusyRetryPolicy, Error as SqliteError, JournalMode, OpenOptions, Synchronous, ToSql,
    WriteWaitGuard,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
const BUSY_RETRY_POLICY: BusyRetryPolicy = BusyRetryPolicy::bounded_reset(6, Duration::from_millis(25))
    .with_transaction_backoff_unit(Duration::from_millis(30));

pub enum SqlValue<'a> {
    Null,
    Int(i64),
    Text(&'a str),
}

impl ToSql for SqlValue<'_> {
    fn to_sql(&self) -> automater_sqlite::SqlValue<'_> {
        match self {
            SqlValue::Null => automater_sqlite::SqlValue::Null,
            SqlValue::Int(n) => automater_sqlite::SqlValue::Integer(*n),
            SqlValue::Text(s) => automater_sqlite::SqlValue::Text(s),
        }
    }
}

fn map_sqlite_error(err: SqliteError) -> IndexError {
    match err {
        SqliteError::Sqlite { code, message, .. } => IndexError::Sqlite { code, message },
        SqliteError::InvalidInput(msg) => IndexError::InvalidRequest(msg),
        SqliteError::Io(err) => IndexError::Io(err),
        other => IndexError::Sqlite {
            code: other.primary_code().unwrap_or(1),
            message: other.to_string(),
        },
    }
}

pub struct Connection {
    inner: automater_sqlite::Connection,
}

impl Connection {
    pub fn open(path: &Path) -> Result<Self> {
        if path.to_str().is_none() {
            return Err(IndexError::InvalidRequest(
                "index path is not valid UTF-8".to_string(),
            ));
        }
        let db_file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                IndexError::InvalidRequest("index path must name a database file".to_string())
            })?;
        validate_sqlite_file_targets(path)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                ensure_recall_dir_owner_only(parent, db_file_name)?;
            }
        }
        harden_sqlite_permissions(path)?;
        let inner = OpenOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(JournalMode::Wal)
            .synchronous(Synchronous::Normal)
            .foreign_keys(true)
            .pragma("temp_store", "MEMORY")
            .busy_timeout(BUSY_TIMEOUT)
            .busy_retry_policy(BUSY_RETRY_POLICY)
            .open()
            .map_err(map_sqlite_error)?;
        harden_sqlite_permissions(path)?;
        Ok(Self { inner })
    }

    pub fn open_in_memory() -> Result<Self> {
        let inner = OpenOptions::new()
            .in_memory()
            .foreign_keys(true)
            .busy_timeout(BUSY_TIMEOUT)
            .busy_retry_policy(BUSY_RETRY_POLICY)
            .open()
            .map_err(map_sqlite_error)?;
        Ok(Self { inner })
    }

    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        self.inner.execute_batch(sql).map_err(map_sqlite_error)
    }

    pub fn execute(&self, sql: &str, params: &[SqlValue<'_>]) -> Result<usize> {
        let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
        self.inner
            .execute(sql, &refs)
            .map(|n| n as usize)
            .map_err(map_sqlite_error)
    }

    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        let inner = self.inner.prepare(sql).map_err(map_sqlite_error)?;
        Ok(Statement { inner })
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
        // Note: `automater_sqlite::Connection::transaction` passes `&automater_sqlite::Connection`
        // and maps `automater_sqlite::Result`. Keep `Connection` wrapper ergonomics directly
        // while delegating the busy-retry `BEGIN IMMEDIATE` / `COMMIT` / `ROLLBACK` semantics.
        let mut slot: Option<Result<T>> = None;
        let tx_res = self.inner.transaction(|_| {
            match f(self) {
                Ok(val) => {
                    slot = Some(Ok(val));
                    Ok(())
                }
                Err(err) => {
                    slot = Some(Err(err));
                    Err(SqliteError::InvalidInput("transaction aborted".to_string()))
                }
            }
        });
        match slot {
            Some(Ok(val)) => {
                tx_res.map_err(map_sqlite_error)?;
                Ok(val)
            }
            Some(Err(err)) => Err(err),
            None => Err(map_sqlite_error(
                tx_res.expect_err("transaction failed before closure ran"),
            )),
        }
    }

    /// Checkpoint the WAL using shared zero-wait `Truncate` / non-blocking `Passive`
    /// semantics from `automater-sqlite`.
    pub(crate) fn wal_checkpoint(&self, mode: CheckpointMode) -> Result<()> {
        self.inner.wal_checkpoint(mode).map_err(map_sqlite_error)?;
        Ok(())
    }

    /// Cap write-lock waits at `budget` until the returned [`WriteWaitGuard`] drops.
    pub(crate) fn bound_write_waits(&self, budget: Duration) -> WriteWaitGuard<'_> {
        self.inner.bound_write_waits(budget)
    }
}

pub struct Statement<'conn> {
    inner: automater_sqlite::Statement<'conn>,
}

impl<'conn> Statement<'conn> {
    pub fn reset(&mut self) {
        self.inner.reset();
    }

    pub fn bind_all(&mut self, params: &[SqlValue<'_>]) -> Result<()> {
        let refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
        self.inner.bind_all(&refs).map_err(map_sqlite_error)
    }

    pub fn step_row(&mut self) -> Result<bool> {
        self.inner.step_row().map_err(map_sqlite_error)
    }

    pub fn step_done(&mut self) -> Result<()> {
        self.inner.step_done().map_err(map_sqlite_error)
    }

    pub fn col_i64(&self, col: usize) -> i64 {
        self.inner.column_i64(col)
    }

    pub fn col_opt_text(&self, col: usize) -> Option<String> {
        self.inner.column_opt_text(col)
    }

    pub fn col_text(&self, col: usize) -> String {
        self.inner.column_text(col)
    }
}

pub(crate) fn validate_existing_recall_dir(dir: &Path, db_file_name: &str) -> Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(IndexError::InvalidRequest(format!(
                    "recall index directory must not be a symlink: {}",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(IndexError::InvalidRequest(format!(
                    "recall index directory path is not a directory: {}",
                    dir.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    }

    let wal_name = format!("{db_file_name}-wal");
    let shm_name = format!("{db_file_name}-shm");
    let journal_name = format!("{db_file_name}-journal");
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(IndexError::InvalidRequest(format!(
                "refusing to open recall index in directory with non-Recall entries: {}",
                dir.display()
            )));
        };
        let allowed = name_str == db_file_name
            || name_str == wal_name
            || name_str == shm_name
            || name_str == journal_name
            || name_str == crate::paths::CONFIG_FILE_NAME;
        if !allowed {
            return Err(IndexError::InvalidRequest(format!(
                "refusing to open recall index in unrelated directory {} (found '{}')",
                dir.display(),
                name_str
            )));
        }
    }
    Ok(true)
}

fn ensure_recall_dir_owner_only(path: &Path, db_file_name: &str) -> Result<()> {
    let existed = validate_existing_recall_dir(path, db_file_name)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !existed {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
            let meta = std::fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(IndexError::InvalidRequest(format!(
                    "recall index directory must be a real directory: {}",
                    path.display()
                )));
            }
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        if !existed {
            std::fs::create_dir_all(path)?;
        }
        Ok(())
    }
}

fn sqlite_sidecar_paths(path: &Path) -> [PathBuf; 4] {
    let mut out = [
        path.to_path_buf(),
        PathBuf::new(),
        PathBuf::new(),
        PathBuf::new(),
    ];
    for (idx, suffix) in ["-wal", "-shm", "-journal"].iter().enumerate() {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        out[idx + 1] = PathBuf::from(os);
    }
    out
}

fn validate_sqlite_file_targets(path: &Path) -> Result<()> {
    for target in sqlite_sidecar_paths(path) {
        match std::fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(IndexError::InvalidRequest(format!(
                        "sqlite path must not be a symlink: {}",
                        target.display()
                    )));
                }
                if !meta.is_file() {
                    return Err(IndexError::InvalidRequest(format!(
                        "sqlite path exists but is not a regular file: {}",
                        target.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

pub(crate) fn harden_sqlite_permissions(path: &Path) -> Result<()> {
    validate_sqlite_file_targets(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for target in sqlite_sidecar_paths(path) {
            match std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}
