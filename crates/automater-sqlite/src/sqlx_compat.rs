//! Zero-macro, zero-async-runtime compatibility facade over `automater-sqlite`
//! matching the `sqlx::sqlite` subset used across the workspace.
//!
//! All async methods return immediately-ready futures (`std::future::ready`) backed
//! by synchronous `libsqlite3-sys` calls — zero proc-macros, zero `sqlx`, zero `tokio`.

use std::borrow::Cow;
use std::fmt;
use std::future::{ready, Future, Ready};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::os::raw::c_int;
use std::path::Path;
use std::pin::Pin;
use std::ptr::NonNull;
use std::str::FromStr;
use std::sync::{
    atomic::{AtomicBool, Ordering as AtomicOrdering},
    mpsc::{self, TryRecvError},
    Arc, Mutex,
};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::connection::{
    CheckpointMode, Connection as InnerConnection, ExecuteResult, InterruptHandle, JournalMode,
    OpenOptions, RawStatement, Synchronous, WalCheckpointResult,
};
use crate::error::Error as CoreError;
use crate::pool::{Pool as InnerPool, PoolAcquire, PooledConnection as InnerPooledConnection};
use crate::value::{FromSql, OwnedValue, Row as CoreRow, RowIndex, ToSql};

/// Marker type for SQLite (mirrors `sqlx::Sqlite`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Sqlite;

/// Type alias matching `sqlx::SqlitePool`.
pub type SqlitePool = Pool<Sqlite>;

/// Result alias matching `sqlx::Result`.
pub type Result<T, E = Error> = std::result::Result<T, E>;

// ---------------------------------------------------------------------------
// Error & DatabaseError
// ---------------------------------------------------------------------------

pub trait DatabaseError: std::error::Error + Send + Sync + 'static {
    fn message(&self) -> &str;
    fn code(&self) -> Option<Cow<'_, str>>;
    fn is_unique_violation(&self) -> bool {
        false
    }
    fn is_foreign_key_violation(&self) -> bool {
        false
    }
}

#[derive(Debug)]
struct SqliteDatabaseError {
    extended_code: i32,
    message: String,
}

impl fmt::Display for SqliteDatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "error returned from database: (code: {}) {}",
            self.extended_code, self.message
        )
    }
}

impl std::error::Error for SqliteDatabaseError {}

impl DatabaseError for SqliteDatabaseError {
    fn message(&self) -> &str {
        &self.message
    }

    fn code(&self) -> Option<Cow<'_, str>> {
        Some(Cow::Owned(self.extended_code.to_string()))
    }

    fn is_unique_violation(&self) -> bool {
        matches!(
            self.extended_code,
            libsqlite3_sys::SQLITE_CONSTRAINT_UNIQUE
                | libsqlite3_sys::SQLITE_CONSTRAINT_PRIMARYKEY
        )
    }

    fn is_foreign_key_violation(&self) -> bool {
        self.extended_code == libsqlite3_sys::SQLITE_CONSTRAINT_FOREIGNKEY
    }
}

#[derive(Debug)]
pub enum Error {
    Database(Box<dyn DatabaseError>),
    RowNotFound,
    ColumnNotFound(String),
    ColumnIndexOutOfBounds {
        index: usize,
        len: usize,
    },
    ColumnDecode {
        index: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    PoolTimedOut,
    PoolClosed,
    Io(std::io::Error),
    Configuration(Box<dyn std::error::Error + Send + Sync>),
    Protocol(String),
}

impl Error {
    pub fn as_database_error(&self) -> Option<&dyn DatabaseError> {
        match self {
            Error::Database(err) => Some(err.as_ref()),
            _ => None,
        }
    }

    /// True if this error is `SQLITE_BUSY` (including `SQLITE_BUSY_SNAPSHOT`,
    /// `SQLITE_BUSY_RECOVERY`, `SQLITE_BUSY_TIMEOUT`) or `SQLITE_LOCKED`.
    pub fn is_busy(&self) -> bool {
        match self {
            Error::Database(db) => {
                let code_busy = db
                    .code()
                    .and_then(|c| c.parse::<i32>().ok())
                    .is_some_and(crate::error::is_busy_code);
                code_busy
                    || db.message().contains("database is locked")
                    || db.message().contains("database is busy")
            }
            _ => false,
        }
    }

    /// True if this error is `SQLITE_CORRUPT` (11 / extended) or `SQLITE_NOTADB` (26).
    pub fn is_corrupt(&self) -> bool {
        match self {
            Error::Database(db) => {
                let code_corrupt = db
                    .code()
                    .and_then(|c| c.parse::<i32>().ok())
                    .is_some_and(|code| {
                        matches!(
                            code & 0xff,
                            libsqlite3_sys::SQLITE_CORRUPT | libsqlite3_sys::SQLITE_NOTADB
                        )
                    });
                code_corrupt
                    || db.message().contains("database disk image is malformed")
                    || db.message().contains("file is not a database")
            }
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Database(err) => fmt::Display::fmt(err, f),
            Error::RowNotFound => write!(f, "no rows returned by a query that expected to return at least one row"),
            Error::ColumnNotFound(name) => write!(f, "no column found for name: {name}"),
            Error::ColumnIndexOutOfBounds { index, len } => {
                write!(f, "column index out of bounds: the len is {len}, but the index is {index}")
            }
            Error::ColumnDecode { index, source } => {
                write!(f, "error occurred while decoding column {index}: {source}")
            }
            Error::PoolTimedOut => write!(f, "pool timed out while waiting for an open connection"),
            Error::PoolClosed => write!(f, "attempted to acquire a connection on a closed pool"),
            Error::Io(err) => write!(f, "error communicating with database: {err}"),
            Error::Configuration(err) => write!(f, "error with configuration: {err}"),
            Error::Protocol(msg) => write!(f, "protocol error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Database(err) => Some(err.as_ref()),
            Error::ColumnDecode { source, .. } => Some(source.as_ref()),
            Error::Io(err) => Some(err),
            Error::Configuration(err) => Some(err.as_ref()),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct StringError(String);
impl fmt::Display for StringError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StringError {}

impl From<CoreError> for Error {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Sqlite {
                extended_code,
                message,
                ..
            } => Error::Database(Box::new(SqliteDatabaseError {
                extended_code,
                message,
            })),
            CoreError::RowNotFound => Error::RowNotFound,
            CoreError::ColumnNotFound(name) => Error::ColumnNotFound(name),
            CoreError::ColumnIndexOutOfBounds { index, len } => {
                Error::ColumnIndexOutOfBounds { index, len }
            }
            CoreError::ColumnDecode { index, message } => Error::ColumnDecode {
                index,
                source: Box::new(StringError(message)),
            },
            CoreError::PoolTimedOut => Error::PoolTimedOut,
            CoreError::PoolClosed => Error::PoolClosed,
            CoreError::Io(io) => Error::Io(io),
            CoreError::InvalidInput(msg) => Error::Configuration(Box::new(StringError(msg))),
        }
    }
}

// ---------------------------------------------------------------------------
// ValueRef, Type, Decode, Row, FromRow
// ---------------------------------------------------------------------------

pub trait ValueRef {
    fn is_null(&self) -> bool;
}

impl ValueRef for &OwnedValue {
    fn is_null(&self) -> bool {
        OwnedValue::is_null(self)
    }
}

impl ValueRef for OwnedValue {
    fn is_null(&self) -> bool {
        OwnedValue::is_null(self)
    }
}

pub trait Type<DB> {}
pub trait Decode<'r, DB>: Sized {
    fn decode(value: &'r OwnedValue) -> std::result::Result<Self, String>;
}

impl<T> Type<Sqlite> for T {}

impl<'r, T: Decode<'r, Sqlite>> Decode<'r, Sqlite> for Option<T> {
    fn decode(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Null => Ok(None),
            other => T::decode(other).map(Some),
        }
    }
}

macro_rules! impl_decode_from_sql {
    ($($ty:ty),*) => {
        $(
            impl<'r> Decode<'r, Sqlite> for $ty {
                fn decode(value: &'r OwnedValue) -> std::result::Result<Self, String> {
                    <$ty as FromSql<'r>>::from_sql(value)
                }
            }
        )*
    };
}

impl_decode_from_sql!(
    OwnedValue,
    &'r str,
    String,
    &'r [u8],
    Vec<u8>,
    bool,
    i8,
    i16,
    i32,
    i64,
    isize,
    u8,
    u16,
    u32,
    u64,
    usize,
    f32,
    f64
);

/// Row wrapper matching `sqlx::sqlite::SqliteRow`.
#[derive(Clone, Debug)]
pub struct SqliteRow(pub(crate) CoreRow);

pub trait Row {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn try_get_raw<I: RowIndex>(&self, index: I) -> Result<&OwnedValue>;
    fn try_get<'r, T: Decode<'r, Sqlite> + Type<Sqlite>, I: RowIndex>(&'r self, index: I) -> Result<T>;
    fn get<'r, T: Decode<'r, Sqlite> + Type<Sqlite>, I: RowIndex>(&'r self, index: I) -> T {
        self.try_get(index).expect("Row::get failed")
    }
}

impl Row for SqliteRow {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn try_get_raw<I: RowIndex>(&self, index: I) -> Result<&OwnedValue> {
        self.0.try_get_raw(index).map_err(Error::from)
    }

