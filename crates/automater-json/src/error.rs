use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax { line: usize, column: usize },
    Eof,
    Io,
    Data,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    pub fn custom(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Data,
            message: msg.into(),
        }
    }

    pub fn syntax(line: usize, column: usize, msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Syntax { line, column },
            message: format!("{} at line {} column {}", msg.into(), line, column),
        }
    }

    pub fn eof(line: usize, column: usize) -> Self {
        Self {
            kind: ErrorKind::Eof,
            message: format!("unexpected EOF at line {line} column {column}"),
        }
    }

    pub fn io(err: io::Error) -> Self {
        Self {
            kind: ErrorKind::Io,
            message: err.to_string(),
        }
    }

    pub fn kind(&self) -> &ErrorKind {
        &self.kind
    }

    pub fn is_eof(&self) -> bool {
        matches!(self.kind, ErrorKind::Eof)
    }

    pub fn is_syntax(&self) -> bool {
        matches!(self.kind, ErrorKind::Syntax { .. })
    }

    pub fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io)
    }

    pub fn is_data(&self) -> bool {
        matches!(self.kind, ErrorKind::Data)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::io(err)
    }
}

impl From<Error> for io::Error {
    fn from(err: Error) -> Self {
        let kind = if err.is_eof() {
            io::ErrorKind::UnexpectedEof
        } else if err.is_io() {
            io::ErrorKind::Other
        } else {
            io::ErrorKind::InvalidData
        };
        io::Error::new(kind, err.to_string())
    }
}
