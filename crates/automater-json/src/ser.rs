use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hash};
use std::io::Write;
use std::rc::Rc;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::value::{Number, Value};

pub trait JsonSerialize {
    fn write_json(&self, out: &mut String) -> Result<()>;
}

pub fn write_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn to_string<T: JsonSerialize + ?Sized>(value: &T) -> Result<String> {
    let mut out = String::with_capacity(64);
    value.write_json(&mut out)?;
    Ok(out)
}

pub fn to_vec<T: JsonSerialize + ?Sized>(value: &T) -> Result<Vec<u8>> {
    Ok(to_string(value)?.into_bytes())
}

pub fn to_writer<W: Write, T: JsonSerialize + ?Sized>(mut writer: W, value: &T) -> Result<()> {
    let s = to_string(value)?;
    writer.write_all(s.as_bytes())?;
    Ok(())
}

pub fn to_string_pretty<T: JsonSerialize + ?Sized>(value: &T) -> Result<String> {
    let compact = to_string(value)?;
    let mut out = String::with_capacity(compact.len() + compact.len() / 4 + 32);
    prettify_compact_json(&compact, &mut out);
    Ok(out)
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn prettify_compact_json(compact: &str, out: &mut String) {
    let bytes = compact.as_bytes();
    let mut i = 0usize;
    let mut indent = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                let mut escaped = false;
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        break;
                    }
                }
                out.push_str(&compact[start..i]);
            }
            b'{' | b'[' => {
                let open = bytes[i];
                let close = if open == b'{' { b'}' } else { b']' };
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == close {
                    out.push(open as char);
                    out.push(close as char);
                    i = j + 1;
                } else {
                    out.push(open as char);
                    out.push('\n');
                    indent += 2;
                    push_indent(out, indent);
                    i += 1;
                }
            }
            b'}' | b']' => {
                indent = indent.saturating_sub(2);
                out.push('\n');
                push_indent(out, indent);
                out.push(bytes[i] as char);
                i += 1;
            }
            b',' => {
                out.push_str(",\n");
                push_indent(out, indent);
                i += 1;
            }
            b':' => {
                out.push_str(": ");
                i += 1;
            }
            b if b.is_ascii_whitespace() => {
                i += 1;
            }
            _ => {
                let rest = &compact[i..];
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
}

pub fn to_vec_pretty<T: JsonSerialize + ?Sized>(value: &T) -> Result<Vec<u8>> {
    Ok(to_string_pretty(value)?.into_bytes())
}

pub fn to_writer_pretty<W: Write, T: JsonSerialize + ?Sized>(
    mut writer: W,
    value: &T,
) -> Result<()> {
    let s = to_string_pretty(value)?;
    writer.write_all(s.as_bytes())?;
    Ok(())
}

impl JsonSerialize for Value {
    fn write_json(&self, out: &mut String) -> Result<()> {
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => n.write_to(out),
            Value::String(s) => write_json_str(s, out),
            Value::Array(arr) => {
                out.push('[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out)?;
                }
                out.push(']');
            }
            Value::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_str(k, out);
                    out.push(':');
                    v.write_json(out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }
}

impl JsonSerialize for Number {
    fn write_json(&self, out: &mut String) -> Result<()> {
        self.write_to(out);
        Ok(())
    }
}

impl JsonSerialize for () {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push_str("null");
        Ok(())
    }
}

impl JsonSerialize for bool {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push_str(if *self { "true" } else { "false" });
        Ok(())
    }
}

macro_rules! impl_ser_int {
    ($($t:ty),*) => {
        $(
            impl JsonSerialize for $t {
                fn write_json(&self, out: &mut String) -> Result<()> {
                    let _ = write!(out, "{self}");
                    Ok(())
                }
            }
        )*
    };
}
impl_ser_int!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

impl JsonSerialize for f32 {
    fn write_json(&self, out: &mut String) -> Result<()> {
        if !self.is_finite() {
            out.push_str("null");
            return Ok(());
        }
        Number::from_f64(*self as f64)
            .ok_or_else(|| Error::custom("non-finite f32"))?
            .write_to(out);
        Ok(())
    }
}

impl JsonSerialize for f64 {
    fn write_json(&self, out: &mut String) -> Result<()> {
        if !self.is_finite() {
            out.push_str("null");
            return Ok(());
        }
        Number::from_f64(*self)
            .ok_or_else(|| Error::custom("non-finite f64"))?
            .write_to(out);
        Ok(())
    }
}

impl JsonSerialize for char {
    fn write_json(&self, out: &mut String) -> Result<()> {
        let mut buf = [0u8; 4];
        write_json_str(self.encode_utf8(&mut buf), out);
        Ok(())
    }
}

impl JsonSerialize for str {
    fn write_json(&self, out: &mut String) -> Result<()> {
        write_json_str(self, out);
        Ok(())
    }
}

impl JsonSerialize for String {
    fn write_json(&self, out: &mut String) -> Result<()> {
        write_json_str(self, out);
        Ok(())
    }
}