    fn try_get<'r, T: Decode<'r, Sqlite> + Type<Sqlite>, I: RowIndex>(&'r self, index: I) -> Result<T> {
        let raw = self.0.try_get_raw(index).map_err(Error::from)?;
        T::decode(raw).map_err(|msg| Error::ColumnDecode {
            index: index.display_label(),
            source: Box::new(StringError(msg)),
        })
    }
}

pub trait FromRow<'r, R>: Sized {
    fn from_row(row: &'r R) -> Result<Self>;
}

macro_rules! impl_from_row_tuple {
    ($(($idx:tt, $T:ident)),+) => {
        impl<'r, $($T),+> FromRow<'r, SqliteRow> for ($($T,)+)
        where
            $($T: Decode<'r, Sqlite> + Type<Sqlite>),+
        {
            fn from_row(row: &'r SqliteRow) -> Result<Self> {
                Ok(($(row.try_get::<$T, usize>($idx)?,)+))
            }
        }
    };
}

impl_from_row_tuple!((0, T0));
impl_from_row_tuple!((0, T0), (1, T1));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10), (11, T11));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10), (11, T11), (12, T12));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10), (11, T11), (12, T12), (13, T13));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10), (11, T11), (12, T12), (13, T13), (14, T14));
impl_from_row_tuple!((0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7), (8, T8), (9, T9), (10, T10), (11, T11), (12, T12), (13, T13), (14, T14), (15, T15));

// ---------------------------------------------------------------------------
// Options & Pool
// ---------------------------------------------------------------------------

pub type SqliteJournalMode = JournalMode;
pub type SqliteSynchronous = Synchronous;

#[derive(Clone, Debug)]
pub struct SqliteConnectOptions(pub(crate) OpenOptions);

impl Default for SqliteConnectOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl SqliteConnectOptions {
    pub fn new() -> Self {
        Self(OpenOptions::new())
    }

    pub fn filename(mut self, path: impl AsRef<Path>) -> Self {
        self.0 = self.0.filename(path);
        self
    }

    pub fn in_memory(mut self, in_memory: bool) -> Self {
        if in_memory {
            self.0 = self.0.in_memory();
        }
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.0 = self.0.read_only(read_only);
        self
    }

    pub fn immutable(mut self, immutable: bool) -> Self {
        self.0 = self.0.immutable(immutable);
        self
    }

    pub fn create_if_missing(mut self, create: bool) -> Self {
        self.0 = self.0.create_if_missing(create);
        self
    }

    pub fn busy_timeout(mut self, timeout: Duration) -> Self {
        self.0 = self.0.busy_timeout(timeout);
        self
    }

    pub fn journal_mode(mut self, mode: SqliteJournalMode) -> Self {
        self.0 = self.0.journal_mode(mode);
        self
    }

    pub fn synchronous(mut self, sync: SqliteSynchronous) -> Self {
        self.0 = self.0.synchronous(sync);
        self
    }

    pub fn foreign_keys(mut self, on: bool) -> Self {
        self.0 = self.0.foreign_keys(on);
        self
    }

    pub fn pragma(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.0 = self.0.pragma(key, value);
        self
    }

    pub fn get_filename(&self) -> &Path {
        self.0.get_filename()
    }
}

impl AsRef<SqliteConnectOptions> for SqliteConnectOptions {
    fn as_ref(&self) -> &SqliteConnectOptions {
        self
    }
}

impl FromStr for SqliteConnectOptions {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        let rest = trimmed
            .strip_prefix("sqlite://")
            .or_else(|| trimmed.strip_prefix("sqlite:"))
            .unwrap_or(trimmed);
        let (path_part, query) = rest.split_once('?').unwrap_or((rest, ""));
        let mut opts = if path_part == ":memory:" || path_part.is_empty() {
            SqliteConnectOptions::new().in_memory(true)
        } else {
            SqliteConnectOptions::new().filename(path_part)
        };
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "mode" {
                    match v {
                        "ro" => opts = opts.read_only(true),
                        "rwc" => opts = opts.create_if_missing(true),
                        "memory" => opts = opts.in_memory(true),
                        _ => {}
                    }
                }
            }
        }
        Ok(opts)
    }
}

pub trait ConnectOptions: Sized {
    type Connection;
    fn connect(&self) -> Ready<Result<Self::Connection>>;
    fn disable_statement_logging(self) -> Self {
        self
    }
}

impl ConnectOptions for SqliteConnectOptions {
    type Connection = SqliteConnection;

    fn connect(&self) -> Ready<Result<SqliteConnection>> {
        ready(SqliteConnection::open_sync(self))
    }
}

/// Metadata passed to `after_connect` / `before_acquire` pool hooks.
#[derive(Clone, Copy, Debug, Default)]
pub struct PoolConnectionMetadata {
    pub age: Duration,
    pub idle_for: Duration,
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn poll_immediate<T>(mut fut: BoxFuture<'_, T>) -> T {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("automater-sqlite pool hook future yielded Pending"),
    }
}

pub struct SqlitePoolOptions {
    max_connections: u32,
    acquire_timeout: Duration,
    after_connect: Option<Arc<dyn Fn(&mut InnerConnection) -> crate::Result<()> + Send + Sync>>,
    before_acquire: Option<Arc<dyn Fn(&mut InnerConnection) -> crate::Result<bool> + Send + Sync>>,
}

impl Default for SqlitePoolOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl SqlitePoolOptions {
    pub fn new() -> Self {
        Self {
            max_connections: 10,
            acquire_timeout: Duration::from_secs(30),
            after_connect: None,
            before_acquire: None,
        }
    }

    pub fn max_connections(mut self, max: u32) -> Self {
        self.max_connections = max;
        self
    }

