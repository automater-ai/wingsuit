use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::io::Read;
use std::rc::Rc;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::value::{Map, Number, NumberRepr, Value};

pub const MAX_DEPTH: usize = 512;

pub trait JsonDeserialize: Sized {
    fn from_json_value(value: &Value) -> Result<Self>;
    #[doc(hidden)]
    fn __json_collect_known_keys(_out: &mut Vec<String>) -> bool {
        false
    }
}

pub fn from_str<T: JsonDeserialize>(s: &str) -> Result<T> {
    let val = parse_str(s)?;
    T::from_json_value(&val)
}

pub fn from_slice<T: JsonDeserialize>(v: &[u8]) -> Result<T> {
    let s = std::str::from_utf8(v).map_err(|e| Error::custom(format!("invalid UTF-8: {e}")))?;
    from_str(s)
}

pub fn from_reader<R: Read, T: JsonDeserialize>(mut rdr: R) -> Result<T> {
    let mut buf = String::new();
    rdr.read_to_string(&mut buf)?;
    from_str(&buf)
}

pub fn parse_str(s: &str) -> Result<Value> {
    let mut parser = Parser::new(s.as_bytes());
    parser.skip_ws();
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(parser.syntax_err("trailing characters"));
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn syntax_err(&self, msg: &str) -> Error {
        Error::syntax(self.line, self.col, msg)
    }

    fn eof_err(&self) -> Error {
        Error::eof(self.line, self.col)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.bump();
                }
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value> {
        if depth > MAX_DEPTH {
            return Err(self.syntax_err("JSON nesting depth exceeded"));
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| self.eof_err())?;
        match b {
            b'n' => {
                self.expect_bytes(b"null")?;
                Ok(Value::Null)
            }
            b't' => {
                self.expect_bytes(b"true")?;
                Ok(Value::Bool(true))
            }
            b'f' => {
                self.expect_bytes(b"false")?;
                Ok(Value::Bool(false))
            }
            b'"' => Ok(Value::String(self.parse_string()?)),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => Ok(Value::Number(self.parse_number()?)),
            _ => Err(self.syntax_err("unexpected character")),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<()> {
        for &eb in expected {
            match self.bump() {
                Some(b) if b == eb => {}
                Some(_) => return Err(self.syntax_err("unexpected literal")),
                None => return Err(self.eof_err()),
            }
        }
        Ok(())
    }

    fn parse_array(&mut self, depth: usize) -> Result<Value> {
        self.bump(); // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.bump();
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.bump() {
                Some(b',') => {}
                Some(b']') => break,
                Some(_) => return Err(self.syntax_err("expected ',' or ']' in array")),
                None => return Err(self.eof_err()),
            }
        }
        Ok(Value::Array(items))
    }

    fn parse_object(&mut self, depth: usize) -> Result<Value> {
        self.bump(); // '{'
        self.skip_ws();
        let mut map = Map::new();
        if self.peek() == Some(b'}') {
            self.bump();
            return Ok(Value::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.syntax_err("expected object key string"));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            match self.bump() {
                Some(b':') => {}
                Some(_) => return Err(self.syntax_err("expected ':' after object key")),
                None => return Err(self.eof_err()),
            }
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_ws();
            match self.bump() {
                Some(b',') => {}
                Some(b'}') => break,
                Some(_) => return Err(self.syntax_err("expected ',' or '}' in object")),
                None => return Err(self.eof_err()),
            }
        }
        Ok(Value::Object(map))
    }

    fn parse_string(&mut self) -> Result<String> {
        self.bump(); // '"'
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(&b) = self.bytes.get(self.pos) {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
                self.col += 1;
            }
            if self.pos > start {
                let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| self.syntax_err("invalid UTF-8 in string"))?;
                out.push_str(slice);
            }
            let b = self.bump().ok_or_else(|| self.eof_err())?;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.bump().ok_or_else(|| self.eof_err())?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // High surrogate: require \uXXXX low surrogate
                                if self.bump() != Some(b'\\') || self.bump() != Some(b'u') {
                                    return Err(self.syntax_err("unpaired high UTF-16 surrogate"));
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.syntax_err("invalid low UTF-16 surrogate"));
                                }
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                let ch = char::from_u32(cp)
                                    .ok_or_else(|| self.syntax_err("invalid unicode scalar"))?;
                                out.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err(self.syntax_err("lone low UTF-16 surrogate"));
                            } else {
                                let ch = char::from_u32(code as u32)
                                    .ok_or_else(|| self.syntax_err("invalid unicode scalar"))?;
                                out.push(ch);
                            }
                        }
                        _ => return Err(self.syntax_err("invalid escape sequence")),
                    }
                }
                _ => return Err(self.syntax_err("unescaped control character in string")),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16> {
        let mut val = 0u16;
        for _ in 0..4 {
            let b = self.bump().ok_or_else(|| self.eof_err())?;
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(self.syntax_err("invalid hex digit in \\u escape")),
            };
            val = (val << 4) | (d as u16);
        }
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Number> {
        let start = self.pos;
        let mut neg = false;
        if self.peek() == Some(b'-') {
            neg = true;
            self.bump();
        }
        match self.peek() {
            Some(b'0') => {
                self.bump();
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(self.syntax_err("leading zero in JSON number"));
                }
            }
            Some(b'1'..=b'9') => {
                self.bump();
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.bump();
                }
            }
            Some(_) => return Err(self.syntax_err("invalid JSON number")),
            None => return Err(self.eof_err()),
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.bump();
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.syntax_err("expected digit after decimal point"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.syntax_err("expected digit in exponent"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.bump();
            }
        }

        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.syntax_err("invalid UTF-8 in number"))?;
        if !is_float {
            if neg {
                if let Ok(v) = raw.parse::<i128>() {
                    return Ok(Number {
                        repr: NumberRepr::NegInt(v),
                    });
                }
            } else if let Ok(v) = raw.parse::<u128>() {
                return Ok(Number {
                    repr: NumberRepr::PosInt(v),
                });
            }
        }
        let f = raw
            .parse::<f64>()
            .map_err(|_| self.syntax_err("invalid f64 literal"))?;
        Number::from_f64(f).ok_or_else(|| self.syntax_err("number out of f64 range"))
    }
}

