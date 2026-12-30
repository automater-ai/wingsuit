//! Thin Unix-socket D-Bus 1.0 wire-protocol client replacing `zbus`/`ksni`/`async-io` where needed.
//!
//! Supports `DBUS_SESSION_BUS_ADDRESS` (`unix:path=...`, `unix:abstract=...`),
//! SASL `AUTH EXTERNAL`, `org.freedesktop.DBus.Hello`, little-endian D-Bus message
//! marshaling & unmarshaling (`y, b, n, q, i, u, x, t, d, s, o, g, a, (), v, {}`).

use std::collections::BTreeMap;
use std::fmt;
#[cfg(unix)]
use std::io::Write;
use std::io::{self, Read};
#[cfg(unix)]
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(target_os = "linux")]
mod descriptor;

const MAX_DBUS_DEPTH: usize = 64;

#[derive(Debug)]
pub enum DbusError {
    Io(io::Error),
    Protocol(String),
    Remote { name: String, message: String },
    Unsupported(&'static str),
}

impl fmt::Display for DbusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "D-Bus I/O error: {e}"),
            Self::Protocol(m) => write!(f, "D-Bus protocol error: {m}"),
            Self::Remote { name, message } => write!(f, "D-Bus remote error {name}: {message}"),
            Self::Unsupported(m) => write!(f, "D-Bus unsupported: {m}"),
        }
    }
}

impl std::error::Error for DbusError {}

impl From<io::Error> for DbusError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    Int16(i16),
    Uint16(u16),
    Int32(i32),
    Uint32(u32),
    Int64(i64),
    Uint64(u64),
    Double(f64),
    String(String),
    ObjectPath(String),
    Signature(String),
    Array(String, Vec<Value>),
    Struct(Vec<Value>),
    Variant(Box<Value>),
    Dict(String, String, Vec<(Value, Value)>),
}

impl Value {
    pub fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".into(),
            Self::Bool(_) => "b".into(),
            Self::Int16(_) => "n".into(),
            Self::Uint16(_) => "q".into(),
            Self::Int32(_) => "i".into(),
            Self::Uint32(_) => "u".into(),
            Self::Int64(_) => "x".into(),
            Self::Uint64(_) => "t".into(),
            Self::Double(_) => "d".into(),
            Self::String(_) => "s".into(),
            Self::ObjectPath(_) => "o".into(),
            Self::Signature(_) => "g".into(),
            Self::Array(elem_sig, _) => format!("a{elem_sig}"),
            Self::Struct(fields) => {
                let mut s = String::from("(");
                for f in fields {
                    s.push_str(&f.signature());
                }
                s.push(')');
                s
            }
            Self::Variant(_) => "v".into(),
            Self::Dict(ks, vs, _) => format!("a{{{ks}{vs}}}"),
        }
    }
}

fn align_up(len: usize, align: usize) -> usize {
    (len + align - 1) & !(align - 1)
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let target = align_up(buf.len(), align);
    if target > buf.len() {
        buf.resize(target, 0);
    }
}

fn sig_align(sig: &str) -> usize {
    match sig.as_bytes().first().copied() {
        Some(b'y' | b'g' | b'v') => 1,
        Some(b'n' | b'q') => 2,
        Some(b'b' | b'i' | b'u' | b's' | b'o' | b'a') => 4,
        Some(b'x' | b't' | b'd' | b'(' | b'{') => 8,
        _ => 1,
    }
}