    pub fn min_connections(self, _min: u32) -> Self {
        self
    }

    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = timeout;
        self
    }

    pub fn idle_timeout(self, _timeout: impl Into<Option<Duration>>) -> Self {
        self
    }

    pub fn max_lifetime(self, _lifetime: impl Into<Option<Duration>>) -> Self {
        self
    }

    pub fn after_connect<F>(mut self, callback: F) -> Self
    where
        F: for<'c> Fn(&'c mut SqliteConnection, PoolConnectionMetadata) -> BoxFuture<'c, Result<()>>
            + Send
            + Sync
            + 'static,
    {
        self.after_connect = Some(Arc::new(move |conn: &mut InnerConnection| {
            // SAFETY: SqliteConnection is #[repr(transparent)] over InnerConnection.
            let compat = unsafe { &mut *(conn as *mut InnerConnection as *mut SqliteConnection) };
            poll_immediate(callback(compat, PoolConnectionMetadata::default())).map_err(|e| {
                CoreError::InvalidInput(e.to_string())
            })
        }));
        self
    }

    pub fn before_acquire<F>(mut self, callback: F) -> Self
    where
        F: for<'c> Fn(&'c mut SqliteConnection, PoolConnectionMetadata) -> BoxFuture<'c, Result<bool>>
            + Send
            + Sync
            + 'static,
    {
        self.before_acquire = Some(Arc::new(move |conn: &mut InnerConnection| {
            // SAFETY: SqliteConnection is #[repr(transparent)] over InnerConnection.
            let compat = unsafe { &mut *(conn as *mut InnerConnection as *mut SqliteConnection) };
            poll_immediate(callback(compat, PoolConnectionMetadata::default())).map_err(|e| {
                CoreError::InvalidInput(e.to_string())
            })
        }));
        self
    }

    pub fn connect(self, url: &str) -> Ready<Result<SqlitePool>> {
        let opts = match SqliteConnectOptions::from_str(url) {
            Ok(o) => o,
            Err(e) => return ready(Err(e)),
        };
        self.connect_with(opts)
    }

    pub fn connect_lazy(self, url: &str) -> Result<SqlitePool> {
        let opts = SqliteConnectOptions::from_str(url)?;
        Ok(self.connect_lazy_with(opts))
    }

    pub fn connect_with(self, options: SqliteConnectOptions) -> Ready<Result<SqlitePool>> {
        ready(
            InnerPool::connect_with_hooks(
                options.0,
                self.max_connections,
                self.acquire_timeout,
                self.after_connect,
                self.before_acquire,
            )
            .map(|inner| Pool {
                inner,
                _db: PhantomData,
            })
            .map_err(Error::from),
        )
    }

    pub fn connect_lazy_with(self, options: SqliteConnectOptions) -> SqlitePool {
        Pool {
            inner: InnerPool::connect_lazy_with_hooks(
                options.0,
                self.max_connections,
                self.acquire_timeout,
                self.after_connect,
                self.before_acquire,
            ),
            _db: PhantomData,
        }
    }
}

/// Connection pool matching `sqlx::Pool<sqlx::Sqlite>`.
pub struct Pool<DB = Sqlite> {
    inner: InnerPool,
    _db: PhantomData<DB>,
}

impl<DB> Clone for Pool<DB> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            _db: PhantomData,
        }
    }
}

impl<DB> fmt::Debug for Pool<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.inner, f)
    }
}

impl Pool<Sqlite> {
    pub fn connect(url: &str) -> Ready<Result<Self>> {
        SqlitePoolOptions::new().connect(url)
    }

    pub fn connect_with(options: SqliteConnectOptions) -> Ready<Result<Self>> {
        SqlitePoolOptions::new().connect_with(options)
    }

    pub fn acquire(&self) -> Ready<Result<PoolConnection<Sqlite>>> {
        ready(
            self.inner
                .acquire()
                .map(|inner| PoolConnection {
                    inner,
                    _db: PhantomData,
                })
                .map_err(Error::from),
        )
    }

    pub fn try_acquire(&self) -> Option<PoolConnection<Sqlite>> {
        self.inner.try_acquire().map(|inner| PoolConnection {
            inner,
            _db: PhantomData,
        })
    }

    pub fn begin(&self) -> Ready<Result<Transaction<'static, Sqlite>>> {
        self.begin_with("BEGIN")
    }

    pub fn begin_with(
        &self,
        statement: impl Into<Cow<'static, str>>,
    ) -> Ready<Result<Transaction<'static, Sqlite>>> {
        let sql = statement.into();
        ready(match self.inner.acquire() {
            Ok(conn) => {
                if let Err(err) = conn.execute_batch(&sql) {
                    return ready(Err(Error::from(err)));
                }
                Ok(Transaction {
                    conn: TxConn::Pooled(PoolConnection {
                        inner: conn,
                        _db: PhantomData,
                    }),
                    savepoint: None,
                    finished: false,
                    _db: PhantomData,
                })
            }
            Err(err) => Err(Error::from(err)),
        })
    }

    pub fn close(&self) -> Ready<()> {
        self.inner.close();
        ready(())
    }

    pub fn close_and_drain(&self, timeout: Duration) -> Result<()> {
        self.inner.close_and_drain(timeout).map_err(Error::from)
    }

    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    pub fn connect_options(&self) -> SqliteConnectOptions {
        SqliteConnectOptions(self.inner.connect_options().clone())
    }

    /// Checkpoint the WAL on a pooled connection.
    ///
    /// [`CheckpointMode::Truncate`] runs with a zero-wait `sqlite3_busy_timeout(0)`
    /// guard so a held reader snapshot returns `busy: true` immediately instead of
    /// pinning the checkpoint lock for the pool's busy timeout.
    pub fn wal_checkpoint(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        let conn = self.inner.acquire().map_err(Error::from)?;
        conn.wal_checkpoint(mode).map_err(Error::from)
    }

    /// Checkpoint the WAL while preserving the pooled connection's configured `busy_timeout`.
    pub fn wal_checkpoint_blocking(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        let conn = self.inner.acquire().map_err(Error::from)?;
        conn.wal_checkpoint_blocking(mode).map_err(Error::from)
    }
}

// ---------------------------------------------------------------------------
// Connection, PoolConnection, LockedSqliteHandle, Transaction
// ---------------------------------------------------------------------------

/// Direct SQLite connection matching `sqlx::SqliteConnection`.
#[repr(transparent)]
pub struct SqliteConnection(pub(crate) InnerConnection);

impl SqliteConnection {
    pub(crate) fn open_sync(options: &SqliteConnectOptions) -> Result<Self> {
        InnerConnection::open_with(&options.0)
            .map(Self)
            .map_err(Error::from)
    }

    pub fn connect(url: &str) -> Ready<Result<Self>> {
        match SqliteConnectOptions::from_str(url) {
            Ok(opts) => Self::connect_with(&opts),
            Err(err) => ready(Err(err)),
        }
    }

    pub fn connect_with(options: &SqliteConnectOptions) -> Ready<Result<Self>> {
        ready(Self::open_sync(options))
    }

    pub fn lock_handle(&mut self) -> Ready<Result<LockedSqliteHandle<'_>>> {
        ready(Ok(LockedSqliteHandle { conn: &mut self.0 }))
    }

    pub fn is_in_transaction(&self) -> bool {
        self.0.is_in_transaction()
    }

    pub fn begin_with(
        &mut self,
        statement: impl Into<Cow<'static, str>>,
    ) -> Ready<Result<Transaction<'_, Sqlite>>> {
        ready(begin_on_conn_with(self, &statement.into()))
    }

    pub fn wal_checkpoint(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        self.0.wal_checkpoint(mode).map_err(Error::from)
    }

    pub fn wal_checkpoint_blocking(&self, mode: CheckpointMode) -> Result<WalCheckpointResult> {
        self.0.wal_checkpoint_blocking(mode).map_err(Error::from)
    }

    /// Cap write-lock waits on this connection to `budget` until the returned
    /// [`SqliteWriteWaitGuard`] drops. Derefs mutably to [`SqliteConnection`] so
    /// queries (`&mut *guard`) execute cleanly without `&self`/`&mut self` borrow
    /// conflicts (`E0502`).
    pub fn bound_write_waits(&mut self, budget: Duration) -> SqliteWriteWaitGuard<'_> {
        let token = self.0.push_write_wait_token(budget);
        SqliteWriteWaitGuard { conn: self, token }
    }

    /// Execute `f` with a write-wait budget installed on this connection.
    pub fn with_write_wait_budget<T>(
        &mut self,
        budget: Duration,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let mut guard = self.bound_write_waits(budget);
        f(&mut guard)
    }
}

/// RAII guard returned by [`SqliteConnection::bound_write_waits`] that derefs
/// mutably to [`SqliteConnection`] and restores the connection's timeout state
/// on drop.
pub struct SqliteWriteWaitGuard<'conn> {
    conn: &'conn mut SqliteConnection,
    token: u64,
}

impl Deref for SqliteWriteWaitGuard<'_> {
    type Target = SqliteConnection;
    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl DerefMut for SqliteWriteWaitGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn
    }
}

