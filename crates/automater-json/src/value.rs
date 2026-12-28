use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Index, IndexMut};

use crate::error::{Error, Result};

pub type Map<K, V> = BTreeMap<K, V>;

#[derive(Clone, Copy, Debug)]
pub enum NumberRepr {
    PosInt(u128),
    NegInt(i128),
    Float(f64),
}

#[derive(Clone, Copy, Debug)]
pub struct Number {
    pub(crate) repr: NumberRepr,
}

impl Number {
    pub fn from_f64(f: f64) -> Option<Self> {
        if f.is_finite() {
            Some(Self {
                repr: NumberRepr::Float(f),
            })
        } else {
            None
        }
    }

    pub fn is_i64(&self) -> bool {
        match self.repr {
            NumberRepr::PosInt(v) => v <= i64::MAX as u128,
            NumberRepr::NegInt(v) => v >= i64::MIN as i128 && v <= i64::MAX as i128,
            NumberRepr::Float(_) => false,
        }
    }

    pub fn is_u64(&self) -> bool {
        match self.repr {
            NumberRepr::PosInt(v) => v <= u64::MAX as u128,
            NumberRepr::NegInt(v) => v >= 0 && v <= u64::MAX as i128,
            NumberRepr::Float(_) => false,
        }
    }

    pub fn is_i128(&self) -> bool {
        match self.repr {
            NumberRepr::PosInt(v) => v <= i128::MAX as u128,
            NumberRepr::NegInt(_) => true,
            NumberRepr::Float(_) => false,
        }
    }

    pub fn is_u128(&self) -> bool {
        match self.repr {
            NumberRepr::PosInt(_) => true,
            NumberRepr::NegInt(v) => v >= 0,
            NumberRepr::Float(_) => false,
        }
    }

    pub fn is_f64(&self) -> bool {
        matches!(self.repr, NumberRepr::Float(_))
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.repr {
            NumberRepr::PosInt(v) => i64::try_from(v).ok(),
            NumberRepr::NegInt(v) => i64::try_from(v).ok(),
            NumberRepr::Float(_) => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.repr {
            NumberRepr::PosInt(v) => u64::try_from(v).ok(),
            NumberRepr::NegInt(v) => u64::try_from(v).ok(),
            NumberRepr::Float(_) => None,
        }
    }

    pub fn as_i128(&self) -> Option<i128> {
        match self.repr {
            NumberRepr::PosInt(v) => i128::try_from(v).ok(),
            NumberRepr::NegInt(v) => Some(v),
            NumberRepr::Float(_) => None,
        }
    }

    pub fn as_u128(&self) -> Option<u128> {
        match self.repr {
            NumberRepr::PosInt(v) => Some(v),
            NumberRepr::NegInt(v) => u128::try_from(v).ok(),
            NumberRepr::Float(_) => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.repr {
            NumberRepr::PosInt(v) => Some(v as f64),
            NumberRepr::NegInt(v) => Some(v as f64),
            NumberRepr::Float(v) => Some(v),
        }
    }

    pub(crate) fn write_to(&self, out: &mut String) {
        use std::fmt::Write as _;
        match self.repr {
            NumberRepr::PosInt(v) => {
                let _ = write!(out, "{v}");
            }
            NumberRepr::NegInt(v) => {
                let _ = write!(out, "{v}");
            }
            NumberRepr::Float(v) => {
                if v == 0.0 && v.is_sign_negative() {
                    out.push_str("-0.0");
                } else {
                    let s = v.to_string();
                    out.push_str(&s);
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        out.push_str(".0");
                    }
                }
            }
        }
    }
}

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        match (self.repr, other.repr) {
            (NumberRepr::PosInt(a), NumberRepr::PosInt(b)) => a == b,
            (NumberRepr::NegInt(a), NumberRepr::NegInt(b)) => a == b,
            (NumberRepr::PosInt(a), NumberRepr::NegInt(b)) => b >= 0 && a == b as u128,
            (NumberRepr::NegInt(a), NumberRepr::PosInt(b)) => a >= 0 && (a as u128) == b,
            (NumberRepr::Float(a), NumberRepr::Float(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Number {}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        self.write_to(&mut s);
        f.write_str(&s)
    }
}

macro_rules! impl_from_int {
    ($($signed:ty),*; $($unsigned:ty),*) => {
        $(
            impl From<$signed> for Number {
                fn from(v: $signed) -> Self {
                    if v >= 0 {
                        Self { repr: NumberRepr::PosInt(v as u128) }
                    } else {
                        Self { repr: NumberRepr::NegInt(v as i128) }
                    }
                }
            }
        )*
        $(
            impl From<$unsigned> for Number {
                fn from(v: $unsigned) -> Self {
                    Self { repr: NumberRepr::PosInt(v as u128) }
                }
            }
        )*
    };
}
impl_from_int!(i8, i16, i32, i64, i128, isize; u8, u16, u32, u64, u128, usize);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map<String, Value>),
}