impl JsonDeserialize for Value {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
}

impl JsonDeserialize for Number {
    fn from_json_value(value: &Value) -> Result<Self> {
        match value {
            Value::Number(n) => Ok(*n),
            _ => Err(Error::custom("expected JSON number")),
        }
    }
}

impl JsonDeserialize for () {
    fn from_json_value(value: &Value) -> Result<Self> {
        match value {
            Value::Null => Ok(()),
            _ => Err(Error::custom("expected JSON null")),
        }
    }
}

impl JsonDeserialize for bool {
    fn from_json_value(value: &Value) -> Result<Self> {
        value
            .as_bool()
            .ok_or_else(|| Error::custom("expected JSON boolean"))
    }
}

macro_rules! impl_de_signed {
    ($($t:ty),*) => {
        $(
            impl JsonDeserialize for $t {
                fn from_json_value(value: &Value) -> Result<Self> {
                    let n = value.as_i64().ok_or_else(|| Error::custom("expected signed integer"))?;
                    Self::try_from(n).map_err(|_| Error::custom("integer out of range"))
                }
            }
        )*
    };
}
impl_de_signed!(i8, i16, i32, i64, isize);

macro_rules! impl_de_unsigned {
    ($($t:ty),*) => {
        $(
            impl JsonDeserialize for $t {
                fn from_json_value(value: &Value) -> Result<Self> {
                    let n = value.as_u64().ok_or_else(|| Error::custom("expected unsigned integer"))?;
                    Self::try_from(n).map_err(|_| Error::custom("integer out of range"))
                }
            }
        )*
    };
}
impl_de_unsigned!(u8, u16, u32, u64, usize);

impl JsonDeserialize for i128 {
    fn from_json_value(value: &Value) -> Result<Self> {
        value
            .as_i128()
            .ok_or_else(|| Error::custom("expected i128 integer"))
    }
}

impl JsonDeserialize for u128 {
    fn from_json_value(value: &Value) -> Result<Self> {
        value
            .as_u128()
            .ok_or_else(|| Error::custom("expected u128 integer"))
    }
}