impl Drop for SqliteWriteWaitGuard<'_> {
    fn drop(&mut self) {
        self.conn.0.pop_write_wait_token(self.token);
    }
}

pub struct LockedSqliteHandle<'a> {
    conn: &'a mut InnerConnection,
}

impl<'a> LockedSqliteHandle<'a> {
    pub fn as_raw_handle(&mut self) -> NonNull<libsqlite3_sys::sqlite3> {
        self.conn.as_raw_handle()
    }

    pub fn set_progress_handler<F>(&mut self, num_ops: c_int, handler: F)
    where
        F: FnMut() -> bool + Send + 'static,
    {
        self.conn.set_progress_handler(num_ops, handler);
    }

    pub fn remove_progress_handler(&mut self) {
        self.conn.clear_progress_handler();
    }
}

pub trait Connection: Sized {
    fn close(self) -> Ready<Result<()>>;
    fn begin(&mut self) -> Ready<Result<Transaction<'_, Sqlite>>>;
    fn begin_with(
        &mut self,
        statement: impl Into<Cow<'static, str>>,
    ) -> Ready<Result<Transaction<'_, Sqlite>>>;
    fn is_in_transaction(&self) -> bool;
}

impl Connection for SqliteConnection {
    fn close(self) -> Ready<Result<()>> {
        ready(self.0.close().map_err(Error::from))
    }

    fn begin(&mut self) -> Ready<Result<Transaction<'_, Sqlite>>> {
        ready(begin_on_conn_with(self, "BEGIN"))
    }

    fn begin_with(
        &mut self,
        statement: impl Into<Cow<'static, str>>,
    ) -> Ready<Result<Transaction<'_, Sqlite>>> {
        ready(begin_on_conn_with(self, &statement.into()))
    }

    fn is_in_transaction(&self) -> bool {
        self.0.is_in_transaction()
    }
}

fn begin_on_conn_with<'c>(
    conn: &'c mut SqliteConnection,
    statement: &str,
) -> Result<Transaction<'c, Sqlite>> {
    if conn.0.is_in_transaction() {
        let sp = format!("automater_sp_{:p}", conn as *const SqliteConnection);
        conn.0
            .execute_batch(&format!("SAVEPOINT \"{sp}\";"))
            .map_err(Error::from)?;
        Ok(Transaction {
            conn: TxConn::Borrowed(conn),
            savepoint: Some(sp),
            finished: false,
            _db: PhantomData,
        })
    } else {
        conn.0.execute_batch(statement).map_err(Error::from)?;
        Ok(Transaction {
            conn: TxConn::Borrowed(conn),
            savepoint: None,
            finished: false,
            _db: PhantomData,
        })
    }
}

pub struct PoolConnection<DB = Sqlite> {
    inner: InnerPooledConnection,
    _db: PhantomData<DB>,
}

impl PoolConnection<Sqlite> {
    pub fn close(self) -> Ready<Result<()>> {
        ready(self.inner.detach().close().map_err(Error::from))
    }
}

impl Deref for PoolConnection<Sqlite> {
    type Target = SqliteConnection;
    fn deref(&self) -> &Self::Target {
        let inner: &InnerConnection = &self.inner;
        // SAFETY: SqliteConnection is #[repr(transparent)] over InnerConnection.
        unsafe { &*(inner as *const InnerConnection as *const SqliteConnection) }
    }
}

impl DerefMut for PoolConnection<Sqlite> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let inner: &mut InnerConnection = &mut self.inner;
        // SAFETY: SqliteConnection is #[repr(transparent)] over InnerConnection.
        unsafe { &mut *(inner as *mut InnerConnection as *mut SqliteConnection) }
    }
}

enum TxConn<'c> {
    Pooled(PoolConnection<Sqlite>),
    Borrowed(&'c mut SqliteConnection),
}

impl<'c> TxConn<'c> {
    fn as_conn(&self) -> &SqliteConnection {
        match self {
            TxConn::Pooled(pc) => pc,
            TxConn::Borrowed(c) => c,
        }
    }

    fn as_conn_mut(&mut self) -> &mut SqliteConnection {
        match self {
            TxConn::Pooled(pc) => pc,
            TxConn::Borrowed(c) => c,
        }
    }
}

pub struct Transaction<'c, DB = Sqlite> {
    conn: TxConn<'c>,
    savepoint: Option<String>,
    finished: bool,
    _db: PhantomData<DB>,
}

impl<'c> Transaction<'c, Sqlite> {
    pub fn commit(mut self) -> Ready<Result<()>> {
        self.finished = true;
        let res = match &self.savepoint {
            Some(sp) => self
                .conn
                .as_conn()
                .0
                .execute_batch(&format!("RELEASE SAVEPOINT \"{sp}\";")),
            None => self.conn.as_conn().0.execute_batch("COMMIT;"),
        };
        ready(res.map_err(Error::from))
    }

    pub fn rollback(mut self) -> Ready<Result<()>> {
        self.finished = true;
        let res = match &self.savepoint {
            Some(sp) => self.conn.as_conn().0.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT \"{sp}\"; RELEASE SAVEPOINT \"{sp}\";"
            )),
            None => self.conn.as_conn().0.execute_batch("ROLLBACK;"),
        };
        ready(res.map_err(Error::from))
    }

    pub fn begin(&mut self) -> Ready<Result<Transaction<'_, Sqlite>>> {
        ready(begin_on_conn_with(self.conn.as_conn_mut(), "BEGIN"))
    }

    pub fn as_mut(&mut self) -> &mut SqliteConnection {
        self.conn.as_conn_mut()
    }
}

impl<'c> AsMut<SqliteConnection> for Transaction<'c, Sqlite> {
    fn as_mut(&mut self) -> &mut SqliteConnection {
        self.conn.as_conn_mut()
    }
}

impl<'c> Deref for Transaction<'c, Sqlite> {
    type Target = SqliteConnection;
    fn deref(&self) -> &Self::Target {
        self.conn.as_conn()
    }
}

impl<'c> DerefMut for Transaction<'c, Sqlite> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_conn_mut()
    }
}