static NULL_VALUE: Value = Value::Null;

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn is_boolean(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }

    pub fn is_i64(&self) -> bool {
        matches!(self, Self::Number(n) if n.is_i64())
    }

    pub fn is_u64(&self) -> bool {
        matches!(self, Self::Number(n) if n.is_u64())
    }

    pub fn is_f64(&self) -> bool {
        matches!(self, Self::Number(n) if n.is_f64())
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(n) => n.as_i64(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) => n.as_u64(),
            _ => None,
        }
    }

    pub fn as_i128(&self) -> Option<i128> {
        match self {
            Self::Number(n) => n.as_i128(),
            _ => None,
        }
    }

    pub fn as_u128(&self) -> Option<u128> {
        match self {
            Self::Number(n) => n.as_u128(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => n.as_f64(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Object(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Map<String, Value>> {
        match self {
            Self::Object(m) => Some(m),
            _ => None,
        }
    }

    pub fn get<I: ValueIndex>(&self, index: I) -> Option<&Value> {
        index.index_into(self)
    }

    pub fn get_mut<I: ValueIndex>(&mut self, index: I) -> Option<&mut Value> {
        index.index_into_mut(self)
    }

    pub fn pointer(&self, pointer: &str) -> Option<&Value> {
        if pointer.is_empty() {
            return Some(self);
        }
        if !pointer.starts_with('/') {
            return None;
        }
        let mut cur = self;
        for token in pointer.split('/').skip(1) {
            let unescaped = token.replace("~1", "/").replace("~0", "~");
            cur = match cur {
                Value::Object(map) => map.get(&unescaped)?,
                Value::Array(arr) => {
                    let idx: usize = unescaped.parse().ok()?;
                    arr.get(idx)?
                }
                _ => return None,
            };
        }
        Some(cur)
    }

    pub fn pointer_mut(&mut self, pointer: &str) -> Option<&mut Value> {
        if pointer.is_empty() {
            return Some(self);
        }
        if !pointer.starts_with('/') {
            return None;
        }
        let mut cur = self;
        for token in pointer.split('/').skip(1) {
            let unescaped = token.replace("~1", "/").replace("~0", "~");
            cur = match cur {
                Value::Object(map) => map.get_mut(&unescaped)?,
                Value::Array(arr) => {
                    let idx: usize = unescaped.parse().ok()?;
                    arr.get_mut(idx)?
                }
                _ => return None,
            };
        }
        Some(cur)
    }

    pub fn take(&mut self) -> Value {
        std::mem::replace(self, Value::Null)
    }
}

pub trait ValueIndex {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value>;
    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value>;
    fn index_or_insert<'v>(&self, v: &'v mut Value) -> &'v mut Value;
}

impl ValueIndex for usize {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Array(arr) => arr.get(*self),
            _ => None,
        }
    }

    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Array(arr) => arr.get_mut(*self),
            _ => None,
        }
    }

    fn index_or_insert<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        match v {
            Value::Array(arr) => arr.get_mut(*self).expect("array index out of bounds"),
            _ => panic!("cannot index non-array JSON value by usize"),
        }
    }
}

impl ValueIndex for str {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        match v {
            Value::Object(map) => map.get(self),
            _ => None,
        }
    }

    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        match v {
            Value::Object(map) => map.get_mut(self),
            _ => None,
        }
    }

    fn index_or_insert<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        if matches!(v, Value::Null) {
            *v = Value::Object(Map::new());
        }
        match v {
            Value::Object(map) => map.entry(self.to_string()).or_insert(Value::Null),
            _ => panic!("cannot index non-object JSON value by str"),
        }
    }
}

impl ValueIndex for String {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        self.as_str().index_into(v)
    }

    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        self.as_str().index_into_mut(v)
    }

    fn index_or_insert<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        self.as_str().index_or_insert(v)
    }
}