impl JsonDeserialize for f32 {
    fn from_json_value(value: &Value) -> Result<Self> {
        let f = value
            .as_f64()
            .ok_or_else(|| Error::custom("expected JSON number"))?;
        Ok(f as f32)
    }
}

impl JsonDeserialize for f64 {
    fn from_json_value(value: &Value) -> Result<Self> {
        value
            .as_f64()
            .ok_or_else(|| Error::custom("expected JSON number"))
    }
}

impl JsonDeserialize for char {
    fn from_json_value(value: &Value) -> Result<Self> {
        let s = value
            .as_str()
            .ok_or_else(|| Error::custom("expected single-character JSON string"))?;
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Ok(c),
            _ => Err(Error::custom("expected single-character JSON string")),
        }
    }
}

impl JsonDeserialize for String {
    fn from_json_value(value: &Value) -> Result<Self> {
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::custom("expected JSON string"))
    }
}

impl JsonDeserialize for Box<str> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(String::from_json_value(value)?.into_boxed_str())
    }
}

impl JsonDeserialize for Cow<'_, str> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Cow::Owned(String::from_json_value(value)?))
    }
}

impl JsonDeserialize for std::path::PathBuf {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Self::from(String::from_json_value(value)?))
    }
}

impl JsonDeserialize for std::net::IpAddr {
    fn from_json_value(value: &Value) -> Result<Self> {
        String::from_json_value(value)?
            .parse()
            .map_err(|e| Error::custom(format!("invalid IpAddr: {e}")))
    }
}

impl JsonDeserialize for std::net::SocketAddr {
    fn from_json_value(value: &Value) -> Result<Self> {
        String::from_json_value(value)?
            .parse()
            .map_err(|e| Error::custom(format!("invalid SocketAddr: {e}")))
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Box<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Box::new(T::from_json_value(value)?))
    }
    fn __json_collect_known_keys(out: &mut Vec<String>) -> bool {
        T::__json_collect_known_keys(out)
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Arc<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Arc::new(T::from_json_value(value)?))
    }
    fn __json_collect_known_keys(out: &mut Vec<String>) -> bool {
        T::__json_collect_known_keys(out)
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Rc<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Rc::new(T::from_json_value(value)?))
    }
    fn __json_collect_known_keys(out: &mut Vec<String>) -> bool {
        T::__json_collect_known_keys(out)
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Option<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(T::from_json_value(value)?))
        }
    }
    fn __json_collect_known_keys(out: &mut Vec<String>) -> bool {
        T::__json_collect_known_keys(out)
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Vec<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let arr = value
            .as_array()
            .ok_or_else(|| Error::custom("expected JSON array"))?;
        arr.iter().map(T::from_json_value).collect()
    }
}

impl<T: JsonDeserialize> JsonDeserialize for Box<[T]> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Vec::<T>::from_json_value(value)?.into_boxed_slice())
    }
}

impl<T: JsonDeserialize> JsonDeserialize for VecDeque<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        Ok(Vec::<T>::from_json_value(value)?.into())
    }
}

impl<T: JsonDeserialize, const N: usize> JsonDeserialize for [T; N] {
    fn from_json_value(value: &Value) -> Result<Self> {
        let vec = Vec::<T>::from_json_value(value)?;
        vec.try_into()
            .map_err(|_| Error::custom("array length mismatch"))
    }
}

impl<T: JsonDeserialize + Ord> JsonDeserialize for BTreeSet<T> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let arr = value
            .as_array()
            .ok_or_else(|| Error::custom("expected JSON array"))?;
        arr.iter().map(T::from_json_value).collect()
    }
}

impl<T: JsonDeserialize + Eq + Hash, S: BuildHasher + Default> JsonDeserialize for HashSet<T, S> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let arr = value
            .as_array()
            .ok_or_else(|| Error::custom("expected JSON array"))?;
        let mut set = HashSet::with_capacity_and_hasher(arr.len(), S::default());
        for item in arr {
            set.insert(T::from_json_value(item)?);
        }
        Ok(set)
    }
}