impl<DB> Drop for Transaction<'_, DB> {
    fn drop(&mut self) {
        if !self.finished {
            match &self.savepoint {
                Some(sp) => {
                    let _ = self.conn.as_conn().0.execute_batch(&format!(
                        "ROLLBACK TO SAVEPOINT \"{sp}\"; RELEASE SAVEPOINT \"{sp}\";"
                    ));
                }
                None => {
                    let _ = self.conn.as_conn().0.execute_batch("ROLLBACK;");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Executor & QueryResult
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SqliteQueryResult(ExecuteResult);

impl SqliteQueryResult {
    pub fn rows_affected(&self) -> u64 {
        self.0.rows_affected
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.0.last_insert_rowid
    }
}

pub trait Executor<'c>: Sized {
    type Database;
    fn exec_sql(self, sql: &str, args: &[OwnedValue]) -> Result<SqliteQueryResult>;
    fn fetch_rows_sql(self, sql: &str, args: &[OwnedValue]) -> Result<Vec<SqliteRow>>;
    fn fetch_stream_sql(self, sql: &str, args: &[OwnedValue]) -> RowStream<'c>;
    fn exec_batch_sql(self, sql: &str) -> Result<SqliteQueryResult>;
}

impl<'c> Executor<'c> for &'c Pool<Sqlite> {
    type Database = Sqlite;
    fn exec_sql(self, sql: &str, args: &[OwnedValue]) -> Result<SqliteQueryResult> {
        let conn = self.inner.acquire().map_err(Error::from)?;
        conn.execute_owned(sql, args)
            .map(SqliteQueryResult)
            .map_err(Error::from)
    }

    fn fetch_rows_sql(self, sql: &str, args: &[OwnedValue]) -> Result<Vec<SqliteRow>> {
        let conn = self.inner.acquire().map_err(Error::from)?;
        conn.query_rows_owned(sql, args)
            .map(|rows| rows.into_iter().map(SqliteRow).collect())
            .map_err(Error::from)
    }

    fn fetch_stream_sql(self, sql: &str, args: &[OwnedValue]) -> RowStream<'c> {
        RowStream {
            state: RowStreamState::PendingPool {
                pool: self.inner.clone(),
                sql: sql.to_string(),
                args: args.to_vec(),
                acquire: None,
            },
        }
    }

    fn exec_batch_sql(self, sql: &str) -> Result<SqliteQueryResult> {
        let conn = self.inner.acquire().map_err(Error::from)?;
        conn.execute_detailed(sql, &[])
            .map(SqliteQueryResult)
            .map_err(Error::from)
    }
}

impl<'c> Executor<'c> for &'c mut SqliteConnection {
    type Database = Sqlite;
    fn exec_sql(self, sql: &str, args: &[OwnedValue]) -> Result<SqliteQueryResult> {
        self.0
            .execute_owned(sql, args)
            .map(SqliteQueryResult)
            .map_err(Error::from)
    }

    fn fetch_rows_sql(self, sql: &str, args: &[OwnedValue]) -> Result<Vec<SqliteRow>> {
        self.0
            .query_rows_owned(sql, args)
            .map(|rows| rows.into_iter().map(SqliteRow).collect())
            .map_err(Error::from)
    }

    fn fetch_stream_sql(self, sql: &str, args: &[OwnedValue]) -> RowStream<'c> {
        match self.0.prepare_raw_owned(sql, args) {
            Ok(stmt) => RowStream {
                state: RowStreamState::Active(ActiveCursor {
                    stmt,
                    _conn: StreamConn::Borrowed(&mut self.0),
                }),
            },
            Err(err) => RowStream {
                state: RowStreamState::Error(Some(Error::from(err))),
            },
        }
    }

    fn exec_batch_sql(self, sql: &str) -> Result<SqliteQueryResult> {
        self.0
            .execute_detailed(sql, &[])
            .map(SqliteQueryResult)
            .map_err(Error::from)
    }
}

impl<'c> Executor<'c> for &'c mut PoolConnection<Sqlite> {
    type Database = Sqlite;
    fn exec_sql(self, sql: &str, args: &[OwnedValue]) -> Result<SqliteQueryResult> {
        let conn: &mut SqliteConnection = self;
        conn.exec_sql(sql, args)
    }

    fn fetch_rows_sql(self, sql: &str, args: &[OwnedValue]) -> Result<Vec<SqliteRow>> {
        let conn: &mut SqliteConnection = self;
        conn.fetch_rows_sql(sql, args)
    }

    fn fetch_stream_sql(self, sql: &str, args: &[OwnedValue]) -> RowStream<'c> {
        let conn: &mut SqliteConnection = self;
        conn.fetch_stream_sql(sql, args)
    }

    fn exec_batch_sql(self, sql: &str) -> Result<SqliteQueryResult> {
        let conn: &mut SqliteConnection = self;
        conn.exec_batch_sql(sql)
    }
}

impl<'c, 't> Executor<'c> for &'c mut Transaction<'t, Sqlite> {
    type Database = Sqlite;
    fn exec_sql(self, sql: &str, args: &[OwnedValue]) -> Result<SqliteQueryResult> {
        let conn: &mut SqliteConnection = self;
        conn.exec_sql(sql, args)
    }

    fn fetch_rows_sql(self, sql: &str, args: &[OwnedValue]) -> Result<Vec<SqliteRow>> {
        let conn: &mut SqliteConnection = self;
        conn.fetch_rows_sql(sql, args)
    }

    fn fetch_stream_sql(self, sql: &str, args: &[OwnedValue]) -> RowStream<'c> {
        let conn: &mut SqliteConnection = self;
        conn.fetch_stream_sql(sql, args)
    }

    fn exec_batch_sql(self, sql: &str) -> Result<SqliteQueryResult> {
        let conn: &mut SqliteConnection = self;
        conn.exec_batch_sql(sql)
    }
}

// ---------------------------------------------------------------------------
// Queries: query, query_with, query_scalar, query_as, raw_sql, QueryBuilder
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct SqliteArguments {
    pub(crate) values: Vec<OwnedValue>,
}

pub trait Execute<'q> {
    fn sql(&self) -> &'q str;
    fn take_arguments(
        &mut self,
    ) -> std::result::Result<Option<SqliteArguments>, Box<dyn std::error::Error + Send + Sync>>;
}

pub struct Query<'q> {
    sql: &'q str,
    args: Option<SqliteArguments>,
}

#[allow(dead_code)]
enum StreamConn<'e> {
    Borrowed(&'e mut InnerConnection),
}

struct ActiveCursor<'e> {
    // Field drop order matters: `stmt` MUST be dropped (calling `sqlite3_finalize`)
    // BEFORE `_conn` releases the mutable borrow.
    stmt: RawStatement,
    _conn: StreamConn<'e>,
}

struct ActivePoolStream {
    rx: Option<mpsc::Receiver<Result<Option<CoreRow>>>>,
    waker: Arc<Mutex<Option<Waker>>>,
    cancelled: Arc<AtomicBool>,
    interrupt: Arc<Mutex<Option<InterruptHandle>>>,
}

impl Drop for ActivePoolStream {
    fn drop(&mut self) {
        self.cancelled.store(true, AtomicOrdering::Release);
        // Drop the receiver first so a worker blocked on `tx.send(...)` unblocks immediately.
        drop(self.rx.take());
        // Interrupt any in-flight `sqlite3_step` / lock wait without blocking the async
        // executor thread on `JoinHandle::join()`. The worker finalizes the statement and
        // returns the connection to the pool asynchronously.
        let guard = self.interrupt.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(handle) = guard.as_ref() {
            handle.interrupt();
        }
    }
}

enum RowStreamState<'e> {
    PendingPool {
        pool: InnerPool,
        sql: String,
        args: Vec<OwnedValue>,
        acquire: Option<PoolAcquire>,
    },
    ActivePool(ActivePoolStream),
    Active(ActiveCursor<'e>),
    Error(Option<Error>),
    Done,
}

/// Incremental `sqlite3_step` row stream returned by [`Query::fetch`].
///
/// For pooled queries, connection acquisition is deferred lazily until the first
/// [`RowStream::poll_next`] call and stepping runs on a dedicated worker thread so
/// async executor threads are never blocked. Statements are finalized and connections
/// released immediately on exhaustion or early drop.
pub struct RowStream<'e> {
    state: RowStreamState<'e>,
}

fn spawn_pool_stream_worker(
    conn: InnerPooledConnection,
    sql: String,
    args: Vec<OwnedValue>,
) -> ActivePoolStream {
    let (tx, rx) = mpsc::sync_channel::<Result<Option<CoreRow>>>(16);
    let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    let interrupt: Arc<Mutex<Option<InterruptHandle>>> =
        Arc::new(Mutex::new(Some(conn.interrupt_handle())));

    let worker_waker = Arc::clone(&waker);
    let worker_cancelled = Arc::clone(&cancelled);
    let worker_interrupt = Arc::clone(&interrupt);
    let wake_consumer = move || {
        let w = worker_waker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(w) = w {
            w.wake();
        }
    };

    std::thread::spawn(move || {
        let stmt_res = conn.prepare_raw_owned(&sql, &args);
        match stmt_res {
            Err(err) => {
                let _ = tx.send(Err(Error::from(err)));
                wake_consumer();
            }
            Ok(mut stmt) => {
                while !worker_cancelled.load(AtomicOrdering::Acquire) {
                    match stmt.next_row_on(&conn) {
                        Ok(Some(row)) => {
                            if tx.send(Ok(Some(row))).is_err() {
                                break;
                            }
                            wake_consumer();
                        }
                        Ok(None) => {
                            let _ = tx.send(Ok(None));
                            wake_consumer();
                            break;
                        }
                        Err(err) => {
                            let _ = tx.send(Err(Error::from(err)));
                            wake_consumer();
                            break;
                        }
                    }
                }
                // Finalize statement BEFORE returning `conn` to the pool.
                drop(stmt);
            }
        }
        // Detach the interrupt handle BEFORE returning `conn` to the pool so a racing
        // `ActivePoolStream::drop` cannot interrupt a subsequent checkout of `conn`.
        {
            let mut guard = worker_interrupt.lock().unwrap_or_else(|p| p.into_inner());
            *guard = None;
        }
        drop(conn);
    });

    ActivePoolStream {
        rx: Some(rx),
        waker,
        cancelled,
        interrupt,
    }
}

