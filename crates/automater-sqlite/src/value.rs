use std::borrow::Cow;
use std::sync::Arc;

use crate::error::{Error, Result};

/// Owned SQLite value materialized from a result row or stored as a bound parameter.
///
/// `Text` stores raw bytes so non-UTF-8 text stored in SQLite can be detected
/// and rejected as `Error::ColumnDecode` when decoded as `String`/`&str`.
#[derive(Clone, Debug, PartialEq)]
pub enum OwnedValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl OwnedValue {
    pub fn is_null(&self) -> bool {
        matches!(self, OwnedValue::Null)
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            OwnedValue::Null => "NULL",
            OwnedValue::Integer(_) => "INTEGER",
            OwnedValue::Real(_) => "REAL",
            OwnedValue::Text(_) => "TEXT",
            OwnedValue::Blob(_) => "BLOB",
        }
    }
}

/// Borrowed SQLite parameter value for zero-copy binding.
#[derive(Clone, Copy, Debug)]
pub enum SqlValue<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Text(&'a str),
    TextBytes(&'a [u8]),
    Blob(&'a [u8]),
}

impl<'a> SqlValue<'a> {
    pub fn to_owned_value(&self) -> OwnedValue {
        match self {
            SqlValue::Null => OwnedValue::Null,
            SqlValue::Integer(n) => OwnedValue::Integer(*n),
            SqlValue::Real(v) => OwnedValue::Real(*v),
            SqlValue::Text(s) => OwnedValue::Text(s.as_bytes().to_vec()),
            SqlValue::TextBytes(b) => OwnedValue::Text(b.to_vec()),
            SqlValue::Blob(b) => OwnedValue::Blob(b.to_vec()),
        }
    }
}

/// Convert a Rust value into a SQLite parameter.
pub trait ToSql {
    fn to_sql(&self) -> SqlValue<'_>;
}

impl ToSql for OwnedValue {
    fn to_sql(&self) -> SqlValue<'_> {
        match self {
            OwnedValue::Null => SqlValue::Null,
            OwnedValue::Integer(n) => SqlValue::Integer(*n),
            OwnedValue::Real(v) => SqlValue::Real(*v),
            OwnedValue::Text(b) => SqlValue::TextBytes(b),
            OwnedValue::Blob(b) => SqlValue::Blob(b),
        }
    }
}

impl ToSql for SqlValue<'_> {
    fn to_sql(&self) -> SqlValue<'_> {
        *self
    }
}

impl<T: ToSql + ?Sized> ToSql for &T {
    fn to_sql(&self) -> SqlValue<'_> {
        (**self).to_sql()
    }
}

impl<T: ToSql> ToSql for Option<T> {
    fn to_sql(&self) -> SqlValue<'_> {
        match self {
            Some(v) => v.to_sql(),
            None => SqlValue::Null,
        }
    }
}

impl ToSql for str {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Text(self)
    }
}

impl ToSql for String {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Text(self.as_str())
    }
}

impl ToSql for Cow<'_, str> {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Text(self.as_ref())
    }
}

impl ToSql for [u8] {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Blob(self)
    }
}

impl ToSql for Vec<u8> {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Blob(self.as_slice())
    }
}

impl ToSql for bool {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(if *self { 1 } else { 0 })
    }
}

impl ToSql for i8 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for i16 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for i32 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for i64 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(*self)
    }
}

impl ToSql for isize {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(*self as i64)
    }
}

impl ToSql for u8 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for u16 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for u32 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(i64::from(*self))
    }
}

impl ToSql for u64 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(*self as i64)
    }
}

impl ToSql for usize {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Integer(*self as i64)
    }
}

impl ToSql for f32 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Real(f64::from(*self))
    }
}

impl ToSql for f64 {
    fn to_sql(&self) -> SqlValue<'_> {
        SqlValue::Real(*self)
    }
}

/// Decode a Rust value from a materialized SQLite column value.
pub trait FromSql<'r>: Sized {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String>;
}

impl<'r> FromSql<'r> for OwnedValue {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        Ok(value.clone())
    }
}

impl<'r, T: FromSql<'r>> FromSql<'r> for Option<T> {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Null => Ok(None),
            other => T::from_sql(other).map(Some),
        }
    }
}