impl<T: ValueIndex + ?Sized> ValueIndex for &T {
    fn index_into<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        (*self).index_into(v)
    }

    fn index_into_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        (*self).index_into_mut(v)
    }

    fn index_or_insert<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        (*self).index_or_insert(v)
    }
}

impl<I: ValueIndex> Index<I> for Value {
    type Output = Value;

    fn index(&self, index: I) -> &Self::Output {
        index.index_into(self).unwrap_or(&NULL_VALUE)
    }
}

impl<I: ValueIndex> IndexMut<I> for Value {
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        index.index_or_insert(self)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match crate::ser::to_string(self) {
            Ok(s) => f.write_str(&s),
            Err(_) => Err(fmt::Error),
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Self::String(s.to_string())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<std::borrow::Cow<'_, str>> for Value {
    fn from(s: std::borrow::Cow<'_, str>) -> Self {
        Self::String(s.into_owned())
    }
}

impl From<Number> for Value {
    fn from(n: Number) -> Self {
        Self::Number(n)
    }
}

impl From<f64> for Value {
    fn from(f: f64) -> Self {
        match Number::from_f64(f) {
            Some(n) => Self::Number(n),
            None => Self::Null,
        }
    }
}

impl From<f32> for Value {
    fn from(f: f32) -> Self {
        Self::from(f as f64)
    }
}

macro_rules! impl_from_int_val {
    ($($t:ty),*) => {
        $(
            impl From<$t> for Value {
                fn from(v: $t) -> Self {
                    Self::Number(Number::from(v))
                }
            }
        )*
    };
}
impl_from_int_val!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(vec: Vec<T>) -> Self {
        Self::Array(vec.into_iter().map(Into::into).collect())
    }
}

impl<T: Clone + Into<Value>> From<&[T]> for Value {
    fn from(slice: &[T]) -> Self {
        Self::Array(slice.iter().cloned().map(Into::into).collect())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(opt: Option<T>) -> Self {
        match opt {
            Some(v) => v.into(),
            None => Self::Null,
        }
    }
}

impl From<Map<String, Value>> for Value {
    fn from(map: Map<String, Value>) -> Self {
        Self::Object(map)
    }
}

impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self::Array(iter.into_iter().map(Into::into).collect())
    }
}

impl<K: Into<String>, V: Into<Value>> FromIterator<(K, V)> for Value {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Map::new();
        for (k, v) in iter {
            map.insert(k.into(), v.into());
        }
        Self::Object(map)
    }
}

pub fn to_value<T: crate::ser::JsonSerialize>(value: T) -> Result<Value> {
    let json = crate::ser::to_string(&value)?;
    crate::de::from_str(&json)
}

impl PartialEq<str> for Value {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}

impl PartialEq<String> for Value {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == Some(other.as_str())
    }
}

impl PartialEq<Value> for str {
    fn eq(&self, other: &Value) -> bool {
        other.as_str() == Some(self)
    }
}

impl PartialEq<Value> for &str {
    fn eq(&self, other: &Value) -> bool {
        other.as_str() == Some(*self)
    }
}

impl PartialEq<Value> for String {
    fn eq(&self, other: &Value) -> bool {
        other.as_str() == Some(self.as_str())
    }
}

impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}

impl PartialEq<Value> for bool {
    fn eq(&self, other: &Value) -> bool {
        other.as_bool() == Some(*self)
    }
}

macro_rules! impl_val_eq_int {
    ($($t:ty),*) => {
        $(
            impl PartialEq<$t> for Value {
                #[allow(irrefutable_let_patterns)]
                fn eq(&self, other: &$t) -> bool {
                    if let Ok(v) = i64::try_from(*other) {
                        if self.as_i64() == Some(v) {
                            return true;
                        }
                    }
                    if let Ok(v) = u64::try_from(*other) {
                        if self.as_u64() == Some(v) {
                            return true;
                        }
                    }
                    false
                }
            }
        )*
    };
}
impl_val_eq_int!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl PartialEq<f64> for Value {
    fn eq(&self, other: &f64) -> bool {
        self.as_f64() == Some(*other)
    }
}

pub fn from_value<T: crate::de::JsonDeserialize>(value: Value) -> Result<T> {
    T::from_json_value(&value)
}

pub fn from_value_ref<T: crate::de::JsonDeserialize>(value: &Value) -> Result<T> {
    T::from_json_value(value)
}

pub fn custom_error(msg: impl Into<String>) -> Error {
    Error::custom(msg)
}