impl<'e> RowStream<'e> {
    pub fn as_mut(&mut self) -> &mut Self {
        self
    }

    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<SqliteRow>>> {
        loop {
            match &mut self.state {
                RowStreamState::PendingPool {
                    pool,
                    acquire,
                    ..
                } => {
                    let acq = acquire.get_or_insert_with(|| {
                        let dl = Instant::now() + pool.acquire_timeout();
                        pool.acquire_async(dl)
                    });
                    match acq.poll(cx) {
                        Poll::Pending => return Poll::Pending,
                        Poll::Ready(Err(err)) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(Some(Err(Error::from(err))));
                        }
                        Poll::Ready(Ok(conn)) => {
                            let prev = std::mem::replace(&mut self.state, RowStreamState::Done);
                            if let RowStreamState::PendingPool { sql, args, .. } = prev {
                                let active = spawn_pool_stream_worker(conn, sql, args);
                                self.state = RowStreamState::ActivePool(active);
                                continue;
                            }
                            return Poll::Ready(None);
                        }
                    }
                }
                RowStreamState::ActivePool(active) => {
                    let Some(rx) = active.rx.as_ref() else {
                        self.state = RowStreamState::Done;
                        return Poll::Ready(None);
                    };
                    match rx.try_recv() {
                        Ok(Ok(Some(row))) => return Poll::Ready(Some(Ok(SqliteRow(row)))),
                        Ok(Ok(None)) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(None);
                        }
                        Ok(Err(err)) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(Some(Err(err)));
                        }
                        Err(TryRecvError::Disconnected) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(None);
                        }
                        Err(TryRecvError::Empty) => {
                            {
                                let mut slot = active
                                    .waker
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                *slot = Some(cx.waker().clone());
                            }
                            // Re-check once after registering the waker to prevent missed wakeups.
                            match rx.try_recv() {
                                Ok(Ok(Some(row))) => return Poll::Ready(Some(Ok(SqliteRow(row)))),
                                Ok(Ok(None)) => {
                                    self.state = RowStreamState::Done;
                                    return Poll::Ready(None);
                                }
                                Ok(Err(err)) => {
                                    self.state = RowStreamState::Done;
                                    return Poll::Ready(Some(Err(err)));
                                }
                                Err(TryRecvError::Disconnected) => {
                                    self.state = RowStreamState::Done;
                                    return Poll::Ready(None);
                                }
                                Err(TryRecvError::Empty) => return Poll::Pending,
                            }
                        }
                    }
                }
                RowStreamState::Active(cursor) => {
                    let StreamConn::Borrowed(conn) = &cursor._conn;
                    match cursor.stmt.next_row_on(conn) {
                        Ok(Some(row)) => return Poll::Ready(Some(Ok(SqliteRow(row)))),
                        Ok(None) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(None);
                        }
                        Err(err) => {
                            self.state = RowStreamState::Done;
                            return Poll::Ready(Some(Err(Error::from(err))));
                        }
                    }
                }
                RowStreamState::Error(err) => {
                    let e = err.take();
                    self.state = RowStreamState::Done;
                    return Poll::Ready(e.map(Err));
                }
                RowStreamState::Done => return Poll::Ready(None),
            }
        }
    }
}

impl<'q> Query<'q> {
    pub fn bind<T: ToSql>(mut self, value: T) -> Self {
        self.args
            .get_or_insert_with(SqliteArguments::default)
            .values
            .push(value.to_sql().to_owned_value());
        self
    }

    pub fn fetch<'e, E: Executor<'e>>(self, executor: E) -> RowStream<'e> {
        let args = self.args.as_ref().map(|a| a.values.as_slice()).unwrap_or(&[]);
        executor.fetch_stream_sql(self.sql, args)
    }

    pub fn execute<'e, E: Executor<'e>>(self, executor: E) -> Ready<Result<SqliteQueryResult>> {
        let args = self.args.as_ref().map(|a| a.values.as_slice()).unwrap_or(&[]);
        ready(executor.exec_sql(self.sql, args))
    }

    pub fn fetch_all<'e, E: Executor<'e>>(self, executor: E) -> Ready<Result<Vec<SqliteRow>>> {
        let args = self.args.as_ref().map(|a| a.values.as_slice()).unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.sql, args))
    }

    pub fn fetch_optional<'e, E: Executor<'e>>(
        self,
        executor: E,
    ) -> Ready<Result<Option<SqliteRow>>> {
        let args = self.args.as_ref().map(|a| a.values.as_slice()).unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.sql, args).map(|mut rows| {
            if rows.is_empty() {
                None
            } else {
                Some(rows.swap_remove(0))
            }
        }))
    }

    pub fn fetch_one<'e, E: Executor<'e>>(self, executor: E) -> Ready<Result<SqliteRow>> {
        let args = self.args.as_ref().map(|a| a.values.as_slice()).unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.sql, args).and_then(|mut rows| {
            if rows.is_empty() {
                Err(Error::RowNotFound)
            } else {
                Ok(rows.swap_remove(0))
            }
        }))
    }
}

impl<'q> Execute<'q> for Query<'q> {
    fn sql(&self) -> &'q str {
        self.sql
    }

    fn take_arguments(
        &mut self,
    ) -> std::result::Result<Option<SqliteArguments>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.args.take())
    }
}

pub fn query<'q>(sql: &'q str) -> Query<'q> {
    Query {
        sql,
        args: Some(SqliteArguments::default()),
    }
}

pub fn query_with<'q>(sql: &'q str, arguments: SqliteArguments) -> Query<'q> {
    Query {
        sql,
        args: Some(arguments),
    }
}

pub struct QueryScalar<'q, DB, O> {
    inner: Query<'q>,
    _marker: PhantomData<(DB, O)>,
}

impl<'q, DB, O> QueryScalar<'q, DB, O> {
    pub fn bind<T: ToSql>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub fn fetch_all<'e, E: Executor<'e, Database = DB>>(self, executor: E) -> Ready<Result<Vec<O>>>
    where
        for<'r> O: Decode<'r, Sqlite> + Type<Sqlite>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            rows.iter().map(|r| r.try_get::<O, usize>(0)).collect()
        }))
    }

    pub fn fetch_optional<'e, E: Executor<'e, Database = DB>>(
        self,
        executor: E,
    ) -> Ready<Result<Option<O>>>
    where
        for<'r> O: Decode<'r, Sqlite> + Type<Sqlite>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            match rows.first() {
                Some(r) => r.try_get::<O, usize>(0).map(Some),
                None => Ok(None),
            }
        }))
    }

    pub fn fetch_one<'e, E: Executor<'e, Database = DB>>(self, executor: E) -> Ready<Result<O>>
    where
        for<'r> O: Decode<'r, Sqlite> + Type<Sqlite>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            match rows.first() {
                Some(r) => r.try_get::<O, usize>(0),
                None => Err(Error::RowNotFound),
            }
        }))
    }
}

pub fn query_scalar<'q, DB, O>(sql: &'q str) -> QueryScalar<'q, DB, O> {
    QueryScalar {
        inner: query(sql),
        _marker: PhantomData,
    }
}

pub struct QueryAs<'q, DB, O> {
    inner: Query<'q>,
    _marker: PhantomData<(DB, O)>,
}

impl<'q, DB, O> QueryAs<'q, DB, O> {
    pub fn bind<T: ToSql>(mut self, value: T) -> Self {
        self.inner = self.inner.bind(value);
        self
    }

