//! Zero-dependency RFC 6455 WebSocket handshake, framing, and sync client/server
//! implementation built strictly on `std` + `automater_std::base64` + `automater_std::url`.
//!
//! TLS wrapping (e.g. `rustls::StreamOwned` or `tokio_rustls::client::TlsStream`)
//! is supplied by the caller so TLS/crypto stays strictly in the Tier-4 boundary.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::base64;
use crate::url::Url;

/// RFC 6455 Section 1.3 WebSocket handshake GUID.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Default maximum payload length per message/frame (64 MiB).
pub const DEFAULT_MAX_PAYLOAD: usize = 64 * 1024 * 1024;

/// Maximum HTTP handshake header block size (64 KiB).
pub const MAX_HANDSHAKE_BYTES: usize = 64 * 1024;

/// Normal closure status code (RFC 6455 Section 7.4.1).
pub const CLOSE_NORMAL: u16 = 1000;

/// Protocol error closure status code (RFC 6455 Section 7.4.1).
pub const CLOSE_PROTOCOL_ERROR: u16 = 1002;

/// RFC 6455 endpoint role used to enforce frame masking rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsRole {
    Client,
    Server,
}

/// Errors returned by WebSocket handshake, framing, and I/O operations.
#[derive(Debug)]
pub enum WsError {
    Io(io::Error),
    InvalidUrl(String),
    HttpStatus { status: u16, status_line: String },
    Handshake(String),
    Protocol(String),
    Utf8(std::string::FromUtf8Error),
    Closed,
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "websocket I/O error: {err}"),
            Self::InvalidUrl(msg) => write!(f, "invalid websocket URL: {msg}"),
            Self::HttpStatus { status, status_line } => {
                write!(f, "HTTP error: {status} ({status_line})")
            }
            Self::Handshake(msg) => write!(f, "websocket handshake error: {msg}"),
            Self::Protocol(msg) => write!(f, "websocket protocol error: {msg}"),
            Self::Utf8(err) => write!(f, "websocket invalid UTF-8: {err}"),
            Self::Closed => write!(f, "websocket connection closed"),
        }
    }
}

impl std::error::Error for WsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Utf8(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for WsError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<std::string::FromUtf8Error> for WsError {
    fn from(err: std::string::FromUtf8Error) -> Self {
        Self::Utf8(err)
    }
}

/// Parsed `ws://` or `wss://` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub path_and_query: String,
}

/// Parses a `ws://` or `wss://` URL into host, port, Host header, and request target.
pub fn parse_ws_url(input: &str) -> Result<WsUrl, WsError> {
    let parsed = Url::parse(input).map_err(|e| WsError::InvalidUrl(e.to_string()))?;
    let tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => {
            return Err(WsError::InvalidUrl(format!(
                "unsupported scheme `{other}` (expected ws or wss)"
            )));
        }
    };
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| WsError::InvalidUrl("missing host".to_string()))?
        .to_string();
    let default_port = if tls { 443 } else { 80 };
    let port = parsed.port().unwrap_or(default_port);
    let host_header = if port == default_port {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let path = if parsed.path().is_empty() {
        "/".to_string()
    } else {
        crate::url::percent_encode_request_target(parsed.path())
    };
    let path_and_query = match parsed.query() {
        Some(q) if !q.is_empty() => {
            format!("{path}?{}", crate::url::percent_encode_request_target(q))
        }
        _ => path,
    };
    Ok(WsUrl {
        tls,
        host,
        port,
        host_header,
        path_and_query,
    })
}

/// RFC 3174 SHA-1, used strictly for the RFC 6455 Section 1.3 `Sec-WebSocket-Accept`
/// handshake derivation (not for cryptographic security).
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Computes `Sec-WebSocket-Accept` from `Sec-WebSocket-Key` per RFC 6455 Section 1.3.
pub fn compute_accept_key(ws_key: &str) -> String {
    let mut input = Vec::with_capacity(ws_key.len() + WS_GUID.len());
    input.extend_from_slice(ws_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1_digest(&input);
    base64::encode_standard(&digest)
}

/// Generates unpredictable non-cryptographic nonce/mask bytes using `std` OS-seeded
/// `RandomState` mixed with timestamp + monotonic counter.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut out = [0u8; N];
    let mut offset = 0;
    while offset < N {
        let mut h = RandomState::new().build_hasher();
        let ctr = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        h.write_u64(ctr);
        h.write_u64(nanos);
        let block = h.finish().to_ne_bytes();
        let take = (N - offset).min(block.len());
        out[offset..offset + take].copy_from_slice(&block[..take]);
        offset += take;
    }
    out
}

/// Generates a base64-encoded 16-byte `Sec-WebSocket-Key`.
pub fn generate_ws_key() -> String {
    let raw = random_bytes::<16>();
    base64::encode_standard(&raw)
}

fn validate_ws_header_name(name: &str) -> Result<(), WsError> {
    if name.is_empty() {
        return Err(WsError::Handshake("empty HTTP header name".to_string()));
    }
    if name.bytes().any(|b| b <= 0x20 || b >= 0x7F || b == b':') {
        return Err(WsError::Handshake(format!(
            "invalid HTTP header name `{name}`: contains CR/LF/control/whitespace/colon/non-ASCII"
        )));
    }
    Ok(())
}

fn validate_ws_header_value(value: &str, label: &str) -> Result<(), WsError> {
    if value
        .bytes()
        .any(|b| (b < 0x20 && b != b'\t') || b == 0x7F)
    {
        return Err(WsError::Handshake(format!(
            "invalid {label}: contains CR/LF/NUL/control character"
        )));
    }
    Ok(())
}

/// Builds an HTTP/1.1 WebSocket client upgrade request, validating header names/values
/// against CRLF/control-character injection and percent-encoding the request target.
pub fn try_build_client_handshake(
    host_header: &str,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
    ws_key: &str,
) -> Result<Vec<u8>, WsError> {
    if host_header.is_empty()
        || host_header
            .bytes()
            .any(|b| b <= 0x20 || b >= 0x7F)
    {
        return Err(WsError::Handshake(
            "invalid Host header: empty or contains whitespace/control/non-ASCII".to_string(),
        ));
    }
    if ws_key.is_empty() || ws_key.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
        return Err(WsError::Handshake(
            "invalid Sec-WebSocket-Key: empty or contains whitespace/control/non-ASCII".to_string(),
        ));
    }
    for (name, value) in extra_headers {
        validate_ws_header_name(name)?;
        validate_ws_header_value(value, "header value")?;
        if name.eq_ignore_ascii_case("sec-websocket-extensions") && !value.trim().is_empty() {
            return Err(WsError::Handshake(
                "WebSocket extensions (`Sec-WebSocket-Extensions`) are not supported".to_string(),
            ));
        }
    }

    let safe_target = if path_and_query.is_empty() {
        "/".to_string()
    } else {
        crate::url::percent_encode_request_target(path_and_query)
    };

    let mut req = format!(
        "GET {safe_target} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {ws_key}\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    for (name, value) in extra_headers {
        req.push_str(name);
        req.push_str(": ");
        req.push_str(value);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    Ok(req.into_bytes())
}