pub fn marshal_value(buf: &mut Vec<u8>, val: &Value) {
    match val {
        Value::Byte(v) => buf.push(*v),
        Value::Bool(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&u32::from(*v).to_le_bytes());
        }
        Value::Int16(v) => {
            pad_to(buf, 2);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint16(v) => {
            pad_to(buf, 2);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Int32(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint32(v) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Int64(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Uint64(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::Double(v) => {
            pad_to(buf, 8);
            buf.extend_from_slice(&v.to_le_bytes());
        }
        Value::String(s) | Value::ObjectPath(s) => {
            pad_to(buf, 4);
            buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        Value::Signature(s) => {
            buf.push(s.len() as u8);
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        Value::Variant(inner) => {
            let sig = inner.signature();
            buf.push(sig.len() as u8);
            buf.extend_from_slice(sig.as_bytes());
            buf.push(0);
            marshal_value(buf, inner);
        }
        Value::Array(elem_sig, items) => {
            pad_to(buf, 4);
            let len_pos = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            pad_to(buf, sig_align(elem_sig));
            let start = buf.len();
            for item in items {
                marshal_value(buf, item);
            }
            let byte_len = (buf.len() - start) as u32;
            buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }
        Value::Struct(fields) => {
            pad_to(buf, 8);
            for f in fields {
                marshal_value(buf, f);
            }
        }
        Value::Dict(_ks, _vs, entries) => {
            pad_to(buf, 4);
            let len_pos = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            pad_to(buf, 8);
            let start = buf.len();
            for (k, v) in entries {
                pad_to(buf, 8);
                marshal_value(buf, k);
                marshal_value(buf, v);
            }
            let byte_len = (buf.len() - start) as u32;
            buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }
    }
}

pub struct WireReader<'a> {
    data: &'a [u8],
    pos: usize,
    le: bool,
}

impl<'a> WireReader<'a> {
    pub fn new(data: &'a [u8], le: bool) -> Self {
        Self { data, pos: 0, le }
    }

    fn align(&mut self, a: usize) -> Result<(), DbusError> {
        let next = align_up(self.pos, a);
        if next > self.data.len() {
            return Err(DbusError::Protocol("EOF aligning D-Bus value".into()));
        }
        self.pos = next;
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, DbusError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus byte".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_u32(&mut self) -> Result<u32, DbusError> {
        self.align(4)?;
        let s: [u8; 4] = self
            .data
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus u32".into()))?
            .try_into()
            .unwrap();
        self.pos += 4;
        Ok(if self.le {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    }

    fn read_u16(&mut self) -> Result<u16, DbusError> {
        self.align(2)?;
        let s: [u8; 2] = self
            .data
            .get(self.pos..self.pos + 2)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus u16".into()))?
            .try_into()
            .unwrap();
        self.pos += 2;
        Ok(if self.le {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    }

    fn read_u64(&mut self) -> Result<u64, DbusError> {
        self.align(8)?;
        let s: [u8; 8] = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus u64".into()))?
            .try_into()
            .unwrap();
        self.pos += 8;
        Ok(if self.le {
            u64::from_le_bytes(s)
        } else {
            u64::from_be_bytes(s)
        })
    }

    fn read_string(&mut self) -> Result<String, DbusError> {
        let len = self.read_u32()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| DbusError::Protocol("D-Bus string length overflow".into()))?;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus string".into()))?;
        if self.data.get(end) != Some(&0) {
            return Err(DbusError::Protocol("D-Bus string missing trailing NUL".into()));
        }
        self.pos = end + 1;
        String::from_utf8(bytes.to_vec())
            .map_err(|e| DbusError::Protocol(format!("invalid UTF-8 in D-Bus string: {e}")))
    }

    fn read_sig_str(&mut self) -> Result<String, DbusError> {
        let len = self.read_u8()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| DbusError::Protocol("D-Bus signature length overflow".into()))?;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| DbusError::Protocol("EOF reading D-Bus signature".into()))?;
        if self.data.get(end) != Some(&0) {
            return Err(DbusError::Protocol(
                "D-Bus signature missing trailing NUL".into(),
            ));
        }
        self.pos = end + 1;
        String::from_utf8(bytes.to_vec())
            .map_err(|e| DbusError::Protocol(format!("invalid UTF-8 in D-Bus signature: {e}")))
    }

    pub fn read_values(&mut self, sig: &str) -> Result<Vec<Value>, DbusError> {
        self.read_values_depth(sig, 0)
    }

    fn read_values_depth(&mut self, sig: &str, depth: usize) -> Result<Vec<Value>, DbusError> {
        if depth > MAX_DBUS_DEPTH {
            return Err(DbusError::Protocol("D-Bus nesting depth exceeded".into()));
        }
        let mut out = Vec::new();
        let mut rest = sig;
        while !rest.is_empty() {
            let (val, consumed) = self.read_one(rest, depth)?;
            out.push(val);
            rest = &rest[consumed..];
        }
        Ok(out)
    }

    fn read_one(&mut self, sig: &str, depth: usize) -> Result<(Value, usize), DbusError> {
        if depth > MAX_DBUS_DEPTH {
            return Err(DbusError::Protocol("D-Bus nesting depth exceeded".into()));
        }
        let Some(&b) = sig.as_bytes().first() else {
            return Err(DbusError::Protocol("empty D-Bus signature".into()));
        };
        match b {
            b'y' => Ok((Value::Byte(self.read_u8()?), 1)),
            b'b' => Ok((Value::Bool(self.read_u32()? != 0), 1)),
            b'n' => Ok((Value::Int16(self.read_u16()? as i16), 1)),
            b'q' => Ok((Value::Uint16(self.read_u16()?), 1)),
            b'i' => Ok((Value::Int32(self.read_u32()? as i32), 1)),
            b'u' => Ok((Value::Uint32(self.read_u32()?), 1)),
            b'x' => Ok((Value::Int64(self.read_u64()? as i64), 1)),
            b't' => Ok((Value::Uint64(self.read_u64()?), 1)),
            b'd' => Ok((Value::Double(f64::from_bits(self.read_u64()?)), 1)),
            b's' => Ok((Value::String(self.read_string()?), 1)),
            b'o' => Ok((Value::ObjectPath(self.read_string()?), 1)),
            b'g' => Ok((Value::Signature(self.read_sig_str()?), 1)),
            b'v' => {
                let inner_sig = self.read_sig_str()?;
                if inner_sig.is_empty() {
                    return Err(DbusError::Protocol("empty D-Bus variant signature".into()));
                }
                let (v, consumed) = self.read_one(&inner_sig, depth + 1)?;
                if consumed != inner_sig.len() {
                    return Err(DbusError::Protocol(
                        "D-Bus variant signature must contain single complete type".into(),
                    ));
                }
                Ok((Value::Variant(Box::new(v)), 1))
            }
            b'(' => {
                let end = find_matching(sig, b'(', b')')?;
                if end == 1 {
                    return Err(DbusError::Protocol("empty D-Bus struct signature".into()));
                }
                self.align(8)?;
                let fields = self.read_values_depth(&sig[1..end], depth + 1)?;
                Ok((Value::Struct(fields), end + 1))
            }
            b'a' => {
                let elem_sig_rest = &sig[1..];
                let elem_len = single_sig_len(elem_sig_rest)?;
                let elem_sig = &elem_sig_rest[..elem_len];
                let byte_len = self.read_u32()? as usize;
                self.align(sig_align(elem_sig))?;
                let end_pos = self
                    .pos
                    .checked_add(byte_len)
                    .ok_or_else(|| DbusError::Protocol("D-Bus array length overflow".into()))?;
                if end_pos > self.data.len() {
                    return Err(DbusError::Protocol("D-Bus array exceeds message".into()));
                }
                if elem_sig.starts_with('{') {
                    let inner = &elem_sig[1..elem_sig.len() - 1];
                    if inner.is_empty() {
                        return Err(DbusError::Protocol("empty D-Bus dict signature".into()));
                    }
                    let klen = single_sig_len(inner)?;
                    let ksig = &inner[..klen];
                    let vsig = &inner[klen..];
                    if vsig.is_empty() || single_sig_len(vsig)? != vsig.len() {
                        return Err(DbusError::Protocol("invalid D-Bus dict value signature".into()));
                    }
                    let mut entries = Vec::new();
                    while self.pos < end_pos {
                        self.align(8)?;
                        let (k, _) = self.read_one(ksig, depth + 1)?;
                        let (v, _) = self.read_one(vsig, depth + 1)?;
                        entries.push((k, v));
                    }
                    if self.pos != end_pos {
                        return Err(DbusError::Protocol("D-Bus dict entry overran array".into()));
                    }
                    Ok((
                        Value::Dict(ksig.to_string(), vsig.to_string(), entries),
                        1 + elem_len,
                    ))
                } else {
                    let mut items = Vec::new();
                    while self.pos < end_pos {
                        let (v, _) = self.read_one(elem_sig, depth + 1)?;
                        items.push(v);
                    }
                    if self.pos != end_pos {
                        return Err(DbusError::Protocol("D-Bus array element overran array".into()));
                    }
                    Ok((Value::Array(elem_sig.to_string(), items), 1 + elem_len))
                }
            }
            other => Err(DbusError::Protocol(format!(
                "unsupported D-Bus signature byte '{}'",
                other as char
            ))),
        }
    }
}

fn find_matching(sig: &str, open: u8, close: u8) -> Result<usize, DbusError> {
    let mut depth = 0usize;
    for (i, &b) in sig.as_bytes().iter().enumerate() {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Ok(i);
            }
        }
    }
    Err(DbusError::Protocol("unbalanced D-Bus signature".into()))
}

fn single_sig_len(sig: &str) -> Result<usize, DbusError> {
    match sig.as_bytes().first().copied() {
        Some(b'(') => Ok(find_matching(sig, b'(', b')')? + 1),
        Some(b'{') => Ok(find_matching(sig, b'{', b'}')? + 1),
        Some(b'a') => Ok(1 + single_sig_len(&sig[1..])?),
        Some(_) => Ok(1),
        None => Err(DbusError::Protocol("empty D-Bus signature".into())),
    }
}

#[derive(Clone, Debug)]
pub struct Message {
    pub msg_type: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
}

#[cfg(unix)]
pub struct Connection {
    stream: std::os::unix::net::UnixStream,
    serial: AtomicU32,
    pending_incoming: std::collections::VecDeque<Message>,
    pub unique_name: String,
}

#[cfg(unix)]
impl std::os::fd::AsFd for Connection {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

#[cfg(unix)]
impl Connection {
    pub fn session() -> Result<Self, DbusError> {
        let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| DbusError::Protocol("DBUS_SESSION_BUS_ADDRESS not set".into()))?;
        Self::connect_address(&addr)
    }

    pub fn connect_address(addr: &str) -> Result<Self, DbusError> {
        Self::connect(addr, None, false)
    }

    /// Gives up when the other side takes longer than this for an answer, now and later on.
    pub fn connect_within(addr: &str, timeout: std::time::Duration) -> Result<Self, DbusError> {
        Self::connect(addr, Some(timeout), false)
    }

    fn connect(addr: &str, timeout: Option<std::time::Duration>, negotiate_fds: bool) -> Result<Self, DbusError> {
        let stream = connect_unix_address(addr)?;
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let mut conn = Self {
            stream,
            serial: AtomicU32::new(1),
            pending_incoming: std::collections::VecDeque::new(),
            unique_name: String::new(),
        };
        conn.sasl_auth(negotiate_fds)?;
        let reply = conn.call_method(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            &[],
        )?;
        if let Some(Value::String(name)) = reply.first() {
            conn.unique_name = name.clone();
        }
        Ok(conn)
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> Result<(), DbusError> {
        self.stream.set_read_timeout(timeout).map_err(DbusError::Io)
    }

    pub fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> Result<(), DbusError> {
        self.stream.set_write_timeout(timeout).map_err(DbusError::Io)
    }

    pub fn next_serial(&self) -> u32 {
        self.serial.fetch_add(1, Ordering::Relaxed)
    }

    pub fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), DbusError> {
        self.stream.write_all(bytes)?;
        self.stream.flush()?;
        Ok(())
    }

    /// Drop what arrived beside the replies that were waited for. A connection that is kept needs
    /// this, or it collects them.
    pub fn forget_signals(&mut self) {
        self.pending_incoming.clear();
    }

    pub fn read_next(&mut self) -> Result<Message, DbusError> {
        if let Some(msg) = self.pending_incoming.pop_front() {
            return Ok(msg);
        }
        read_message(&mut self.stream)
    }

    pub fn emit_signal(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Result<(), DbusError> {
        let serial = self.next_serial();
        let bytes = encode_signal(serial, path, interface, member, args);
        self.send_bytes(&bytes)
    }

    pub fn reply_method(
        &mut self,
        dest: Option<&str>,
        reply_serial: u32,
        args: &[Value],
    ) -> Result<(), DbusError> {
        let serial = self.next_serial();
        let bytes = encode_method_reply(serial, dest, reply_serial, args);
        self.send_bytes(&bytes)
    }

    pub fn reply_error(
        &mut self,
        dest: Option<&str>,
        reply_serial: u32,
        error_name: &str,
        message: &str,
    ) -> Result<(), DbusError> {
        let serial = self.next_serial();
        let bytes = encode_error_reply(serial, dest, reply_serial, error_name, message);
        self.send_bytes(&bytes)
    }

    pub fn call_method_noreply(
        &mut self,
        dest: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Result<u32, DbusError> {
        let serial = self.next_serial();
        let bytes = encode_method_call(serial, dest, path, interface, member, args);
        self.send_bytes(&bytes)?;
        Ok(serial)
    }

    fn sasl_auth(&mut self, negotiate_fds: bool) -> Result<(), DbusError> {
        let uid = unsafe { libc::getuid() };
        let uid_str = uid.to_string();
        let uid_hex = crate::hex::encode(uid_str.as_bytes());
        self.stream.write_all(b"\0")?;
        let auth_cmd = format!("AUTH EXTERNAL {uid_hex}\r\n");
        self.stream.write_all(auth_cmd.as_bytes())?;
        self.stream.flush()?;

        let line = read_crlf_line(&mut self.stream)?;
        if !line.starts_with("OK ") {
            return Err(DbusError::Protocol(format!("D-Bus SASL rejected: {line}")));
        }
        if negotiate_fds {
            self.stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
            let response = read_crlf_line(&mut self.stream)?;
            // A broker without descriptor passing can still carry ordinary calls.
            if response != "AGREE_UNIX_FD" && !response.starts_with("ERROR") {
                return Err(DbusError::Protocol("invalid FD negotiation response".into()));
            }
        }
        self.stream.write_all(b"BEGIN\r\n")?;
        self.stream.flush()?;
        Ok(())
    }

    pub fn call_method(
        &mut self,
        dest: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Result<Vec<Value>, DbusError> {
        let serial = self.next_serial();
        let msg_bytes = encode_method_call(serial, dest, path, interface, member, args);
        self.stream.write_all(&msg_bytes)?;
        self.stream.flush()?;

        loop {
            let msg = read_message(&mut self.stream)?;
            if msg.reply_serial == Some(serial) {
                if msg.msg_type == 3 {
                    let ename = msg.error_name.unwrap_or_else(|| "org.freedesktop.DBus.Error.Failed".into());
                    let detail = match msg.body.first() {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    return Err(DbusError::Remote {
                        name: ename,
                        message: detail,
                    });
                }
                if msg.msg_type == 2 {
                    return Ok(msg.body);
                }
            } else {
                self.pending_incoming.push_back(msg);
            }
        }
    }
}

#[cfg(not(unix))]
pub struct Connection;

#[cfg(not(unix))]
impl Connection {
    pub fn session() -> Result<Self, DbusError> {
        Err(DbusError::Unsupported("D-Bus Unix socket requires Unix"))
    }
}

pub fn encode_method_call(
    serial: u32,
    dest: &str,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> Vec<u8> {
    let mut body_buf = Vec::new();
    let mut sig = String::new();
    for a in args {
        sig.push_str(&a.signature());
        marshal_value(&mut body_buf, a);
    }

    let mut hdr_fields = vec![
        Value::Struct(vec![
            Value::Byte(1), // PATH
            Value::Variant(Box::new(Value::ObjectPath(path.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(2), // INTERFACE
            Value::Variant(Box::new(Value::String(interface.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(3), // MEMBER
            Value::Variant(Box::new(Value::String(member.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(6), // DESTINATION
            Value::Variant(Box::new(Value::String(dest.to_string()))),
        ]),
    ];
    if !sig.is_empty() {
        hdr_fields.push(Value::Struct(vec![
            Value::Byte(8), // SIGNATURE
            Value::Variant(Box::new(Value::Signature(sig))),
        ]));
    }

    let mut msg = Vec::with_capacity(64 + body_buf.len());
    msg.push(b'l'); // little-endian
    msg.push(1); // METHOD_CALL
    msg.push(0); // flags
    msg.push(1); // protocol version 1
    msg.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    // Marshal header array directly at wire offset 12 (aligned to 4 for u32 length, then 8 for elements at offset 16).
    marshal_value(&mut msg, &Value::Array("(yv)".into(), hdr_fields));
    pad_to(&mut msg, 8);
    msg.extend_from_slice(&body_buf);
    msg
}

pub fn encode_method_reply(
    serial: u32,
    dest: Option<&str>,
    reply_serial: u32,
    args: &[Value],
) -> Vec<u8> {
    let mut body_buf = Vec::new();
    let mut sig = String::new();
    for a in args {
        sig.push_str(&a.signature());
        marshal_value(&mut body_buf, a);
    }
    let mut hdr_fields = vec![Value::Struct(vec![
        Value::Byte(5), // REPLY_SERIAL
        Value::Variant(Box::new(Value::Uint32(reply_serial))),
    ])];
    if let Some(d) = dest {
        hdr_fields.push(Value::Struct(vec![
            Value::Byte(6), // DESTINATION
            Value::Variant(Box::new(Value::String(d.to_string()))),
        ]));
    }
    if !sig.is_empty() {
        hdr_fields.push(Value::Struct(vec![
            Value::Byte(8), // SIGNATURE
            Value::Variant(Box::new(Value::Signature(sig))),
        ]));
    }
    let mut msg = Vec::with_capacity(64 + body_buf.len());
    msg.push(b'l');
    msg.push(2); // METHOD_RETURN
    msg.push(0);
    msg.push(1);
    msg.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    marshal_value(&mut msg, &Value::Array("(yv)".into(), hdr_fields));
    pad_to(&mut msg, 8);
    msg.extend_from_slice(&body_buf);
    msg
}

pub fn encode_error_reply(
    serial: u32,
    dest: Option<&str>,
    reply_serial: u32,
    error_name: &str,
    message: &str,
) -> Vec<u8> {
    let mut body_buf = Vec::new();
    marshal_value(&mut body_buf, &Value::String(message.to_string()));
    let mut hdr_fields = vec![
        Value::Struct(vec![
            Value::Byte(4), // ERROR_NAME
            Value::Variant(Box::new(Value::String(error_name.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(5), // REPLY_SERIAL
            Value::Variant(Box::new(Value::Uint32(reply_serial))),
        ]),
        Value::Struct(vec![
            Value::Byte(8), // SIGNATURE
            Value::Variant(Box::new(Value::Signature("s".to_string()))),
        ]),
    ];
    if let Some(d) = dest {
        hdr_fields.push(Value::Struct(vec![
            Value::Byte(6), // DESTINATION
            Value::Variant(Box::new(Value::String(d.to_string()))),
        ]));
    }
    let mut msg = Vec::with_capacity(64 + body_buf.len());
    msg.push(b'l');
    msg.push(3); // ERROR
    msg.push(0);
    msg.push(1);
    msg.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    marshal_value(&mut msg, &Value::Array("(yv)".into(), hdr_fields));
    pad_to(&mut msg, 8);
    msg.extend_from_slice(&body_buf);
    msg
}

pub fn encode_signal(
    serial: u32,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> Vec<u8> {
    let mut body_buf = Vec::new();
    let mut sig = String::new();
    for a in args {
        sig.push_str(&a.signature());
        marshal_value(&mut body_buf, a);
    }
    let mut hdr_fields = vec![
        Value::Struct(vec![
            Value::Byte(1), // PATH
            Value::Variant(Box::new(Value::ObjectPath(path.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(2), // INTERFACE
            Value::Variant(Box::new(Value::String(interface.to_string()))),
        ]),
        Value::Struct(vec![
            Value::Byte(3), // MEMBER
            Value::Variant(Box::new(Value::String(member.to_string()))),
        ]),
    ];
    if !sig.is_empty() {
        hdr_fields.push(Value::Struct(vec![
            Value::Byte(8), // SIGNATURE
            Value::Variant(Box::new(Value::Signature(sig))),
        ]));
    }
    let mut msg = Vec::with_capacity(64 + body_buf.len());
    msg.push(b'l');
    msg.push(4); // SIGNAL
    msg.push(0);
    msg.push(1);
    msg.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    marshal_value(&mut msg, &Value::Array("(yv)".into(), hdr_fields));
    pad_to(&mut msg, 8);
    msg.extend_from_slice(&body_buf);
    msg
}

pub fn read_message<R: Read>(r: &mut R) -> Result<Message, DbusError> {
    read_wire_message(r, false).map(|(message, _)| message)
}

fn read_wire_message<R: Read>(r: &mut R, allow_fd: bool) -> Result<(Message, bool), DbusError> {
    let mut fixed = [0u8; 16];
    r.read_exact(&mut fixed)?;
    let le = match fixed[0] {
        b'l' => true,
        b'B' => false,
        _ => return Err(DbusError::Protocol("invalid D-Bus endianness byte".into())),
    };
    let msg_type = fixed[1];
    let flags = fixed[2];
    let r_u32 = |b: &[u8]| -> u32 {
        if le {
            u32::from_le_bytes(b.try_into().unwrap())
        } else {
            u32::from_be_bytes(b.try_into().unwrap())
        }
    };
    let body_len = r_u32(&fixed[4..8]) as usize;
    let serial = r_u32(&fixed[8..12]);
    let arr_len = r_u32(&fixed[12..16]) as usize;
    if arr_len > 1024 * 1024 || body_len > 16 * 1024 * 1024 {
        return Err(DbusError::Protocol("D-Bus message exceeds size limit".into()));
    }

    let padded_hdr = align_up(16 + arr_len, 8) - 16;
    let mut hdr_bytes = vec![0u8; padded_hdr];
    r.read_exact(&mut hdr_bytes)?;
    let mut body_bytes = vec![0u8; body_len];
    if body_len > 0 {
        r.read_exact(&mut body_bytes)?;
    }

    // Parse header array `(yv)` starting at wire offset 12 so 8-byte struct alignment matches wire layout.
    let mut full_arr = Vec::with_capacity(16 + arr_len);
    full_arr.extend_from_slice(&fixed[0..16]);
    full_arr.extend_from_slice(&hdr_bytes[..arr_len]);
    let mut wr = WireReader::new(&full_arr, le);
    wr.pos = 12;
    let parsed_hdr = wr.read_values("a(yv)")?;

    let mut fields: BTreeMap<u8, Value> = BTreeMap::new();
    if let Some(Value::Array(_, items)) = parsed_hdr.into_iter().next() {
        for item in items {
            if let Value::Struct(mut pair) = item {
                if pair.len() == 2 {
                    let v = pair.pop().unwrap();
                    let k = pair.pop().unwrap();
                    if let (Value::Byte(code), Value::Variant(inner)) = (k, v) {
                        fields.insert(code, *inner);
                    }
                }
            }
        }
    }

    let get_str = |k: u8| -> Option<String> {
        match fields.get(&k) {
            Some(Value::String(s) | Value::ObjectPath(s) | Value::Signature(s)) => Some(s.clone()),
            _ => None,
        }
    };
    let reply_serial = match fields.get(&5) {
        Some(Value::Uint32(v)) => Some(*v),
        _ => None,
    };
    let body_sig = get_str(8).unwrap_or_default();
    // The only descriptor-bearing reply supported here is a single handle
    // referencing entry zero of a single-element SCM_RIGHTS array.
    let descriptor = allow_fd && body_sig == "h" && body_bytes == [0; 4]
        && matches!(fields.get(&9), Some(Value::Uint32(1)));
    let body = if descriptor || body_sig.is_empty() || body_bytes.is_empty() {
        Vec::new()
    } else {
        WireReader::new(&body_bytes, le).read_values(&body_sig)?
    };

    Ok((Message {
        msg_type,
        flags,
        serial,
        path: get_str(1),
        interface: get_str(2),
        member: get_str(3),
        error_name: get_str(4),
        reply_serial,
        destination: get_str(6),
        sender: get_str(7),
        body,
    }, descriptor))
}

#[cfg(unix)]
fn read_crlf_line<R: Read>(r: &mut R) -> Result<String, DbusError> {
    let mut buf = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        r.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            buf.push(byte[0]);
        }
        if buf.len() > 4096 {
            return Err(DbusError::Protocol("SASL line too long".into()));
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(unix)]
fn connect_unix_address(addr: &str) -> Result<std::os::unix::net::UnixStream, DbusError> {
    for part in addr.split(';') {
        if let Some(rest) = part.strip_prefix("unix:") {
            for kv in rest.split(',') {
                if let Some(path) = kv.strip_prefix("path=") {
                    let decoded = unescape_dbus_addr(path);
                    return std::os::unix::net::UnixStream::connect(decoded).map_err(DbusError::Io);
                }
                if let Some(abs) = kv.strip_prefix("abstract=") {
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    {
                        #[cfg(target_os = "android")]
                        use std::os::android::net::SocketAddrExt;
                        #[cfg(target_os = "linux")]
                        use std::os::linux::net::SocketAddrExt;
                        use std::os::unix::net::SocketAddr;
                        let decoded = unescape_dbus_addr(abs);
                        let sa = SocketAddr::from_abstract_name(decoded.as_bytes())
                            .map_err(DbusError::Io)?;
                        return std::os::unix::net::UnixStream::connect_addr(&sa)
                            .map_err(DbusError::Io);
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "android")))]
                    {
                        let _ = abs;
                    }
                }
            }
        }
    }
    Err(DbusError::Protocol(format!(
        "unsupported D-Bus address: {addr}"
    )))
}

#[cfg(unix)]
fn unescape_dbus_addr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val as char);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_dbus_method_call_with_dict_and_variants() {
        let args = vec![
            Value::String("automater".into()),
            Value::Uint32(0),
            Value::Array("s".into(), vec![Value::String("action".into())]),
            Value::Dict(
                "s".into(),
                "v".into(),
                vec![(
                    Value::String("urgency".into()),
                    Value::Variant(Box::new(Value::Byte(1))),
                )],
            ),
        ];
        let wire = encode_method_call(
            7,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "Notify",
            &args,
        );
        let msg = read_message(&mut wire.as_slice()).unwrap();
        assert_eq!(msg.serial, 7);
        assert_eq!(msg.member.as_deref(), Some("Notify"));
        assert_eq!(msg.destination.as_deref(), Some("org.freedesktop.Notifications"));
        assert_eq!(msg.body, args);
    }

    #[cfg(unix)]
    #[test]
    fn connects_over_unix_socket_mock_dbus_broker() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("automater-dbus-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("bus");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut nul = [0u8; 1];
            conn.read_exact(&mut nul).unwrap();
            let auth = read_crlf_line(&mut conn).unwrap();
            assert!(auth.starts_with("AUTH EXTERNAL "));
            conn.write_all(b"OK 123456\r\n").unwrap();
            let begin = read_crlf_line(&mut conn).unwrap();
            assert_eq!(begin, "BEGIN");

            // Handle Hello()
            let hello = read_message(&mut conn).unwrap();
            assert_eq!(hello.member.as_deref(), Some("Hello"));
            let reply = encode_method_reply(hello.serial, &[Value::String(":1.42".into())]);
            conn.write_all(&reply).unwrap();
        });

        let addr = format!("unix:path={}", sock_path.display());
        let client = Connection::connect_address(&addr).unwrap();
        assert_eq!(client.unique_name, ":1.42");
        srv.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn gives_up_when_the_other_side_says_nothing() {
        use std::{
            os::unix::net::UnixListener,
            time::{Duration, Instant},
        };
        let path = std::env::temp_dir().join(format!("automater-dbus-silent-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _silent = UnixListener::bind(&path).unwrap();
        let started = Instant::now();
        let address = format!("unix:path={}", path.display());
        assert!(Connection::connect_within(&address, Duration::from_millis(50)).is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    fn encode_method_reply(reply_serial: u32, body: &[Value]) -> Vec<u8> {
        let mut body_buf = Vec::new();
        let mut sig = String::new();
        for a in body {
            sig.push_str(&a.signature());
            marshal_value(&mut body_buf, a);
        }
        let mut hdr_fields = vec![Value::Struct(vec![
            Value::Byte(5),
            Value::Variant(Box::new(Value::Uint32(reply_serial))),
        ])];
        if !sig.is_empty() {
            hdr_fields.push(Value::Struct(vec![
                Value::Byte(8),
                Value::Variant(Box::new(Value::Signature(sig))),
            ]));
        }
        let mut msg = Vec::new();
        msg.push(b'l');
        msg.push(2); // METHOD_RETURN
        msg.push(0);
        msg.push(1);
        msg.extend_from_slice(&(body_buf.len() as u32).to_le_bytes());
        msg.extend_from_slice(&1u32.to_le_bytes());
        marshal_value(&mut msg, &Value::Array("(yv)".into(), hdr_fields));
        pad_to(&mut msg, 8);
        msg.extend_from_slice(&body_buf);
        msg
    }

    #[test]
    fn wire_reader_rejects_empty_sig_deep_nesting_and_missing_nul() {
        // 1. Empty variant signature `""` (len=0, nul=0) must return Err, never panic
        let empty_var = [0u8, 0];
        let mut r = WireReader::new(&empty_var, true);
        assert!(r.read_values("v").is_err());

        // 2. Deep variant nesting > MAX_DBUS_DEPTH (70 nested variants) rejected cleanly
        let mut deep_var = Vec::new();
        for _ in 0..70 {
            deep_var.extend_from_slice(&[1, b'v', 0]);
        }
        deep_var.push(7);
        let mut r2 = WireReader::new(&deep_var, true);
        assert!(r2.read_values("v").is_err());

        // 3. String missing trailing NUL rejected cleanly (not reading past end / accepting junk)
        let bad_str = [3u8, 0, 0, 0, b'a', b'b', b'c'];
        let mut r3 = WireReader::new(&bad_str, true);
        assert!(r3.read_values("s").is_err());

        let non_nul_str = [3u8, 0, 0, 0, b'a', b'b', b'c', b'X'];
        let mut r4 = WireReader::new(&non_nul_str, true);
        assert!(r4.read_values("s").is_err());
    }
}