    pub fn fetch_all<'e, E: Executor<'e, Database = DB>>(self, executor: E) -> Ready<Result<Vec<O>>>
    where
        for<'r> O: FromRow<'r, SqliteRow>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            rows.iter().map(O::from_row).collect()
        }))
    }

    pub fn fetch_optional<'e, E: Executor<'e, Database = DB>>(
        self,
        executor: E,
    ) -> Ready<Result<Option<O>>>
    where
        for<'r> O: FromRow<'r, SqliteRow>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            match rows.first() {
                Some(r) => O::from_row(r).map(Some),
                None => Ok(None),
            }
        }))
    }

    pub fn fetch_one<'e, E: Executor<'e, Database = DB>>(self, executor: E) -> Ready<Result<O>>
    where
        for<'r> O: FromRow<'r, SqliteRow>,
    {
        let args = self
            .inner
            .args
            .as_ref()
            .map(|a| a.values.as_slice())
            .unwrap_or(&[]);
        ready(executor.fetch_rows_sql(self.inner.sql, args).and_then(|rows| {
            match rows.first() {
                Some(r) => O::from_row(r),
                None => Err(Error::RowNotFound),
            }
        }))
    }
}

pub fn query_as<'q, DB, O>(sql: &'q str) -> QueryAs<'q, DB, O> {
    QueryAs {
        inner: query(sql),
        _marker: PhantomData,
    }
}

pub struct RawSql<'q> {
    sql: &'q str,
}

impl<'q> RawSql<'q> {
    pub fn execute<'e, E: Executor<'e>>(self, executor: E) -> Ready<Result<SqliteQueryResult>> {
        ready(executor.exec_batch_sql(self.sql))
    }
}

pub fn raw_sql<'q>(sql: &'q str) -> RawSql<'q> {
    RawSql { sql }
}

// ---------------------------------------------------------------------------
// QueryBuilder
// ---------------------------------------------------------------------------

pub struct QueryBuilder<'args, DB = Sqlite> {
    sql: String,
    args: SqliteArguments,
    _marker: PhantomData<(&'args (), DB)>,
}

impl<'args, DB> QueryBuilder<'args, DB> {
    pub fn new(init: impl Into<String>) -> Self {
        Self {
            sql: init.into(),
            args: SqliteArguments::default(),
            _marker: PhantomData,
        }
    }

    pub fn push(&mut self, sql: impl fmt::Display) -> &mut Self {
        use fmt::Write;
        let _ = write!(self.sql, "{sql}");
        self
    }

    pub fn push_bind<T: ToSql>(&mut self, value: T) -> &mut Self {
        self.sql.push('?');
        self.args.values.push(value.to_sql().to_owned_value());
        self
    }

    pub fn separated<'qb>(
        &'qb mut self,
        separator: impl fmt::Display,
    ) -> Separated<'qb, 'args, DB> {
        Separated {
            builder: self,
            separator: separator.to_string(),
            first: true,
        }
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn into_sql(self) -> String {
        self.sql
    }

    pub fn reset(&mut self) -> &mut Self {
        self.sql.clear();
        self.args.values.clear();
        self
    }

    pub fn build(&mut self) -> Query<'_> {
        Query {
            sql: &self.sql,
            args: Some(self.args.clone()),
        }
    }

    pub fn build_query_scalar<O>(&mut self) -> QueryScalar<'_, DB, O> {
        QueryScalar {
            inner: self.build(),
            _marker: PhantomData,
        }
    }

    pub fn build_query_as<O>(&mut self) -> QueryAs<'_, DB, O> {
        QueryAs {
            inner: self.build(),
            _marker: PhantomData,
        }
    }
}

pub struct Separated<'qb, 'args, DB> {
    builder: &'qb mut QueryBuilder<'args, DB>,
    separator: String,
    first: bool,
}

impl<'qb, 'args, DB> Separated<'qb, 'args, DB> {
    fn maybe_sep(&mut self) {
        if self.first {
            self.first = false;
        } else {
            self.builder.sql.push_str(&self.separator);
        }
    }

    pub fn push(&mut self, sql: impl fmt::Display) -> &mut Self {
        self.maybe_sep();
        self.builder.push(sql);
        self
    }

    pub fn push_bind<T: ToSql>(&mut self, value: T) -> &mut Self {
        self.maybe_sep();
        self.builder.push_bind(value);
        self
    }

    pub fn push_unseparated(&mut self, sql: impl fmt::Display) -> &mut Self {
        self.builder.push(sql);
        self
    }
}

