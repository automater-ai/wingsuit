use std::fmt;

/// Error returned by `automater-sqlite` operations.
#[derive(Debug)]
pub enum Error {
    /// SQLite C-API error with primary and extended result codes.
    Sqlite {
        code: i32,
        extended_code: i32,
        message: String,
    },
    /// Query expected at least one row, but returned none.
    RowNotFound,
    /// Named column was not present in the result row.
    ColumnNotFound(String),
    /// Positional column index was out of bounds.
    ColumnIndexOutOfBounds { index: usize, len: usize },
    /// Column value could not be decoded into the requested Rust type.
    ColumnDecode { index: String, message: String },
    /// Connection pool timed out waiting for an available connection.
    PoolTimedOut,
    /// Connection pool has been closed.
    PoolClosed,
    /// Filesystem I/O error (e.g., creating parent directory).
    Io(std::io::Error),
    /// Invalid caller input (e.g., interior NUL byte in SQL or path).
    InvalidInput(String),
}

impl Error {
    /// Primary SQLite result code (`code & 0xff`), if this is a SQLite error.
    pub fn primary_code(&self) -> Option<i32> {
        match self {
            Error::Sqlite { code, .. } => Some(code & 0xff),
            _ => None,
        }
    }

    /// Extended SQLite result code, if this is a SQLite error.
    pub fn extended_code(&self) -> Option<i32> {
        match self {
            Error::Sqlite { extended_code, .. } => Some(*extended_code),
            _ => None,
        }
    }

    /// True if this error is `SQLITE_BUSY` (5) or `SQLITE_LOCKED` (6).
    pub fn is_busy(&self) -> bool {
        matches!(
            self.primary_code(),
            Some(libsqlite3_sys::SQLITE_BUSY | libsqlite3_sys::SQLITE_LOCKED)
        )
    }

    /// True if this error is `SQLITE_CORRUPT` (11) or `SQLITE_NOTADB` (26).
    pub fn is_corrupt(&self) -> bool {
        matches!(
            self.primary_code(),
            Some(libsqlite3_sys::SQLITE_CORRUPT | libsqlite3_sys::SQLITE_NOTADB)
        )
    }

    /// True if this error is a UNIQUE or PRIMARY KEY constraint violation.
    pub fn is_unique_violation(&self) -> bool {
        matches!(
            self.extended_code(),
            Some(
                libsqlite3_sys::SQLITE_CONSTRAINT_UNIQUE
                    | libsqlite3_sys::SQLITE_CONSTRAINT_PRIMARYKEY
            )
        )
    }

    /// True if this error is a FOREIGN KEY constraint violation.
    pub fn is_foreign_key_violation(&self) -> bool {
        matches!(
            self.extended_code(),
            Some(libsqlite3_sys::SQLITE_CONSTRAINT_FOREIGNKEY)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite {
                extended_code,
                message,
                ..
            } => write!(f, "sqlite error ({extended_code}): {message}"),
            Error::RowNotFound => write!(f, "no rows returned by query"),
            Error::ColumnNotFound(name) => write!(f, "no column found for name: {name}"),
            Error::ColumnIndexOutOfBounds { index, len } => {
                write!(f, "column index {index} out of bounds (len {len})")
            }
            Error::ColumnDecode { index, message } => {
                write!(f, "error decoding column {index}: {message}")
            }
            Error::PoolTimedOut => write!(f, "pool timed out while waiting for a connection"),
            Error::PoolClosed => write!(f, "attempted to acquire a connection on a closed pool"),
            Error::Io(err) => write!(f, "io error: {err}"),
            Error::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn is_busy_code(code: i32) -> bool {
    matches!(
        code & 0xff,
        libsqlite3_sys::SQLITE_BUSY | libsqlite3_sys::SQLITE_LOCKED
    )
}

pub(crate) fn busy_budget_exceeded() -> Error {
    Error::Sqlite {
        code: libsqlite3_sys::SQLITE_BUSY,
        extended_code: libsqlite3_sys::SQLITE_BUSY,
        message: "sqlite write wait exceeded the refresh budget".to_string(),
    }
}