/// Builds an HTTP/1.1 WebSocket client upgrade request.
///
/// Panics if `host_header`, `ws_key`, or any header in `extra_headers` contains
/// CR/LF/NUL/control characters; prefer [`try_build_client_handshake`] for fallible handling.
pub fn build_client_handshake(
    host_header: &str,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
    ws_key: &str,
) -> Vec<u8> {
    try_build_client_handshake(host_header, path_and_query, extra_headers, ws_key)
        .expect("invalid WebSocket client handshake headers")
}

/// Finds the end of the HTTP header block (`\r\n\r\n`), returning the byte index
/// immediately after the delimiter.
pub fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Parsed HTTP headers returned from a handshake.
#[derive(Debug, Clone)]
pub struct HandshakeResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

/// Validates an HTTP/1.1 101 Switching Protocols response against `expected_ws_key`,
/// assuming no subprotocols or extensions were requested.
pub fn parse_server_handshake(
    raw_headers: &[u8],
    expected_ws_key: &str,
) -> Result<HandshakeResponse, WsError> {
    parse_server_handshake_with_negotiation(raw_headers, expected_ws_key, &[], &[])
}

/// Validates an HTTP/1.1 101 Switching Protocols response against `expected_ws_key`
/// and optional client-requested `Sec-WebSocket-Protocol` / `Sec-WebSocket-Extensions` tokens.
pub fn parse_server_handshake_with_negotiation(
    raw_headers: &[u8],
    expected_ws_key: &str,
    requested_protocols: &[&str],
    requested_extensions: &[&str],
) -> Result<HandshakeResponse, WsError> {
    let text = std::str::from_utf8(raw_headers)
        .map_err(|_| WsError::Handshake("non-UTF-8 handshake response".to_string()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| WsError::Handshake("empty handshake response".to_string()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| WsError::Handshake(format!("malformed status line: {status_line}")))?;
    if version != "HTTP/1.1" {
        return Err(WsError::Handshake(format!(
            "unexpected HTTP version (expected HTTP/1.1): {status_line}"
        )));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| WsError::Handshake(format!("malformed status code: {status_line}")))?;
    if status != 101 {
        return Err(WsError::HttpStatus {
            status,
            status_line: status_line.to_string(),
        });
    }

    let mut headers = Vec::new();
    let mut has_upgrade = false;
    let mut has_connection = false;
    let mut accept_value: Option<String> = None;
    let mut protocol_value: Option<String> = None;

    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name_trimmed = name.trim();
        let value_trimmed = value.trim();
        if name_trimmed.eq_ignore_ascii_case("upgrade")
            && value_trimmed.eq_ignore_ascii_case("websocket")
        {
            has_upgrade = true;
        } else if name_trimmed.eq_ignore_ascii_case("connection")
            && value_trimmed
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
        {
            has_connection = true;
        } else if name_trimmed.eq_ignore_ascii_case("sec-websocket-accept") {
            if accept_value.is_some() {
                return Err(WsError::Handshake(
                    "duplicate `Sec-WebSocket-Accept` header".to_string(),
                ));
            }
            accept_value = Some(value_trimmed.to_string());
        } else if name_trimmed.eq_ignore_ascii_case("sec-websocket-extensions") {
            let _ = requested_extensions;
            if !value_trimmed.is_empty() {
                return Err(WsError::Handshake(format!(
                    "unsupported `Sec-WebSocket-Extensions` `{value_trimmed}` (extensions are not supported)"
                )));
            }
        } else if name_trimmed.eq_ignore_ascii_case("sec-websocket-protocol") {
            if protocol_value.is_some() {
                return Err(WsError::Handshake(
                    "duplicate `Sec-WebSocket-Protocol` header".to_string(),
                ));
            }
            if value_trimmed.is_empty()
                || value_trimmed.contains(',')
                || !requested_protocols.iter().any(|r| *r == value_trimmed)
            {
                return Err(WsError::Handshake(format!(
                    "unexpected `Sec-WebSocket-Protocol` `{value_trimmed}` (not requested)"
                )));
            }
            protocol_value = Some(value_trimmed.to_string());
        }
        headers.push((name_trimmed.to_string(), value_trimmed.to_string()));
    }

    if !has_upgrade {
        return Err(WsError::Handshake(
            "missing `Upgrade: websocket` header".to_string(),
        ));
    }
    if !has_connection {
        return Err(WsError::Handshake(
            "missing `Connection: Upgrade` header".to_string(),
        ));
    }
    let expected_accept = compute_accept_key(expected_ws_key);
    match accept_value.as_deref() {
        Some(actual) if actual == expected_accept => Ok(HandshakeResponse { status, headers }),
        Some(actual) => Err(WsError::Handshake(format!(
            "Sec-WebSocket-Accept mismatch: expected `{expected_accept}`, got `{actual}`"
        ))),
        None => Err(WsError::Handshake(
            "missing `Sec-WebSocket-Accept` header".to_string(),
        )),
    }
}

/// Parses a client HTTP upgrade request and builds a 101 Switching Protocols response.
///
/// Validates RFC 6455 Section 4.2.1 requirements:
/// - `GET` method
/// - `Upgrade: websocket` (case-insensitive)
/// - `Connection` containing the `upgrade` token (case-insensitive)
/// - `Sec-WebSocket-Version: 13`
/// - `Sec-WebSocket-Key` containing a valid base64-encoded 16-byte nonce
pub fn parse_client_handshake_and_build_response(raw_headers: &[u8]) -> Result<Vec<u8>, WsError> {
    let text = std::str::from_utf8(raw_headers)
        .map_err(|_| WsError::Handshake("non-UTF-8 client handshake".to_string()))?;
    let mut lines = text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| WsError::Handshake("empty client handshake".to_string()))?;
    if !request_line.starts_with("GET ") {
        return Err(WsError::Handshake(format!(
            "expected GET request, got `{request_line}`"
        )));
    }
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts.next().unwrap_or("");
    let target = req_parts.next().unwrap_or("");
    let version = req_parts.next().unwrap_or("");
    if method != "GET" || target.is_empty() || version != "HTTP/1.1" || req_parts.next().is_some() {
        return Err(WsError::Handshake(format!(
            "malformed HTTP/1.1 request line `{request_line}`"
        )));
    }

    let mut has_upgrade = false;
    let mut has_connection = false;
    let mut host: Option<&str> = None;
    let mut ws_version: Option<&str> = None;
    let mut ws_key: Option<&str> = None;

    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name_trimmed = name.trim();
            let value_trimmed = value.trim();
            if name_trimmed.eq_ignore_ascii_case("host") {
                if host.is_some() {
                    return Err(WsError::Handshake("duplicate `Host` header".to_string()));
                }
                host = Some(value_trimmed);
            } else if name_trimmed.eq_ignore_ascii_case("upgrade")
                && value_trimmed
                    .split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("websocket"))
            {
                has_upgrade = true;
            } else if name_trimmed.eq_ignore_ascii_case("connection")
                && value_trimmed
                    .split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
            {
                has_connection = true;
            } else if name_trimmed.eq_ignore_ascii_case("sec-websocket-version") {
                if ws_version.is_some() {
                    return Err(WsError::Handshake(
                        "duplicate `Sec-WebSocket-Version` header".to_string(),
                    ));
                }
                ws_version = Some(value_trimmed);
            } else if name_trimmed.eq_ignore_ascii_case("sec-websocket-key") {
                if ws_key.is_some() {
                    return Err(WsError::Handshake(
                        "duplicate `Sec-WebSocket-Key` header".to_string(),
                    ));
                }
                ws_key = Some(value_trimmed);
            }
        }
    }

    if host.filter(|h| !h.is_empty()).is_none() {
        return Err(WsError::Handshake("missing or empty `Host` header".to_string()));
    }

    if !has_upgrade {
        return Err(WsError::Handshake(
            "missing or invalid `Upgrade: websocket` header".to_string(),
        ));
    }
    if !has_connection {
        return Err(WsError::Handshake(
            "missing or invalid `Connection: Upgrade` header".to_string(),
        ));
    }
    if ws_version != Some("13") {
        return Err(WsError::Handshake(format!(
            "unsupported or missing `Sec-WebSocket-Version` header (expected 13, got {:?})",
            ws_version
        )));
    }
    let key = ws_key
        .filter(|k| !k.is_empty())
        .ok_or_else(|| WsError::Handshake("missing `Sec-WebSocket-Key` header".to_string()))?;
    let decoded_key = base64::decode_standard(key).map_err(|err| {
        WsError::Handshake(format!("invalid base64 in `Sec-WebSocket-Key`: {err}"))
    })?;
    if decoded_key.len() != 16 {
        return Err(WsError::Handshake(format!(
            "invalid `Sec-WebSocket-Key` decoded length: expected 16 bytes, got {}",
            decoded_key.len()
        )));
    }

    let accept = compute_accept_key(key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         \r\n"
    );
    Ok(response.into_bytes())
}