impl<'r> FromSql<'r> for &'r str {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Text(bytes) => {
                std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 in TEXT column: {e}"))
            }
            other => Err(format!("expected TEXT, got {}", other.type_name())),
        }
    }
}

impl<'r> FromSql<'r> for String {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        <&str>::from_sql(value).map(str::to_owned)
    }
}

impl<'r> FromSql<'r> for &'r [u8] {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Blob(bytes) | OwnedValue::Text(bytes) => Ok(bytes.as_slice()),
            other => Err(format!("expected BLOB or TEXT, got {}", other.type_name())),
        }
    }
}

impl<'r> FromSql<'r> for Vec<u8> {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        <&[u8]>::from_sql(value).map(|b| b.to_vec())
    }
}

impl<'r> FromSql<'r> for bool {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Integer(n) => Ok(*n != 0),
            other => Err(format!("expected INTEGER for bool, got {}", other.type_name())),
        }
    }
}

impl<'r> FromSql<'r> for i64 {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Integer(n) => Ok(*n),
            other => Err(format!("expected INTEGER, got {}", other.type_name())),
        }
    }
}

macro_rules! impl_from_sql_int {
    ($($ty:ty),*) => {
        $(
            impl<'r> FromSql<'r> for $ty {
                fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
                    let n = i64::from_sql(value)?;
                    <$ty>::try_from(n).map_err(|_| {
                        format!("integer {n} out of range for {}", stringify!($ty))
                    })
                }
            }
        )*
    };
}

impl_from_sql_int!(i8, i16, i32, isize, u8, u16, u32, u64, usize);

impl<'r> FromSql<'r> for f64 {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        match value {
            OwnedValue::Real(v) => Ok(*v),
            OwnedValue::Integer(n) => Ok(*n as f64),
            other => Err(format!("expected REAL or INTEGER, got {}", other.type_name())),
        }
    }
}

impl<'r> FromSql<'r> for f32 {
    fn from_sql(value: &'r OwnedValue) -> std::result::Result<Self, String> {
        f64::from_sql(value).map(|v| v as f32)
    }
}

/// Column index for [`Row`] (either 0-based `usize` or column `&str` name).
pub trait RowIndex: Copy {
    fn resolve_index(self, columns: &[String]) -> Result<usize>;
    fn display_label(self) -> String;
}

impl RowIndex for usize {
    fn resolve_index(self, columns: &[String]) -> Result<usize> {
        if self < columns.len() {
            Ok(self)
        } else {
            Err(Error::ColumnIndexOutOfBounds {
                index: self,
                len: columns.len(),
            })
        }
    }

    fn display_label(self) -> String {
        self.to_string()
    }
}

impl RowIndex for &str {
    fn resolve_index(self, columns: &[String]) -> Result<usize> {
        columns
            .iter()
            .position(|name| name == self)
            .ok_or_else(|| Error::ColumnNotFound(self.to_string()))
    }

    fn display_label(self) -> String {
        format!("\"{self}\"")
    }
}

/// A materialized row returned from a SQLite query.
#[derive(Clone, Debug)]
pub struct Row {
    columns: Arc<Vec<String>>,
    values: Vec<OwnedValue>,
}

impl Row {
    pub(crate) fn new(columns: Arc<Vec<String>>, values: Vec<OwnedValue>) -> Self {
        Self { columns, values }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn column_names(&self) -> &[String] {
        &self.columns
    }

    pub fn try_get_raw<I: RowIndex>(&self, index: I) -> Result<&OwnedValue> {
        let idx = index.resolve_index(&self.columns)?;
        Ok(&self.values[idx])
    }

    pub fn try_get<'r, T: FromSql<'r>, I: RowIndex>(&'r self, index: I) -> Result<T> {
        let idx = index.resolve_index(&self.columns)?;
        T::from_sql(&self.values[idx]).map_err(|message| Error::ColumnDecode {
            index: index.display_label(),
            message,
        })
    }

    pub fn get<'r, T: FromSql<'r>, I: RowIndex>(&'r self, index: I) -> T {
        self.try_get(index).expect("Row::get failed")
    }
}