impl<V: JsonDeserialize> JsonDeserialize for BTreeMap<String, V> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let obj = value
            .as_object()
            .ok_or_else(|| Error::custom("expected JSON object"))?;
        let mut map = BTreeMap::new();
        for (k, v) in obj {
            map.insert(k.clone(), V::from_json_value(v)?);
        }
        Ok(map)
    }
}

impl<V: JsonDeserialize, S: BuildHasher + Default> JsonDeserialize for HashMap<String, V, S> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let obj = value
            .as_object()
            .ok_or_else(|| Error::custom("expected JSON object"))?;
        let mut map = HashMap::with_capacity_and_hasher(obj.len(), S::default());
        for (k, v) in obj {
            map.insert(k.clone(), V::from_json_value(v)?);
        }
        Ok(map)
    }
}

macro_rules! impl_de_tuple {
    ($($ty:ident / $var:ident : $idx:tt),+) => {
        impl<$($ty: JsonDeserialize),+> JsonDeserialize for ($($ty,)+) {
            fn from_json_value(value: &Value) -> Result<Self> {
                let arr = value
                    .as_array()
                    .ok_or_else(|| Error::custom("expected JSON array for tuple"))?;
                let mut idx = 0usize;
                $(
                    let $var = {
                        let el = arr.get(idx).ok_or_else(|| Error::custom("tuple length mismatch"))?;
                        idx += 1;
                        $ty::from_json_value(el)?
                    };
                )+
                if idx != arr.len() {
                    return Err(Error::custom("tuple length mismatch"));
                }
                Ok(($($var,)+))
            }
        }
    };
}

impl_de_tuple!(A / a: 0);
impl_de_tuple!(A / a: 0, B / b: 1);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6, H / h: 7);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6, H / h: 7, I / i: 8);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6, H / h: 7, I / i: 8, J / j: 9);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6, H / h: 7, I / i: 8, J / j: 9, K / k: 10);
impl_de_tuple!(A / a: 0, B / b: 1, C / c: 2, D / d: 3, E / e: 4, F / f: 5, G / g: 6, H / h: 7, I / i: 8, J / j: 9, K / k: 10, L / l: 11);

impl<T: JsonDeserialize, E: JsonDeserialize> JsonDeserialize for std::result::Result<T, E> {
    fn from_json_value(value: &Value) -> Result<Self> {
        let obj = value
            .as_object()
            .ok_or_else(|| Error::custom("expected JSON object for Result"))?;
        if obj.len() != 1 {
            return Err(Error::custom("expected single-key object for Result"));
        }
        if let Some(v) = obj.get("Ok") {
            Ok(Ok(T::from_json_value(v)?))
        } else if let Some(e) = obj.get("Err") {
            Ok(Err(E::from_json_value(e)?))
        } else {
            Err(Error::custom("expected Ok or Err key"))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IgnoredAny;

impl JsonDeserialize for IgnoredAny {
    fn from_json_value(_value: &Value) -> Result<Self> {
        Ok(Self)
    }
}

pub struct Deserializer<'a> {
    input: &'a str,
}

impl<'a> Deserializer<'a> {
    pub fn from_str(input: &'a str) -> Self {
        Self { input }
    }

    pub fn into_iter<T: JsonDeserialize>(self) -> StreamDeserializer<'a, T> {
        StreamDeserializer {
            parser: Parser::new(self.input.as_bytes()),
            failed: false,
            _marker: std::marker::PhantomData,
        }
    }
}

pub struct StreamDeserializer<'a, T> {
    parser: Parser<'a>,
    failed: bool,
    _marker: std::marker::PhantomData<T>,
}

impl<'a, T> StreamDeserializer<'a, T> {
    pub fn byte_offset(&self) -> usize {
        self.parser.pos
    }
}

impl<'a, T: JsonDeserialize> Iterator for StreamDeserializer<'a, T> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        self.parser.skip_ws();
        if self.parser.pos >= self.parser.bytes.len() {
            return None;
        }
        match self.parser.parse_value(0) {
            Ok(val) => match T::from_json_value(&val) {
                Ok(v) => Some(Ok(v)),
                Err(e) => {
                    self.failed = true;
                    Some(Err(e))
                }
            },
            Err(e) => {
                self.failed = true;
                Some(Err(e))
            }
        }
    }
}