impl JsonSerialize for Cow<'_, str> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        write_json_str(self.as_ref(), out);
        Ok(())
    }
}

impl JsonSerialize for std::path::Path {
    fn write_json(&self, out: &mut String) -> Result<()> {
        let s = self
            .to_str()
            .ok_or_else(|| Error::custom("non-UTF-8 path cannot serialize to JSON"))?;
        write_json_str(s, out);
        Ok(())
    }
}

impl JsonSerialize for std::path::PathBuf {
    fn write_json(&self, out: &mut String) -> Result<()> {
        self.as_path().write_json(out)
    }
}

impl JsonSerialize for std::net::IpAddr {
    fn write_json(&self, out: &mut String) -> Result<()> {
        write_json_str(&self.to_string(), out);
        Ok(())
    }
}

impl JsonSerialize for std::net::SocketAddr {
    fn write_json(&self, out: &mut String) -> Result<()> {
        write_json_str(&self.to_string(), out);
        Ok(())
    }
}

impl<T: JsonSerialize + ?Sized> JsonSerialize for &T {
    fn write_json(&self, out: &mut String) -> Result<()> {
        (**self).write_json(out)
    }
}

impl<T: JsonSerialize + ?Sized> JsonSerialize for &mut T {
    fn write_json(&self, out: &mut String) -> Result<()> {
        (**self).write_json(out)
    }
}

impl<T: JsonSerialize + ?Sized> JsonSerialize for Box<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        (**self).write_json(out)
    }
}

impl<T: JsonSerialize + ?Sized> JsonSerialize for Arc<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        (**self).write_json(out)
    }
}

impl<T: JsonSerialize + ?Sized> JsonSerialize for Rc<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        (**self).write_json(out)
    }
}

impl<T: JsonSerialize> JsonSerialize for Option<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        match self {
            Some(v) => v.write_json(out),
            None => {
                out.push_str("null");
                Ok(())
            }
        }
    }
}

impl<T: JsonSerialize> JsonSerialize for [T] {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out)?;
        }
        out.push(']');
        Ok(())
    }
}

impl<T: JsonSerialize> JsonSerialize for Vec<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        self.as_slice().write_json(out)
    }
}

impl<T: JsonSerialize> JsonSerialize for VecDeque<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out)?;
        }
        out.push(']');
        Ok(())
    }
}

impl<T: JsonSerialize, const N: usize> JsonSerialize for [T; N] {
    fn write_json(&self, out: &mut String) -> Result<()> {
        self.as_slice().write_json(out)
    }
}

impl<T: JsonSerialize> JsonSerialize for BTreeSet<T> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out)?;
        }
        out.push(']');
        Ok(())
    }
}

impl<T: JsonSerialize, S> JsonSerialize for HashSet<T, S> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            item.write_json(out)?;
        }
        out.push(']');
        Ok(())
    }
}

fn write_json_key<K: JsonSerialize>(key: &K, out: &mut String) -> Result<()> {
    let mut encoded = String::new();
    key.write_json(&mut encoded)?;
    if encoded.starts_with('"') {
        out.push_str(&encoded);
    } else {
        write_json_str(&encoded, out);
    }
    Ok(())
}

impl<K: JsonSerialize, V: JsonSerialize> JsonSerialize for BTreeMap<K, V> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('{');
        for (i, (k, v)) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_key(k, out)?;
            out.push(':');
            v.write_json(out)?;
        }
        out.push('}');
        Ok(())
    }
}

impl<K: JsonSerialize + Eq + Hash, V: JsonSerialize, S: BuildHasher> JsonSerialize
    for HashMap<K, V, S>
{
    fn write_json(&self, out: &mut String) -> Result<()> {
        out.push('{');
        for (i, (k, v)) in self.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_key(k, out)?;
            out.push(':');
            v.write_json(out)?;
        }
        out.push('}');
        Ok(())
    }
}

macro_rules! impl_ser_tuple {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name: JsonSerialize),+> JsonSerialize for ($($name,)+) {
            fn write_json(&self, out: &mut String) -> Result<()> {
                out.push('[');
                let mut first = true;
                $(
                    if !first { out.push(','); }
                    first = false;
                    self.$idx.write_json(out)?;
                )+
                let _ = first;
                out.push(']');
                Ok(())
            }
        }
    };
}

impl_ser_tuple!(A: 0);
impl_ser_tuple!(A: 0, B: 1);
impl_ser_tuple!(A: 0, B: 1, C: 2);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10);
impl_ser_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7, I: 8, J: 9, K: 10, L: 11);

impl<T: JsonSerialize, E: JsonSerialize> JsonSerialize for std::result::Result<T, E> {
    fn write_json(&self, out: &mut String) -> Result<()> {
        match self {
            Ok(v) => {
                out.push_str("{\"Ok\":");
                v.write_json(out)?;
                out.push('}');
                Ok(())
            }
            Err(e) => {
                out.push_str("{\"Err\":");
                e.write_json(out)?;
                out.push('}');
                Ok(())
            }
        }
    }
}