/// RFC 6455 frame opcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpCode {
    Continuation = 0x0,
    Text = 0x1,
    Binary = 0x2,
    Close = 0x8,
    Ping = 0x9,
    Pong = 0xA,
}

impl OpCode {
    fn from_u8(byte: u8) -> Result<Self, WsError> {
        match byte {
            0x0 => Ok(Self::Continuation),
            0x1 => Ok(Self::Text),
            0x2 => Ok(Self::Binary),
            0x8 => Ok(Self::Close),
            0x9 => Ok(Self::Ping),
            0xA => Ok(Self::Pong),
            other => Err(WsError::Protocol(format!("unknown opcode 0x{other:x}"))),
        }
    }

    pub fn is_control(self) -> bool {
        (self as u8) >= 0x8
    }
}

/// A single decoded RFC 6455 wire frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub fin: bool,
    pub opcode: OpCode,
    pub payload: Vec<u8>,
}

/// Close frame payload (RFC 6455 Section 5.5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseFrame {
    pub code: u16,
    pub reason: String,
}

/// High-level WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<CloseFrame>),
}

/// Encodes a single RFC 6455 frame. Pass `Some(random_bytes::<4>())` for client-to-server
/// frames (masking is required by RFC 6455 Section 5.3) and `None` for server-to-client.
pub fn encode_frame(fin: bool, opcode: OpCode, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    let b0 = (if fin { 0x80 } else { 0 }) | (opcode as u8);
    out.push(b0);

    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    let len = payload.len();
    if len <= 125 {
        out.push(mask_bit | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }

    if let Some(m) = mask {
        out.extend_from_slice(&m);
        for (i, &byte) in payload.iter().enumerate() {
            out.push(byte ^ m[i & 3]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    out
}

/// Encodes a Close frame payload.
pub fn encode_close_payload(code: Option<u16>, reason: &str) -> Vec<u8> {
    let Some(code) = code else {
        return Vec::new();
    };
    let mut payload = Vec::with_capacity(2 + reason.len());
    payload.extend_from_slice(&code.to_be_bytes());
    payload.extend_from_slice(reason.as_bytes());
    payload
}

/// Returns `true` if `code` is a valid wire Close status code per RFC 6455 §7.4.1.
///
/// Rejects codes `< 1000`, `>= 5000`, reserved/unassigned codes (`1004`, `1005`, `1006`,
/// `1015`, `1016..=2999`).
pub fn is_valid_close_code(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

/// Decodes a Close frame payload into `Option<CloseFrame>`.
pub fn decode_close_payload(payload: &[u8]) -> Result<Option<CloseFrame>, WsError> {
    if payload.is_empty() {
        return Ok(None);
    }
    if payload.len() == 1 || payload.len() > 125 {
        return Err(WsError::Protocol(
            "close frame payload must be 0 or 2..=125 bytes".to_string(),
        ));
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    if !is_valid_close_code(code) {
        return Err(WsError::Protocol(format!(
            "invalid or reserved WebSocket close code {code} (RFC 6455 §7.4.1)"
        )));
    }
    let reason = String::from_utf8(payload[2..].to_vec())?;
    Ok(Some(CloseFrame { code, reason }))
}

/// Attempts to decode one RFC 6455 frame from `buf` without role-masking enforcement.
///
/// Returns `Ok(None)` if `buf` does not yet hold a complete frame (leaving `buf`
/// untouched). On `Ok(Some(frame))`, the consumed bytes are drained from `buf`.
pub fn decode_frame_from_buf(
    buf: &mut Vec<u8>,
    max_payload: usize,
) -> Result<Option<RawFrame>, WsError> {
    decode_frame_from_buf_inner(buf, max_payload, None)
}

/// Attempts to decode one RFC 6455 frame from `buf`, enforcing RFC 6455 Section 5.1
/// role-based masking rules:
/// - [`WsRole::Server`] rejects unmasked client frames with a protocol error (`1002`).
/// - [`WsRole::Client`] rejects masked server frames with a protocol error (`1002`).
pub fn decode_frame_from_buf_for_role(
    buf: &mut Vec<u8>,
    max_payload: usize,
    role: WsRole,
) -> Result<Option<RawFrame>, WsError> {
    decode_frame_from_buf_inner(buf, max_payload, Some(role))
}

fn decode_frame_from_buf_inner(
    buf: &mut Vec<u8>,
    max_payload: usize,
    role: Option<WsRole>,
) -> Result<Option<RawFrame>, WsError> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let b0 = buf[0];
    let b1 = buf[1];
    if (b0 & 0x70) != 0 {
        return Err(WsError::Protocol(
            "non-zero RSV bits without negotiated extension".to_string(),
        ));
    }
    let fin = (b0 & 0x80) != 0;
    let opcode = OpCode::from_u8(b0 & 0x0F)?;
    let masked = (b1 & 0x80) != 0;
    match role {
        Some(WsRole::Server) if !masked => {
            return Err(WsError::Protocol(
                "client-to-server frame must be masked (RFC 6455 1002)".to_string(),
            ));
        }
        Some(WsRole::Client) if masked => {
            return Err(WsError::Protocol(
                "server-to-client frame must not be masked (RFC 6455 1002)".to_string(),
            ));
        }
        _ => {}
    }
    let len_code = b1 & 0x7F;

    let mut pos = 2usize;
    let payload_len: usize = match len_code {
        0..=125 => len_code as usize,
        126 => {
            if buf.len() < pos + 2 {
                return Ok(None);
            }
            let len = u16::from_be_bytes([buf[pos], buf[pos + 1]]) as usize;
            if len < 126 {
                return Err(WsError::Protocol(format!(
                    "non-minimal 16-bit payload length encoding ({len} < 126)"
                )));
            }
            pos += 2;
            len
        }
        127 => {
            if buf.len() < pos + 8 {
                return Ok(None);
            }
            let raw = u64::from_be_bytes([
                buf[pos],
                buf[pos + 1],
                buf[pos + 2],
                buf[pos + 3],
                buf[pos + 4],
                buf[pos + 5],
                buf[pos + 6],
                buf[pos + 7],
            ]);
            if (raw & (1u64 << 63)) != 0 {
                return Err(WsError::Protocol(
                    "64-bit payload length has most significant bit set".to_string(),
                ));
            }
            if raw < 65536 {
                return Err(WsError::Protocol(format!(
                    "non-minimal 64-bit payload length encoding ({raw} < 65536)"
                )));
            }
            pos += 8;
            usize::try_from(raw)
                .map_err(|_| WsError::Protocol("frame payload length overflows usize".to_string()))?
        }
        _ => unreachable!(),
    };

    if opcode.is_control() && (!fin || payload_len > 125) {
        return Err(WsError::Protocol(
            "control frames must not be fragmented and must be <= 125 bytes".to_string(),
        ));
    }
    if payload_len > max_payload {
        return Err(WsError::Protocol(format!(
            "frame payload length {payload_len} exceeds max {max_payload}"
        )));
    }

    let mask_key = if masked {
        if buf.len() < pos + 4 {
            return Ok(None);
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        Some(m)
    } else {
        None
    };

    let total = pos
        .checked_add(payload_len)
        .ok_or_else(|| WsError::Protocol("frame size overflow".to_string()))?;
    if buf.len() < total {
        return Ok(None);
    }

    let mut payload = buf[pos..total].to_vec();
    buf.drain(..total);
    if let Some(m) = mask_key {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= m[i & 3];
        }
    }
    Ok(Some(RawFrame {
        fin,
        opcode,
        payload,
    }))
}

/// Reassembles fragmented data frames into complete `Message`s while passing
/// interleaved control frames (`Ping`, `Pong`, `Close`) through immediately.
#[derive(Debug, Default)]
pub struct MessageAssembler {
    pending_opcode: Option<OpCode>,
    pending_payload: Vec<u8>,
    max_payload: usize,
}

impl MessageAssembler {
    pub fn new(max_payload: usize) -> Self {
        Self {
            pending_opcode: None,
            pending_payload: Vec::new(),
            max_payload,
        }
    }

    pub fn push_frame(&mut self, frame: RawFrame) -> Result<Option<Message>, WsError> {
        match frame.opcode {
            OpCode::Ping => Ok(Some(Message::Ping(frame.payload))),
            OpCode::Pong => Ok(Some(Message::Pong(frame.payload))),
            OpCode::Close => Ok(Some(Message::Close(decode_close_payload(&frame.payload)?))),
            OpCode::Text | OpCode::Binary => {
                if self.pending_opcode.is_some() {
                    return Err(WsError::Protocol(
                        "received new data frame while fragmented message in progress".to_string(),
                    ));
                }
                if frame.fin {
                    return match frame.opcode {
                        OpCode::Text => Ok(Some(Message::Text(String::from_utf8(frame.payload)?))),
                        OpCode::Binary => Ok(Some(Message::Binary(frame.payload))),
                        _ => unreachable!(),
                    };
                }
                self.pending_opcode = Some(frame.opcode);
                self.pending_payload = frame.payload;
                Ok(None)
            }
            OpCode::Continuation => {
                let Some(op) = self.pending_opcode else {
                    return Err(WsError::Protocol(
                        "unexpected continuation frame without initial data frame".to_string(),
                    ));
                };
                if self.pending_payload.len().saturating_add(frame.payload.len()) > self.max_payload
                {
                    self.pending_opcode = None;
                    self.pending_payload.clear();
                    return Err(WsError::Protocol(format!(
                        "fragmented message exceeds max payload {}",
                        self.max_payload
                    )));
                }
                self.pending_payload.extend_from_slice(&frame.payload);
                if frame.fin {
                    self.pending_opcode = None;
                    let data = std::mem::take(&mut self.pending_payload);
                    match op {
                        OpCode::Text => Ok(Some(Message::Text(String::from_utf8(data)?))),
                        OpCode::Binary => Ok(Some(Message::Binary(data))),
                        _ => unreachable!(),
                    }
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// Synchronous RFC 6455 WebSocket over any `Read + Write` transport
/// (such as `TcpStream` or `rustls::StreamOwned<ClientConnection, TcpStream>`).
pub struct WebSocket<S> {
    stream: S,
    is_client: bool,
    read_buf: Vec<u8>,
    assembler: MessageAssembler,
    max_payload: usize,
}

impl<S: Read + Write> WebSocket<S> {
    /// Performs a client WebSocket handshake over `stream`.
    pub fn client_handshake(
        mut stream: S,
        host_header: &str,
        path_and_query: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<(Self, HandshakeResponse), WsError> {
        let ws_key = generate_ws_key();
        let req = try_build_client_handshake(host_header, path_and_query, extra_headers, &ws_key)?;
        stream.write_all(&req)?;
        stream.flush()?;

        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            if let Some(end) = find_header_end(&buf) {
                break end;
            }
            if buf.len() >= MAX_HANDSHAKE_BYTES {
                return Err(WsError::Handshake("handshake response too large".to_string()));
            }
            let n = stream.read(&mut tmp)?;
            if n == 0 {
                return Err(WsError::Handshake(
                    "EOF while reading handshake response".to_string(),
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let mut req_protocols: Vec<&str> = Vec::new();
        for (name, value) in extra_headers {
            if name.eq_ignore_ascii_case("sec-websocket-protocol") {
                for tok in value.split(',') {
                    let t = tok.trim();
                    if !t.is_empty() {
                        req_protocols.push(t);
                    }
                }
            }
        }

        let response = parse_server_handshake_with_negotiation(
            &buf[..header_end],
            &ws_key,
            &req_protocols,
            &[],
        )?;
        let leftover = buf.split_off(header_end);
        let ws = Self {
            stream,
            is_client: true,
            read_buf: leftover,
            assembler: MessageAssembler::new(DEFAULT_MAX_PAYLOAD),
            max_payload: DEFAULT_MAX_PAYLOAD,
        };
        Ok((ws, response))
    }

    /// Performs a server WebSocket handshake over `stream`.
    pub fn server_handshake(stream: S) -> Result<Self, WsError> {
        Self::server_handshake_hdr(stream, |_| {})
    }

    /// Performs a server WebSocket handshake over `stream`, invoking `inspect_headers`
    /// with the client's parsed HTTP headers before replying.
    pub fn server_handshake_hdr<F: FnOnce(&[(String, String)])>(
        mut stream: S,
        inspect_headers: F,
    ) -> Result<Self, WsError> {
        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            if let Some(end) = find_header_end(&buf) {
                break end;
            }
            if buf.len() >= MAX_HANDSHAKE_BYTES {
                return Err(WsError::Handshake("client handshake too large".to_string()));
            }
            let n = stream.read(&mut tmp)?;
            if n == 0 {
                return Err(WsError::Handshake(
                    "EOF while reading client handshake".to_string(),
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        if let Ok(text) = std::str::from_utf8(&buf[..header_end]) {
            let mut hdrs = Vec::new();
            for line in text.split("\r\n").skip(1) {
                if line.is_empty() {
                    break;
                }
                if let Some((n, v)) = line.split_once(':') {
                    hdrs.push((n.trim().to_string(), v.trim().to_string()));
                }
            }
            inspect_headers(&hdrs);
        }

        let response = parse_client_handshake_and_build_response(&buf[..header_end])?;
        stream.write_all(&response)?;
        stream.flush()?;

        let leftover = buf.split_off(header_end);
        Ok(Self {
            stream,
            is_client: false,
            read_buf: leftover,
            assembler: MessageAssembler::new(DEFAULT_MAX_PAYLOAD),
            max_payload: DEFAULT_MAX_PAYLOAD,
        })
    }

    fn send_raw(&mut self, opcode: OpCode, payload: &[u8]) -> Result<(), WsError> {
        if opcode.is_control() && payload.len() > 125 {
            return Err(WsError::Protocol(format!(
                "control frame payload length {} exceeds RFC 6455 maximum of 125 bytes",
                payload.len()
            )));
        }
        let mask = if self.is_client {
            Some(random_bytes::<4>())
        } else {
            None
        };
        let frame = encode_frame(true, opcode, payload, mask);
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        Ok(())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_raw(OpCode::Text, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> Result<(), WsError> {
        self.send_raw(OpCode::Binary, data)
    }

    pub fn send_ping(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.send_raw(OpCode::Ping, payload)
    }

    pub fn send_pong(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.send_raw(OpCode::Pong, payload)
    }

    pub fn set_max_payload(&mut self, max_payload: usize) {
        self.max_payload = max_payload;
        self.assembler = MessageAssembler::new(max_payload);
    }

    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }

    pub fn send(&mut self, msg: Message) -> Result<(), WsError> {
        match msg {
            Message::Text(s) => self.send_text(&s),
            Message::Binary(b) => self.send_binary(&b),
            Message::Ping(p) => self.send_ping(&p),
            Message::Pong(p) => self.send_pong(&p),
            Message::Close(cf) => match cf {
                Some(c) => self.send_close(Some(c.code), &c.reason),
                None => self.send_close(None, ""),
            },
        }
    }

    pub fn read(&mut self) -> Result<Message, WsError> {
        self.read_message()
    }

    pub fn send_close(&mut self, code: Option<u16>, reason: &str) -> Result<(), WsError> {
        if let Some(c) = code {
            if !is_valid_close_code(c) {
                return Err(WsError::Protocol(format!(
                    "cannot send invalid or reserved WebSocket close code {c}"
                )));
            }
        }
        let payload = encode_close_payload(code, reason);
        self.send_raw(OpCode::Close, &payload)
    }

    pub fn close(&mut self, frame: Option<CloseFrame>) -> Result<(), WsError> {
        match frame {
            Some(c) => self.send_close(Some(c.code), &c.reason),
            None => self.send_close(None, ""),
        }
    }

    /// Reads the next WebSocket message. Automatically replies with `Pong` to incoming
    /// `Ping` frames and echoes a `Close` frame on `Close`.
    pub fn read_message(&mut self) -> Result<Message, WsError> {
        let role = if self.is_client {
            WsRole::Client
        } else {
            WsRole::Server
        };
        let mut tmp = [0u8; 4096];
        loop {
            loop {
                let frame = match decode_frame_from_buf_for_role(
                    &mut self.read_buf,
                    self.max_payload,
                    role,
                ) {
                    Ok(Some(f)) => f,
                    Ok(None) => break,
                    Err(err @ WsError::Protocol(_)) => {
                        let _ = self.send_close(Some(CLOSE_PROTOCOL_ERROR), "protocol error");
                        return Err(err);
                    }
                    Err(err) => return Err(err),
                };
                let assembled = match self.assembler.push_frame(frame) {
                    Ok(opt) => opt,
                    Err(err @ WsError::Protocol(_)) => {
                        let _ = self.send_close(Some(CLOSE_PROTOCOL_ERROR), "protocol error");
                        return Err(err);
                    }
                    Err(err) => return Err(err),
                };
                if let Some(msg) = assembled {
                    match msg {
                        Message::Ping(payload) => {
                            let _ = self.send_pong(&payload);
                            continue;
                        }
                        Message::Close(ref cf) => {
                            let _ = self.send_close(cf.as_ref().map(|c| c.code), "");
                            return Ok(msg);
                        }
                        other => return Ok(other),
                    }
                }
            }
            let n = self.stream.read(&mut tmp)?;
            if n == 0 {
                return Err(WsError::Closed);
            }
            self.read_buf.extend_from_slice(&tmp[..n]);
        }
    }
}

pub fn accept<S: Read + Write>(stream: S) -> Result<WebSocket<S>, WsError> {
    WebSocket::server_handshake(stream)
}

pub fn accept_hdr<S: Read + Write, F: FnOnce(&[(String, String)])>(
    stream: S,
    inspect_headers: F,
) -> Result<WebSocket<S>, WsError> {
    WebSocket::server_handshake_hdr(stream, inspect_headers)
}

#[cfg(feature = "http")]
pub enum MaybeTlsStream {
    Plain(std::net::TcpStream),
    Rustls(crate::tls::SyncTlsStream),
}

#[cfg(feature = "http")]
impl MaybeTlsStream {
    pub fn tcp_ref(&self) -> &std::net::TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Rustls(s) => &s.sock,
        }
    }

    pub fn tcp_mut(&mut self) -> &mut std::net::TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Rustls(s) => &mut s.sock,
        }
    }
}

#[cfg(feature = "http")]
impl Read for MaybeTlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Rustls(s) => s.read(buf),
        }
    }
}

#[cfg(feature = "http")]
impl Write for MaybeTlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Rustls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Rustls(s) => s.flush(),
        }
    }
}

#[cfg(feature = "http")]
pub fn connect_with_stream(
    url: &str,
    stream: std::net::TcpStream,
    extra_headers: &[(&str, &str)],
    max_payload: Option<usize>,
) -> Result<(WebSocket<MaybeTlsStream>, HandshakeResponse), WsError> {
    let parsed = parse_ws_url(url)?;
    let io_stream = if parsed.tls {
        MaybeTlsStream::Rustls(crate::tls::wrap_sync(stream, &parsed.host)?)
    } else {
        MaybeTlsStream::Plain(stream)
    };
    let (mut ws, resp) = WebSocket::client_handshake(
        io_stream,
        &parsed.host_header,
        &parsed.path_and_query,
        extra_headers,
    )?;
    if let Some(limit) = max_payload {
        ws.set_max_payload(limit);
    }
    Ok((ws, resp))
}

#[cfg(feature = "http")]
pub fn connect_sync(
    url: &str,
    extra_headers: &[(&str, &str)],
    timeout: std::time::Duration,
    max_payload: Option<usize>,
) -> Result<(WebSocket<MaybeTlsStream>, HandshakeResponse), WsError> {
    use std::net::ToSocketAddrs;
    let parsed = parse_ws_url(url)?;
    let mut last_err = None;
    let mut tcp = None;
    for addr in (parsed.host.as_str(), parsed.port).to_socket_addrs()? {
        match std::net::TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                let _ = s.set_read_timeout(Some(timeout));
                let _ = s.set_write_timeout(Some(timeout));
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let tcp = tcp.ok_or_else(|| {
        WsError::Io(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no resolved websocket host address")
        }))
    })?;
    connect_with_stream(url, tcp, extra_headers, max_payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn rfc6455_section_1_3_accept_key_vector() {
        assert_eq!(
            compute_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn parse_ws_url_handles_defaults_and_queries() {
        let u = parse_ws_url("wss://api.openai.com/v1/realtime?model=gpt-4o").unwrap();
        assert!(u.tls);
        assert_eq!(u.host, "api.openai.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.host_header, "api.openai.com");
        assert_eq!(u.path_and_query, "/v1/realtime?model=gpt-4o");

        let local = parse_ws_url("ws://127.0.0.1:9001/ws").unwrap();
        assert!(!local.tls);
        assert_eq!(local.host, "127.0.0.1");
        assert_eq!(local.port, 9001);
        assert_eq!(local.host_header, "127.0.0.1:9001");
        assert_eq!(local.path_and_query, "/ws");
    }

    #[test]
    fn frame_codec_roundtrip_small_medium_and_large_masked() {
        for size in [0usize, 1, 125, 126, 1024, 70_000] {
            let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let mut wire = encode_frame(true, OpCode::Binary, &payload, Some([0x37, 0xfa, 0x21, 0x3d]));
            let decoded = decode_frame_from_buf(&mut wire, DEFAULT_MAX_PAYLOAD)
                .unwrap()
                .expect("complete frame");
            assert!(wire.is_empty());
            assert!(decoded.fin);
            assert_eq!(decoded.opcode, OpCode::Binary);
            assert_eq!(decoded.payload, payload);
        }
    }

    #[test]
    fn assembler_handles_fragmentation_and_interleaved_ping() {
        let mut asm = MessageAssembler::new(DEFAULT_MAX_PAYLOAD);
        assert_eq!(
            asm.push_frame(RawFrame {
                fin: false,
                opcode: OpCode::Text,
                payload: b"hello ".to_vec(),
            })
            .unwrap(),
            None
        );
        assert_eq!(
            asm.push_frame(RawFrame {
                fin: true,
                opcode: OpCode::Ping,
                payload: b"p".to_vec(),
            })
            .unwrap(),
            Some(Message::Ping(b"p".to_vec()))
        );
        assert_eq!(
            asm.push_frame(RawFrame {
                fin: true,
                opcode: OpCode::Continuation,
                payload: b"world".to_vec(),
            })
            .unwrap(),
            Some(Message::Text("hello world".to_string()))
        );
    }

    #[test]
    fn loopback_client_server_roundtrip_text_ping_and_close() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut ws = WebSocket::server_handshake(tcp).unwrap();
            let msg = ws.read_message().unwrap();
            assert_eq!(msg, Message::Text("ping-me".to_string()));
            ws.send_ping(b"heartbeat").unwrap();
            ws.send_text("hello-client").unwrap();
            let pong = ws.read_message().unwrap();
            assert_eq!(pong, Message::Pong(b"heartbeat".to_vec()));
            ws.send_close(Some(CLOSE_NORMAL), "done").unwrap();
        });

        let tcp = TcpStream::connect(addr).unwrap();
        let (mut client, resp) = WebSocket::client_handshake(
            tcp,
            &addr.to_string(),
            "/test",
            &[("X-Custom", "1")],
        )
        .unwrap();
        assert_eq!(resp.status, 101);
        client.send_text("ping-me").unwrap();
        // Auto-pongs the server's Ping and returns the Text message.
        assert_eq!(
            client.read_message().unwrap(),
            Message::Text("hello-client".to_string())
        );
        assert_eq!(
            client.read_message().unwrap(),
            Message::Close(Some(CloseFrame {
                code: CLOSE_NORMAL,
                reason: "done".to_string(),
            }))
        );
        server.join().unwrap();
    }

    #[test]
    fn parse_server_handshake_reports_http_status_errors() {
        let err = parse_server_handshake(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
            "dGhlIHNhbXBsZSBub25jZQ==",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("401"), "got {msg}");
    }

    #[test]
    fn server_handshake_rejects_invalid_upgrade_headers_and_key_length() {
        let valid_key = "dGhlIHNhbXBsZSBub25jZQ=="; // 16 bytes decoded (RFC 6455 test vector) // gitleaks:allow

        // Valid request succeeds (case-insensitive headers + multi-token Connection)
        let ok_req = format!(
            "GET /chat HTTP/1.1\r\n\
             Host: example.com\r\n\
             upgrade: WebSocket\r\n\
             connection: keep-alive, Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(parse_client_handshake_and_build_response(ok_req.as_bytes()).is_ok());

        // Non-GET method rejected
        let post_req = format!(
            "POST /chat HTTP/1.1\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(post_req.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // Missing Upgrade: websocket rejected
        let no_upgrade = format!(
            "GET /chat HTTP/1.1\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(no_upgrade.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // Missing Connection: Upgrade rejected
        let no_conn = format!(
            "GET /chat HTTP/1.1\r\n\
             Upgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(no_conn.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // Wrong Sec-WebSocket-Version rejected
        let bad_ver = format!(
            "GET /chat HTTP/1.1\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 8\r\n\
             Sec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(bad_ver.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // Invalid Sec-WebSocket-Key length (only 3 bytes decoded instead of 16)
        let short_key = base64::encode_standard(b"abc");
        let bad_len = format!(
            "GET /chat HTTP/1.1\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {short_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(bad_len.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // Non-base64 Sec-WebSocket-Key rejected
        let bad_b64 = "GET /chat HTTP/1.1\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: not!valid!base64!!\r\n\r\n";
        assert!(matches!(
            parse_client_handshake_and_build_response(bad_b64.as_bytes()),
            Err(WsError::Handshake(_))
        ));
    }

    #[test]
    fn frame_decoding_enforces_rfc6455_role_masking() {
        // Unmasked client->server frame MUST be rejected by Server role
        let mut unmasked = encode_frame(true, OpCode::Text, b"hello", None);
        let err = decode_frame_from_buf_for_role(&mut unmasked, DEFAULT_MAX_PAYLOAD, WsRole::Server)
            .unwrap_err();
        assert!(matches!(err, WsError::Protocol(_)));

        // Masked server->client frame MUST be rejected by Client role
        let mut masked = encode_frame(true, OpCode::Text, b"hello", Some([1, 2, 3, 4]));
        let err = decode_frame_from_buf_for_role(&mut masked, DEFAULT_MAX_PAYLOAD, WsRole::Client)
            .unwrap_err();
        assert!(matches!(err, WsError::Protocol(_)));

        // Valid directions succeed
        let mut valid_c2s = encode_frame(true, OpCode::Text, b"hi", Some([9, 8, 7, 6]));
        let frame = decode_frame_from_buf_for_role(&mut valid_c2s, DEFAULT_MAX_PAYLOAD, WsRole::Server)
            .unwrap()
            .expect("frame");
        assert_eq!(frame.payload, b"hi");

        let mut valid_s2c = encode_frame(true, OpCode::Text, b"ho", None);
        let frame = decode_frame_from_buf_for_role(&mut valid_s2c, DEFAULT_MAX_PAYLOAD, WsRole::Client)
            .unwrap()
            .expect("frame");
        assert_eq!(frame.payload, b"ho");
    }

    #[test]
    fn websocket_rejects_unmasked_client_and_masked_server_frames_with_1002() {
        // 1. Server rejects unmasked client frame and sends Close(1002)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut ws = WebSocket::server_handshake(tcp).unwrap();
            let err = ws.read_message().unwrap_err();
            assert!(matches!(err, WsError::Protocol(_)));
        });

        let mut raw_client = TcpStream::connect(addr).unwrap();
        let key = generate_ws_key();
        let req = try_build_client_handshake(&addr.to_string(), "/ws", &[], &key).unwrap();
        raw_client.write_all(&req).unwrap();
        let mut resp_buf = [0u8; 512];
        let n = raw_client.read(&mut resp_buf).unwrap();
        assert!(std::str::from_utf8(&resp_buf[..n]).unwrap().starts_with("HTTP/1.1 101"));
        // Send an ILLEGAL unmasked frame from client -> server
        let bad_frame = encode_frame(true, OpCode::Text, b"unmasked", None);
        raw_client.write_all(&bad_frame).unwrap();
        // Server should respond with Close(1002)
        let mut close_buf = Vec::new();
        let mut tmp = [0u8; 128];
        let n = raw_client.read(&mut tmp).unwrap();
        close_buf.extend_from_slice(&tmp[..n]);
        let close_frame = decode_frame_from_buf_for_role(&mut close_buf, DEFAULT_MAX_PAYLOAD, WsRole::Client)
            .unwrap()
            .expect("expected close frame");
        assert_eq!(close_frame.opcode, OpCode::Close);
        let cf = decode_close_payload(&close_frame.payload).unwrap().unwrap();
        assert_eq!(cf.code, CLOSE_PROTOCOL_ERROR);
        server.join().unwrap();

        // 2. Client rejects masked server frame and sends Close(1002)
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2 = thread::spawn(move || {
            let (mut tcp, _) = listener2.accept().unwrap();
            let mut buf = [0u8; 1024];
            let n = tcp.read(&mut buf).unwrap();
            let resp = parse_client_handshake_and_build_response(&buf[..n]).unwrap();
            tcp.write_all(&resp).unwrap();
            // Send an ILLEGAL masked frame from server -> client
            let bad_frame = encode_frame(true, OpCode::Text, b"masked", Some([1, 2, 3, 4]));
            tcp.write_all(&bad_frame).unwrap();
            let mut close_buf = Vec::new();
            let mut tmp = [0u8; 128];
            let n = tcp.read(&mut tmp).unwrap();
            close_buf.extend_from_slice(&tmp[..n]);
            let close_frame = decode_frame_from_buf_for_role(&mut close_buf, DEFAULT_MAX_PAYLOAD, WsRole::Server)
                .unwrap()
                .expect("expected close frame");
            assert_eq!(close_frame.opcode, OpCode::Close);
            let cf = decode_close_payload(&close_frame.payload).unwrap().unwrap();
            assert_eq!(cf.code, CLOSE_PROTOCOL_ERROR);
        });

        let tcp2 = TcpStream::connect(addr2).unwrap();
        let (mut client2, _) = WebSocket::client_handshake(tcp2, &addr2.to_string(), "/ws", &[]).unwrap();
        let err = client2.read_message().unwrap_err();
        assert!(matches!(err, WsError::Protocol(_)));
        server2.join().unwrap();
    }

    #[test]
    fn client_handshake_rejects_crlf_headers_and_encodes_target() {
        let key = generate_ws_key();
        // CRLF injection in header value rejected
        let err = try_build_client_handshake(
            "example.com",
            "/ws",
            &[("X-Custom", "ok\r\nX-Evil: 1")],
            &key,
        )
        .unwrap_err();
        assert!(matches!(err, WsError::Handshake(_)));

        // CRLF / NUL / control in header name rejected
        let err = try_build_client_handshake(
            "example.com",
            "/ws",
            &[("X-Bad\r\nName", "ok")],
            &key,
        )
        .unwrap_err();
        assert!(matches!(err, WsError::Handshake(_)));

        // Spaces and control characters in path/query are safely percent-encoded
        let parsed = parse_ws_url("ws://example.com/my room?q=a b\r\n").unwrap();
        assert_eq!(parsed.path_and_query, "/my%20room?q=a%20b");
        let req = try_build_client_handshake(
            "example.com",
            "/my room?q=a b\r\né",
            &[],
            &key,
        )
        .unwrap();
        let req_str = std::str::from_utf8(&req).unwrap();
        assert!(
            req_str.starts_with("GET /my%20room?q=a%20b%0D%0A%C3%A9 HTTP/1.1\r\n"),
            "got: {req_str:?}"
        );
    }

    #[test]
    fn rfc6455_strict_handshake_framing_close_codes_and_control_limits() {
        let valid_key = "dGhlIHNhbXBsZSBub25jZQ=="; // RFC 6455 test vector // gitleaks:allow
        let accept = compute_accept_key(valid_key);

        // 1. HTTP/1.0 rejected on both client and server handshakes
        let http10_req = format!(
            "GET /chat HTTP/1.0\r\nHost: example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(http10_req.as_bytes()),
            Err(WsError::Handshake(_))
        ));
        let http10_resp = format!(
            "HTTP/1.0 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        assert!(matches!(
            parse_server_handshake(http10_resp.as_bytes(), valid_key),
            Err(WsError::Handshake(_))
        ));

        // 2. Missing or duplicate Host / Sec-WebSocket-Key / Sec-WebSocket-Version rejected
        let missing_host = format!(
            "GET /chat HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(missing_host.as_bytes()),
            Err(WsError::Handshake(_))
        ));
        let dup_key = format!(
            "GET /chat HTTP/1.1\r\nHost: example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {valid_key}\r\nSec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(dup_key.as_bytes()),
            Err(WsError::Handshake(_))
        ));
        let dup_ver = format!(
            "GET /chat HTTP/1.1\r\nHost: example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(dup_ver.as_bytes()),
            Err(WsError::Handshake(_))
        ));
        let dup_host = format!(
            "GET /chat HTTP/1.1\r\nHost: a.com\r\nHost: b.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {valid_key}\r\n\r\n"
        );
        assert!(matches!(
            parse_client_handshake_and_build_response(dup_host.as_bytes()),
            Err(WsError::Handshake(_))
        ));

        // 3. Unexpected Sec-WebSocket-Extensions / Sec-WebSocket-Protocol rejected
        let unreq_ext = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
        );
        assert!(matches!(
            parse_server_handshake(unreq_ext.as_bytes(), valid_key),
            Err(WsError::Handshake(_))
        ));
        let unreq_proto = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: chat\r\n\r\n"
        );
        assert!(matches!(
            parse_server_handshake(unreq_proto.as_bytes(), valid_key),
            Err(WsError::Handshake(_))
        ));
        assert!(
            parse_server_handshake_with_negotiation(unreq_proto.as_bytes(), valid_key, &["chat"], &[]).is_ok()
        );

        // 4. Non-minimal payload length encodings rejected
        let mut nonmin_16 = vec![0x82, 126, 0x00, 10]; // length 10 encoded with 16-bit extended
        nonmin_16.extend_from_slice(&[0u8; 10]);
        assert!(matches!(
            decode_frame_from_buf_for_role(&mut nonmin_16, DEFAULT_MAX_PAYLOAD, WsRole::Client),
            Err(WsError::Protocol(_))
        ));
        let mut nonmin_64 = vec![0x82, 127, 0, 0, 0, 0, 0, 0, 0x01, 0x00]; // length 256 encoded with 64-bit
        nonmin_64.extend_from_slice(&[0u8; 256]);
        assert!(matches!(
            decode_frame_from_buf_for_role(&mut nonmin_64, DEFAULT_MAX_PAYLOAD, WsRole::Client),
            Err(WsError::Protocol(_))
        ));

        // 5. Reserved close codes rejected
        for bad_code in [0u16, 999, 1004, 1005, 1006, 1015, 1016, 2999, 5000, 65535] {
            let payload = bad_code.to_be_bytes();
            assert!(
                matches!(decode_close_payload(&payload), Err(WsError::Protocol(_))),
                "expected close code {bad_code} to be rejected"
            );
        }
        for good_code in [1000u16, 1001, 1002, 1003, 1007, 1011, 3000, 4999] {
            let payload = good_code.to_be_bytes();
            assert_eq!(decode_close_payload(&payload).unwrap().unwrap().code, good_code);
        }

        // 6. Outgoing control payloads > 125 bytes and reserved close codes rejected
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let _ws = WebSocket::server_handshake(tcp).unwrap();
        });
        let tcp = TcpStream::connect(addr).unwrap();
        let (mut client, _) = WebSocket::client_handshake(tcp, &addr.to_string(), "/ws", &[]).unwrap();
        assert!(matches!(client.send_ping(&[b'x'; 126]), Err(WsError::Protocol(_))));
        assert!(matches!(client.send_pong(&[b'x'; 126]), Err(WsError::Protocol(_))));
        assert!(matches!(
            client.send_close(Some(1000), &"a".repeat(124)),
            Err(WsError::Protocol(_))
        ));
        assert!(matches!(
            client.send_close(Some(1006), "bad"),
            Err(WsError::Protocol(_))
        ));
        server.join().unwrap();
    }

    #[test]
    fn p1_14_rejects_websocket_extensions_in_client_offer_and_server_response() {
        let valid_key = "dGhlIHNhbXBsZSBub25jZQ=="; // RFC 6455 test vector // gitleaks:allow
        let accept = compute_accept_key(valid_key);

        // Caller offering Sec-WebSocket-Extensions must be rejected before handshake.
        let err = try_build_client_handshake(
            "example.com",
            "/ws",
            &[("Sec-WebSocket-Extensions", "permessage-deflate")],
            valid_key,
        )
        .expect_err("caller-offered extensions must be rejected");
        assert!(matches!(err, WsError::Handshake(_)));

        // Non-empty Sec-WebSocket-Extensions response header must be rejected even if passed in requested_extensions.
        let resp_with_ext = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Sec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
        );
        assert!(matches!(
            parse_server_handshake_with_negotiation(
                resp_with_ext.as_bytes(),
                valid_key,
                &[],
                &["permessage-deflate"]
            ),
            Err(WsError::Handshake(_))
        ));
    }
}