/// Submodule matching `sqlx::sqlite::*`.
pub mod sqlite {
    pub use super::{
        LockedSqliteHandle, SqliteArguments, SqliteConnectOptions, SqliteJournalMode,
        SqlitePoolOptions, SqliteQueryResult, SqliteRow, SqliteSynchronous, SqliteWriteWaitGuard,
    };
    pub use crate::connection::{CheckpointMode, WalCheckpointResult, WriteWaitGuard};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn poll_next_now(stream: &mut RowStream<'_>) -> Option<Result<SqliteRow>> {
        use std::task::Wake;
        struct ThreadWaker(std::thread::Thread);
        impl Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            match stream.poll_next(&mut cx) {
                Poll::Ready(item) => return item,
                Poll::Pending => std::thread::park_timeout(Duration::from_millis(50)),
            }
        }
    }

    #[test]
    fn query_fetch_streams_incrementally_and_releases_on_early_drop() {
        let mut conn = SqliteConnection::open_sync(&SqliteConnectOptions::new().in_memory(true))
            .expect("open in-memory connection");
        conn.0
            .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL);")
            .expect("create table");
        conn.0
            .transaction(|c| {
                for i in 1..=2_000i64 {
                    let label = format!("row-{i}");
                    c.execute("INSERT INTO items (id, label) VALUES (?, ?)", &[&i, &label])?;
                }
                Ok(())
            })
            .expect("insert 2000 rows");

        // Measure VM steps for taking only the first 5 rows via Query::fetch().
        let partial_ticks = Arc::new(AtomicUsize::new(0));
        let partial_ticks_cb = Arc::clone(&partial_ticks);
        conn.0.set_progress_handler(10, move || {
            partial_ticks_cb.fetch_add(1, Ordering::Relaxed);
            true
        });

        let mut taken = Vec::new();
        {
            let mut stream = query("SELECT id, label FROM items ORDER BY id").fetch(&mut conn);
            for _ in 0..5 {
                let row = poll_next_now(&mut stream)
                    .expect("expected row")
                    .expect("row ok");
                let id: i64 = row.try_get(0).expect("id");
                let label: String = row.try_get(1).expect("label");
                taken.push((id, label));
            }
            // Drop stream early without draining the remaining 1,995 rows.
        }
        let ticks_for_5 = partial_ticks.load(Ordering::Relaxed);

        assert_eq!(
            taken,
            vec![
                (1, "row-1".to_string()),
                (2, "row-2".to_string()),
                (3, "row-3".to_string()),
                (4, "row-4".to_string()),
                (5, "row-5".to_string()),
            ]
        );

        // Immediately after early drop, the connection must be completely usable
        // (no dangling statement lock preventing writes or reads).
        conn.0.clear_progress_handler();
        conn.0
            .execute(
                "INSERT INTO items (id, label) VALUES (?, ?)",
                &[&2001i64, &"after-drop"],
            )
            .expect("insert immediately after early stream drop");

        // Measure VM steps for scanning all rows and confirm taking 5 did far less work.
        let full_ticks = Arc::new(AtomicUsize::new(0));
        let full_ticks_cb = Arc::clone(&full_ticks);
        conn.0.set_progress_handler(10, move || {
            full_ticks_cb.fetch_add(1, Ordering::Relaxed);
            true
        });
        let all_rows = conn
            .0
            .query_rows("SELECT id, label FROM items ORDER BY id", &[])
            .expect("full scan");
        let ticks_for_all = full_ticks.load(Ordering::Relaxed);
        conn.0.clear_progress_handler();

        assert_eq!(all_rows.len(), 2001);
        assert!(
            ticks_for_5 * 10 < ticks_for_all,
            "expected incremental streaming for 5 rows ({ticks_for_5} ticks) to step far fewer VM ops than full 2001-row scan ({ticks_for_all} ticks)"
        );

        // Also verify early drop on a 1-connection Pool releases the pooled connection immediately.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(200))
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .into_inner()
            .expect("pool connect");
        raw_sql("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1),(2),(3),(4),(5),(6),(7),(8),(9),(10);")
            .execute(&pool)
            .into_inner()
            .expect("seed pool table");
        {
            let mut stream = query("SELECT n FROM t ORDER BY n").fetch(&pool);
            let first = poll_next_now(&mut stream)
                .expect("first row")
                .expect("row ok");
            assert_eq!(first.try_get::<i64, _>(0).unwrap(), 1);
            // Drop early while 9 rows remain unread.
        }
        // Pool has max_connections = 1; acquiring again must succeed immediately.
        let count: i64 = query_scalar("SELECT COUNT(*) FROM t")
            .fetch_one(&pool)
            .into_inner()
            .expect("pool usable immediately after early stream drop");
        assert_eq!(count, 10);
    }

    #[test]
    fn p1_13_overlapping_pooled_streams_are_lazy_and_nonblocking() {
        use std::task::Wake;

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
        }

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(250))
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .into_inner()
            .expect("pool connect");
        raw_sql(
            "CREATE TABLE nums (n INTEGER); \
             WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x < 30) \
             INSERT INTO nums SELECT x FROM cnt;",
        )
            .execute(&pool)
            .into_inner()
            .expect("seed table");

        // Constructing two streams simultaneously on a 1-connection pool MUST NOT block.
        let start = Instant::now();
        let mut s1 = query("SELECT n FROM nums ORDER BY n").fetch(&pool);
        let mut s2 = query("SELECT n FROM nums ORDER BY n DESC").fetch(&pool);
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "fetch() blocked before first poll"
        );

        // Poll s1 to acquire the sole connection and read its first row.
        let r1 = poll_next_now(&mut s1).expect("row").expect("ok");
        assert_eq!(r1.try_get::<i64, _>(0).unwrap(), 1);

        // Polling s2 while s1 holds the connection MUST return Poll::Pending immediately
        // without blocking the caller thread.
        let woke = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker2 = Waker::from(Arc::clone(&woke));
        let mut cx2 = Context::from_waker(&waker2);
        let poll_start = Instant::now();
        assert!(matches!(s2.poll_next(&mut cx2), Poll::Pending));
        assert!(
            poll_start.elapsed() < Duration::from_millis(50),
            "poll_next() blocked while pool was busy"
        );

        // Dropping s1 releases the connection asynchronously on its worker and wakes s2's waker.
        drop(s1);
        let wake_deadline = Instant::now() + Duration::from_millis(200);
        while !woke.0.load(AtomicOrdering::Acquire) && Instant::now() < wake_deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(woke.0.load(AtomicOrdering::Acquire), "s2 waker was not notified on s1 drop");

        // Now s2 acquires lazily and streams cleanly.
        let r2 = poll_next_now(&mut s2).expect("row").expect("ok");
        assert_eq!(r2.try_get::<i64, _>(0).unwrap(), 30);
    }

    #[test]
    fn p1_9_cancelled_waiter_does_not_consume_connection_wakeup() {
        use std::task::Wake;

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
        }

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .into_inner()
            .expect("pool connect");
        raw_sql("CREATE TABLE w (n INTEGER); INSERT INTO w VALUES (42);")
            .execute(&pool)
            .into_inner()
            .expect("seed");

        // A holds the sole connection.
        let conn_a = pool.acquire().into_inner().expect("acquire A");

        // Queue B and C behind A.
        let mut stream_b = query("SELECT n FROM w").fetch(&pool);
        let mut stream_c = query("SELECT n FROM w").fetch(&pool);

        let woke_b = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker_b = Waker::from(Arc::clone(&woke_b));
        let mut cx_b = Context::from_waker(&waker_b);
        assert!(matches!(stream_b.poll_next(&mut cx_b), Poll::Pending));
        // Re-polling B must deduplicate its registration rather than enqueueing twice.
        assert!(matches!(stream_b.poll_next(&mut cx_b), Poll::Pending));

        let woke_c = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker_c = Waker::from(Arc::clone(&woke_c));
        let mut cx_c = Context::from_waker(&waker_c);
        assert!(matches!(stream_c.poll_next(&mut cx_c), Poll::Pending));

        // Cancel B before releasing A.
        drop(stream_b);

        // Release A -> wakeup MUST go to C, not be consumed by cancelled B.
        drop(conn_a);
        assert!(
            woke_c.0.load(AtomicOrdering::Acquire),
            "C was not woken after B was cancelled and A released"
        );
        assert!(
            !woke_b.0.load(AtomicOrdering::Acquire),
            "cancelled waiter B should not have been woken"
        );

        let row = poll_next_now(&mut stream_c).expect("row").expect("ok");
        assert_eq!(row.try_get::<i64, _>(0).unwrap(), 42);
    }

    #[test]
    fn p1_10_pooled_fetch_offloads_hooks_and_interrupts_on_drop() {
        use std::task::Wake;

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.store(true, AtomicOrdering::Release);
            }
        }

        // Part A: slow `before_acquire` and `after_connect` must NOT block `poll_next`.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .after_connect(|_conn, _meta| {
                std::thread::sleep(Duration::from_millis(120));
                Box::pin(ready(Ok(())))
            })
            .before_acquire(|_conn, _meta| {
                std::thread::sleep(Duration::from_millis(120));
                Box::pin(ready(Ok(true)))
            })
            .connect_lazy_with(SqliteConnectOptions::new().in_memory(true));

        let mut s = query("SELECT 7").fetch(&pool);
        let woke = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&woke));
        let mut cx = Context::from_waker(&waker);

        let start = Instant::now();
        assert!(matches!(s.poll_next(&mut cx), Poll::Pending));
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "poll_next blocked on open_with/after_connect ({:?})",
            start.elapsed()
        );

        // Wait for the offloaded open + after_connect to wake us and stream the row.
        let row = poll_next_now(&mut s).expect("row").expect("ok");
        assert_eq!(row.try_get::<i64, _>(0).unwrap(), 7);
        drop(s);

        // Wait briefly for connection to return to idle, then test before_acquire offloading.
        let idle_wait = Instant::now() + Duration::from_millis(200);
        while Instant::now() < idle_wait {
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut s2 = query("SELECT 9").fetch(&pool);
        let start2 = Instant::now();
        assert!(matches!(s2.poll_next(&mut cx), Poll::Pending));
        assert!(
            start2.elapsed() < Duration::from_millis(50),
            "poll_next blocked on before_acquire ({:?})",
            start2.elapsed()
        );
        let row2 = poll_next_now(&mut s2).expect("row2").expect("ok");
        assert_eq!(row2.try_get::<i64, _>(0).unwrap(), 9);
        drop(s2);

        // Part B: dropping an ActivePoolStream running a heavy query must NOT block on join,
        // and must interrupt SQLite so the connection is quickly returned to the pool.
        let pool2 = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .into_inner()
            .expect("pool2 connect");

        // A heavy recursive CTE that computes a sum over millions of iterations.
        let mut heavy = query(
            "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x < 50000000) \
             SELECT SUM(x) FROM cnt",
        )
        .fetch(&pool2);
        assert!(matches!(heavy.poll_next(&mut cx), Poll::Pending));
        // Give the worker a moment to enter `sqlite3_step`.
        std::thread::sleep(Duration::from_millis(15));

        let drop_start = Instant::now();
        drop(heavy);
        assert!(
            drop_start.elapsed() < Duration::from_millis(50),
            "Drop for ActivePoolStream blocked on worker ({:?})",
            drop_start.elapsed()
        );

        // Connection must be interrupted and returned to the pool promptly.
        let quick: i64 = query_scalar("SELECT 123")
            .fetch_one(&pool2)
            .into_inner()
            .expect("pool2 reusable after interrupted stream drop");
        assert_eq!(quick, 123);
    }
}
