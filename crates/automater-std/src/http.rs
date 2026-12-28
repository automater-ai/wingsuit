//! Lean HTTP/1.1 client (async + blocking) backed only by `tokio`, `rustls`,
//! `tokio-rustls`, and `webpki-roots`.
//!
//! Provides a compact, `reqwest`-ergonomic surface for Automater workspace crates
//! without pulling in `hyper`, `h2`, `tower`, `http-body`, `mime_guess`, etc.

use std::fmt;
use std::io::{self, Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream as AsyncTcpStream;
use tokio_rustls::TlsConnector;

use crate::url::Url;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const DEFAULT_USER_AGENT: &str = "automater-http/0.1";
/// Default upper bound on buffered response bodies (`bytes()`, `text()`, `json()`).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Error
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ErrorKind {
    Builder,
    Connect,
    Timeout,
    Status(StatusCode),
    Redirect,
    Decode,
    Protocol,
    Io,
}

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl Error {
    fn builder(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Builder,
            message: msg.into(),
            source: None,
        }
    }

    fn connect(msg: impl Into<String>, source: Option<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            kind: ErrorKind::Connect,
            message: msg.into(),
            source,
        }
    }

    fn timeout(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Timeout,
            message: msg.into(),
            source: None,
        }
    }

    fn from_status(code: StatusCode, url: &Url) -> Self {
        Self {
            kind: ErrorKind::Status(code),
            message: format!("HTTP status {} for url ({})", code, url.as_str()),
            source: None,
        }
    }

    fn redirect(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Redirect,
            message: msg.into(),
            source: None,
        }
    }

    fn decode(msg: impl Into<String>, source: Option<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            kind: ErrorKind::Decode,
            message: msg.into(),
            source,
        }
    }

    fn protocol(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Protocol,
            message: msg.into(),
            source: None,
        }
    }

    fn from_io(err: io::Error) -> Self {
        if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
            return Self {
                kind: ErrorKind::Timeout,
                message: format!("operation timed out: {err}"),
                source: Some(Box::new(err)),
            };
        }
        Self {
            kind: ErrorKind::Io,
            message: err.to_string(),
            source: Some(Box::new(err)),
        }
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == ErrorKind::Timeout
    }

    pub fn is_connect(&self) -> bool {
        self.kind == ErrorKind::Connect
    }

    pub fn is_builder(&self) -> bool {
        self.kind == ErrorKind::Builder
    }

    pub fn is_request(&self) -> bool {
        self.kind == ErrorKind::Builder
    }

    pub fn is_redirect(&self) -> bool {
        self.kind == ErrorKind::Redirect
    }

    pub fn is_status(&self) -> bool {
        matches!(self.kind, ErrorKind::Status(_))
    }

    pub fn is_decode(&self) -> bool {
        self.kind == ErrorKind::Decode
    }

    pub fn status(&self) -> Option<StatusCode> {
        match self.kind {
            ErrorKind::Status(code) => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------
// StatusCode
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StatusCode(u16);

impl StatusCode {
    pub const OK: Self = Self(200);
    pub const CREATED: Self = Self(201);
    pub const ACCEPTED: Self = Self(202);
    pub const NO_CONTENT: Self = Self(204);
    pub const PARTIAL_CONTENT: Self = Self(206);
    pub const MOVED_PERMANENTLY: Self = Self(301);
    pub const FOUND: Self = Self(302);
    pub const SEE_OTHER: Self = Self(303);
    pub const NOT_MODIFIED: Self = Self(304);
    pub const TEMPORARY_REDIRECT: Self = Self(307);
    pub const PERMANENT_REDIRECT: Self = Self(308);
    pub const BAD_REQUEST: Self = Self(400);
    pub const UNAUTHORIZED: Self = Self(401);
    pub const PAYMENT_REQUIRED: Self = Self(402);
    pub const FORBIDDEN: Self = Self(403);
    pub const NOT_FOUND: Self = Self(404);
    pub const CONFLICT: Self = Self(409);
    pub const GONE: Self = Self(410);
    pub const TOO_MANY_REQUESTS: Self = Self(429);
    pub const INTERNAL_SERVER_ERROR: Self = Self(500);
    pub const BAD_GATEWAY: Self = Self(502);
    pub const SERVICE_UNAVAILABLE: Self = Self(503);
    pub const GATEWAY_TIMEOUT: Self = Self(504);

    pub fn from_u16(code: u16) -> std::result::Result<Self, Error> {
        if (100..=999).contains(&code) {
            Ok(Self(code))
        } else {
            Err(Error::protocol(format!("invalid status code: {code}")))
        }
    }

    pub const fn as_u16(self) -> u16 {
        self.0
    }

    pub const fn is_informational(self) -> bool {
        self.0 >= 100 && self.0 < 200
    }

    pub const fn is_success(self) -> bool {
        self.0 >= 200 && self.0 < 300
    }

    pub const fn is_redirection(self) -> bool {
        self.0 >= 300 && self.0 < 400
    }

    pub const fn is_client_error(self) -> bool {
        self.0 >= 400 && self.0 < 500
    }

    pub const fn is_server_error(self) -> bool {
        self.0 >= 500 && self.0 < 600
    }

    pub const fn canonical_reason(self) -> Option<&'static str> {
        Some(match self.0 {
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            204 => "No Content",
            206 => "Partial Content",
            301 => "Moved Permanently",
            302 => "Found",
            303 => "See Other",
            304 => "Not Modified",
            307 => "Temporary Redirect",
            308 => "Permanent Redirect",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            409 => "Conflict",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => return None,
        })
    }
}

impl PartialEq<u16> for StatusCode {
    fn eq(&self, other: &u16) -> bool {
        self.0 == *other
    }
}

impl fmt::Display for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.canonical_reason() {
            Some(reason) => write!(f, "{} {reason}", self.0),
            None => write!(f, "{}", self.0),
        }
    }
}

// ---------------------------------------------------------------------------
// Headers
// ---------------------------------------------------------------------------

pub mod header {
    pub use super::{HeaderName, HeaderValue};
    pub const ACCEPT: &str = "accept";
    pub const AUTHORIZATION: &str = "authorization";
    pub const CACHE_CONTROL: &str = "cache-control";
    pub const CONNECTION: &str = "connection";
    pub const CONTENT_LENGTH: &str = "content-length";
    pub const CONTENT_TYPE: &str = "content-type";
    pub const ETAG: &str = "etag";
    pub const HOST: &str = "host";
    pub const IF_MODIFIED_SINCE: &str = "if-modified-since";
    pub const IF_NONE_MATCH: &str = "if-none-match";
    pub const LAST_MODIFIED: &str = "last-modified";
    pub const LOCATION: &str = "location";
    pub const RANGE: &str = "range";
    pub const RETRY_AFTER: &str = "retry-after";
    pub const TRANSFER_ENCODING: &str = "transfer-encoding";
    pub const USER_AGENT: &str = "user-agent";
}

#[derive(Clone, Eq)]
pub struct HeaderValue {
    value: String,
    sensitive: bool,
}

impl PartialEq for HeaderValue {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl PartialEq<str> for HeaderValue {
    fn eq(&self, other: &str) -> bool {
        self.value == other
    }
}

impl PartialEq<&str> for HeaderValue {
    fn eq(&self, other: &&str) -> bool {
        self.value == *other
    }
}

impl PartialEq<String> for HeaderValue {
    fn eq(&self, other: &String) -> bool {
        &self.value == other
    }
}

impl PartialEq<HeaderValue> for String {
    fn eq(&self, other: &HeaderValue) -> bool {
        self == &other.value
    }
}

impl fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.sensitive {
            f.write_str("\"Sensitive\"")
        } else {
            fmt::Debug::fmt(&self.value, f)
        }
    }
}

impl HeaderValue {
    pub fn from_str(s: &str) -> Result<Self> {
        if s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(Error::builder("invalid header value"));
        }
        Ok(Self {
            value: s.to_string(),
            sensitive: false,
        })
    }

    pub fn set_sensitive(&mut self, val: bool) {
        self.sensitive = val;
    }

    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }

    pub fn to_str(&self) -> std::result::Result<&str, std::str::Utf8Error> {
        Ok(&self.value)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.value.as_bytes()
    }
}

impl AsRef<str> for HeaderValue {
    fn as_ref(&self) -> &str {
        &self.value
    }
}

pub trait IntoHeaderValue {
    fn into_header_value(self) -> HeaderValue;
}

impl IntoHeaderValue for HeaderValue {
    fn into_header_value(self) -> HeaderValue {
        self
    }
}

impl IntoHeaderValue for &HeaderValue {
    fn into_header_value(self) -> HeaderValue {
        self.clone()
    }
}

impl IntoHeaderValue for String {
    fn into_header_value(self) -> HeaderValue {
        HeaderValue {
            value: self,
            sensitive: false,
        }
    }
}

impl IntoHeaderValue for &String {
    fn into_header_value(self) -> HeaderValue {
        HeaderValue {
            value: self.clone(),
            sensitive: false,
        }
    }
}

impl IntoHeaderValue for &str {
    fn into_header_value(self) -> HeaderValue {
        HeaderValue {
            value: self.to_string(),
            sensitive: false,
        }
    }
}

impl IntoHeaderValue for std::borrow::Cow<'_, str> {
    fn into_header_value(self) -> HeaderValue {
        HeaderValue {
            value: self.into_owned(),
            sensitive: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct HeaderName(String);

impl HeaderName {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let s = std::str::from_utf8(bytes).map_err(|_| Error::builder("invalid header name"))?;
        if s.is_empty()
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(Error::builder("invalid header name"));
        }
        Ok(Self(s.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for HeaderName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for HeaderName {
    fn from(s: &str) -> Self {
        Self(s.to_ascii_lowercase())
    }
}

#[derive(Clone, Debug, Default)]
pub struct HeaderMap {
    entries: Vec<(String, HeaderValue)>,
}

impl HeaderMap {
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    pub fn insert(&mut self, name: impl AsRef<str>, value: impl IntoHeaderValue) {
        let key = name.as_ref().to_ascii_lowercase();
        self.entries.retain(|(k, _)| k != &key);
        self.entries.push((key, value.into_header_value()));
    }

    pub fn append(&mut self, name: impl AsRef<str>, value: impl IntoHeaderValue) {
        let key = name.as_ref().to_ascii_lowercase();
        self.entries.push((key, value.into_header_value()));
    }

    pub fn get(&self, name: impl AsRef<str>) -> Option<&HeaderValue> {
        let key = name.as_ref();
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a HeaderValue> + 'a {
        self.entries
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }

    pub fn contains_key(&self, name: impl AsRef<str>) -> bool {
        self.get(name).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &HeaderValue)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
}

impl std::ops::Index<&str> for HeaderMap {
    type Output = HeaderValue;

    fn index(&self, key: &str) -> &HeaderValue {
        self.get(key)
            .unwrap_or_else(|| panic!("no header named {key:?}"))
    }
}

// ---------------------------------------------------------------------------
// Redirect Policy
// ---------------------------------------------------------------------------

pub mod redirect {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Policy {
        pub(crate) max_redirects: usize,
    }

    impl Policy {
        pub const fn none() -> Self {
            Self { max_redirects: 0 }
        }

        pub const fn limited(max: usize) -> Self {
            Self { max_redirects: max }
        }
    }

    impl Default for Policy {
        fn default() -> Self {
            Self::limited(10)
        }
    }
}

// ---------------------------------------------------------------------------
// Shared HTTP/1.1 helpers & TLS config
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
}

impl Method {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        match bytes {
            b"GET" | b"get" => Ok(Self::Get),
            b"POST" | b"post" => Ok(Self::Post),
            b"PUT" | b"put" => Ok(Self::Put),
            b"PATCH" | b"patch" => Ok(Self::Patch),
            b"DELETE" | b"delete" => Ok(Self::Delete),
            b"HEAD" | b"head" => Ok(Self::Head),
            _ => Err(Error::protocol("unsupported HTTP method")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
        }
    }
}

#[derive(Clone, Debug)]
struct ClientConfigInner {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
    redirect: redirect::Policy,
    user_agent: String,
    https_only: bool,
    max_response_bytes: usize,
}

impl Default for ClientConfigInner {
    fn default() -> Self {
        Self {
            timeout: None,
            connect_timeout: None,
            read_timeout: None,
            redirect: redirect::Policy::default(),
            user_agent: DEFAULT_USER_AGENT.to_string(),
            https_only: false,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

fn shared_tls_config() -> &'static Arc<ClientConfig> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("safe default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn encode_pairs<K: AsRef<str>, V: AsRef<str>>(pairs: &[(K, V)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode_component(k.as_ref()));
        out.push('=');
        out.push_str(&percent_encode_component(v.as_ref()));
    }
    out
}

fn validate_header_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::builder("invalid header name: empty"));
    }
    if name.bytes().any(|b| {
        b <= 0x20 || b >= 0x7F || b == b':'
    }) {
        return Err(Error::builder(
            "invalid header name: contains CR/LF/control/whitespace/colon/non-ASCII",
        ));
    }
    Ok(())
}

fn validate_header_value(value: &str, label: &str) -> Result<()> {
    if value
        .bytes()
        .any(|b| (b < 0x20 && b != b'\t') || b == 0x7F)
    {
        return Err(Error::builder(format!(
            "invalid {label}: contains CR/LF/NUL/control character"
        )));
    }
    Ok(())
}

fn append_query_to_url(url: &mut String, encoded_query: &str) {
    let frag = url.find('#').map(|idx| url.split_off(idx));
    let sep = if url.contains('?') { '&' } else { '?' };
    url.push(sep);
    url.push_str(encoded_query);
    if let Some(frag) = frag {
        url.push_str(&frag);
    }
}

fn validate_http_url(url: &Url, https_only: bool, is_redirect: bool) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        let msg = format!("unsupported URL scheme: {}", url.scheme());
        return Err(if is_redirect {
            Error::redirect(msg)
        } else {
            Error::builder(msg)
        });
    }
    if url.host_str().is_none() {
        return Err(if is_redirect {
            Error::redirect("redirect URL missing host")
        } else {
            Error::builder("URL missing host")
        });
    }
    if https_only && url.scheme() != "https" {
        return Err(if is_redirect {
            Error::redirect("HTTPS required on redirect")
        } else {
            Error::builder("HTTPS required")
        });
    }
    Ok(())
}

fn parse_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|e| Error::builder(format!("invalid URL: {e}")))?;
    validate_http_url(&url, false, false)?;
    Ok(url)
}

fn url_host_port(url: &Url) -> Result<(String, u16, String)> {
    let raw_host = url.host_str().ok_or_else(|| Error::builder("URL missing host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| Error::builder("URL missing port"))?;
    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    // `host_str()` wraps IPv6 literals in `[...]` — strip brackets for `ServerName` / TCP connect.
    let connect_host = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host)
        .to_string();
    let host_header = if port == default_port {
        raw_host.to_string()
    } else {
        format!("{raw_host}:{port}")
    };
    Ok((connect_host, port, host_header))
}

fn url_request_target(url: &Url) -> String {
    url.request_target()
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn format_request_head(
    method: Method,
    url: &Url,
    headers: &[(String, HeaderValue)],
    content_length: Option<u64>,
    default_ua: &str,
) -> Result<Vec<u8>> {
    let (_, _, host_header) = url_host_port(url)?;
    let target = url_request_target(url);
    let mut buf = Vec::with_capacity(256);
    write!(buf, "{} {} HTTP/1.1\r\n", method.as_str(), target).unwrap();

    let mut has_host = false;
    let mut has_ua = false;
    let mut has_connection = false;
    let mut has_content_length = false;

    for (name, value) in headers {
        validate_header_name(name)?;
        validate_header_value(&value.value, "header value")?;
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        } else if name.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        } else if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        }
    }

    if !has_host {
        write!(buf, "Host: {host_header}\r\n").unwrap();
    }
    if !has_ua {
        validate_header_value(default_ua, "User-Agent")?;
        write!(buf, "User-Agent: {default_ua}\r\n").unwrap();
    }
    if !has_connection {
        buf.extend_from_slice(b"Connection: close\r\n");
    }
    if !has_content_length {
        if let Some(len) = content_length {
            write!(buf, "Content-Length: {len}\r\n").unwrap();
        } else if matches!(method, Method::Post | Method::Put | Method::Patch) {
            buf.extend_from_slice(b"Content-Length: 0\r\n");
        }
    }
    for (name, value) in headers {
        write!(buf, "{name}: {}\r\n", value.value).unwrap();
    }
    buf.extend_from_slice(b"\r\n");
    Ok(buf)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn parse_response_head(raw: &[u8]) -> Result<(StatusCode, HeaderMap)> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| Error::protocol("response headers are not valid UTF-8"))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| Error::protocol("empty HTTP response"))?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts
        .next()
        .ok_or_else(|| Error::protocol("missing HTTP version"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(Error::protocol(format!(
            "unsupported HTTP response version: {version}"
        )));
    }
    let code_str = parts
        .next()
        .ok_or_else(|| Error::protocol("missing HTTP status code"))?;
    let code: u16 = code_str
        .parse()
        .map_err(|_| Error::protocol(format!("invalid HTTP status code: {code_str}")))?;
    let status = StatusCode::from_u16(code)?;

    let mut headers = HeaderMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.append(name.trim(), value.trim().to_string());
        }
    }
    Ok((status, headers))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BodyFraming {
    Empty,
    Fixed(u64),
    Chunked,
    Eof,
}

fn determine_framing(method: Method, status: StatusCode, headers: &HeaderMap) -> Result<BodyFraming> {
    if method == Method::Head
        || status.is_informational()
        || status == StatusCode::NO_CONTENT
        || status == StatusCode::NOT_MODIFIED
    {
        return Ok(BodyFraming::Empty);
    }

    let te_headers: Vec<&HeaderValue> = headers.get_all(header::TRANSFER_ENCODING).collect();
    let cl_headers: Vec<&HeaderValue> = headers.get_all(header::CONTENT_LENGTH).collect();

    if !te_headers.is_empty() {
        // RFC 9112 §6.3: reject messages containing both Transfer-Encoding and Content-Length.
        if !cl_headers.is_empty() {
            return Err(Error::protocol(
                "response contains both Transfer-Encoding and Content-Length",
            ));
        }
        let mut tokens: Vec<String> = Vec::new();
        for hv in te_headers {
            for raw_tok in hv.value.split(',') {
                let tok = raw_tok.trim();
                if tok.is_empty() {
                    return Err(Error::protocol("empty Transfer-Encoding token"));
                }
                tokens.push(tok.to_ascii_lowercase());
            }
        }
        if tokens.is_empty() {
            return Err(Error::protocol("empty Transfer-Encoding header"));
        }
        let all_supported = tokens
            .iter()
            .all(|t| t.as_str() == "chunked" || t.as_str() == "identity");
        let chunked_count = tokens.iter().filter(|t| t.as_str() == "chunked").count();
        if !all_supported
            || tokens.last().map(String::as_str) != Some("chunked")
            || chunked_count != 1
        {
            return Err(Error::protocol(format!(
                "unsupported or malformed Transfer-Encoding: {}",
                tokens.join(", ")
            )));
        }
        return Ok(BodyFraming::Chunked);
    }

    if !cl_headers.is_empty() {
        let mut parsed_len: Option<u64> = None;
        for hv in cl_headers {
            for raw_part in hv.value.split(',') {
                let part = raw_part.trim();
                if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::protocol(format!(
                        "invalid Content-Length: {}",
                        hv.value
                    )));
                }
                let val: u64 = part.parse().map_err(|_| {
                    Error::protocol(format!("invalid Content-Length: {}", hv.value))
                })?;
                match parsed_len {
                    None => parsed_len = Some(val),
                    Some(prev) if prev == val => {}
                    Some(prev) => {
                        return Err(Error::protocol(format!(
                            "conflicting Content-Length headers: {prev} vs {val}"
                        )));
                    }
                }
            }
        }
        if let Some(len) = parsed_len {
            return Ok(BodyFraming::Fixed(len));
        }
    }

    Ok(BodyFraming::Eof)
}

fn parse_chunk_size_line(line: &[u8]) -> Result<usize> {
    let s = std::str::from_utf8(line)
        .map_err(|_| Error::protocol("non-UTF-8 chunk size line"))?;
    let hex_part = s.split(';').next().unwrap_or("").trim();
    usize::from_str_radix(hex_part, 16)
        .map_err(|_| Error::protocol(format!("invalid chunk size: {hex_part:?}")))
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn apply_redirect_transform(
    status: StatusCode,
    current_url: &Url,
    next_url: &Url,
    method: &mut Method,
    headers: &mut Vec<(String, HeaderValue)>,
    drop_body: &mut bool,
) {
    if !same_origin(current_url, next_url) {
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("authorization")
                && !k.eq_ignore_ascii_case("proxy-authorization")
                && !k.eq_ignore_ascii_case("cookie")
                && !k.eq_ignore_ascii_case("host")
        });
    }
    // RFC 9110 §15.4.4: 303 See Other switches to GET except for HEAD (which stays HEAD).
    let switch_to_get = (status == StatusCode::SEE_OTHER && *method != Method::Head)
        || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
            && *method == Method::Post);
    if switch_to_get {
        *method = Method::Get;
        *drop_body = true;
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length")
        });
    } else if status == StatusCode::SEE_OTHER && *method == Method::Head {
        *drop_body = true;
    }
}

/// Race an async future against an `AtomicBool` cancellation flag.
///
/// Returns `None` if `cancel_flag` becomes `true` before `fut` completes.
pub async fn race_cancel<T, F>(
    cancel_flag: &std::sync::atomic::AtomicBool,
    fut: F,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    let mut fut = std::pin::pin!(fut);
    loop {
        match tokio::time::timeout(Duration::from_millis(25), fut.as_mut()).await {
            Ok(res) => return Some(res),
            Err(_) => {
                if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return None;
                }
            }
        }
    }
}

fn remaining_until(deadline: Option<Instant>, msg: &str) -> Result<Option<Duration>> {
    match deadline {
        Some(dl) => {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                Err(Error::timeout(msg))
            } else {
                Ok(Some(rem))
            }
        }
        None => Ok(None),
    }
}

fn min_instant(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// Async Transport Stream
// ---------------------------------------------------------------------------

enum AsyncStream {
    Plain(AsyncTcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<AsyncTcpStream>>),
}

impl AsyncRead for AsyncStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for AsyncStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

async fn connect_async(url: &Url, connect_deadline: Option<Instant>) -> Result<AsyncStream> {
    let (host, port, _) = url_host_port(url)?;
    let addr = format!("{host}:{port}");
    let tcp_fut = AsyncTcpStream::connect(&addr);
    let tcp = match connect_deadline {
        Some(dl) => {
            if dl <= Instant::now() {
                return Err(Error::timeout(format!("connect timed out for {addr}")));
            }
            tokio::time::timeout_at(tokio::time::Instant::from_std(dl), tcp_fut)
                .await
                .map_err(|_| Error::timeout(format!("connect timed out for {addr}")))?
                .map_err(|e| Error::connect(format!("connect failed for {addr}: {e}"), Some(Box::new(e))))?
        }
        None => tcp_fut
            .await
            .map_err(|e| Error::connect(format!("connect failed for {addr}: {e}"), Some(Box::new(e))))?,
    };
    let _ = tcp.set_nodelay(true);

    if url.scheme() == "https" {
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| Error::builder(format!("invalid TLS server name: {host}")))?;
        let connector = TlsConnector::from(Arc::clone(shared_tls_config()));
        let tls_fut = connector.connect(server_name, tcp);
        let tls = match connect_deadline {
            Some(dl) => {
                if dl <= Instant::now() {
                    return Err(Error::timeout(format!("TLS handshake timed out for {host}")));
                }
                tokio::time::timeout_at(tokio::time::Instant::from_std(dl), tls_fut)
                    .await
                    .map_err(|_| Error::timeout(format!("TLS handshake timed out for {host}")))?
                    .map_err(|e| Error::connect(format!("TLS handshake failed: {e}"), Some(Box::new(e))))?
            }
            None => tls_fut
                .await
                .map_err(|e| Error::connect(format!("TLS handshake failed: {e}"), Some(Box::new(e))))?,
        };
        Ok(AsyncStream::Tls(Box::new(tls)))
    } else {
        Ok(AsyncStream::Plain(tcp))
    }
}

async fn read_async_head(
    stream: &mut AsyncStream,
    deadline: Option<Instant>,
    read_timeout: Option<Duration>,
) -> Result<(StatusCode, HeaderMap, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    loop {
        if let Some(end) = find_header_end(&buf) {
            let (status, headers) = parse_response_head(&buf[..end])?;
            let leftover = buf[end..].to_vec();
            if status.is_informational() && status.as_u16() != 101 {
                // Consume 1xx interim header (e.g. 100 Continue) and read the real response.
                buf = leftover;
                continue;
            }
            return Ok((status, headers, leftover));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(Error::protocol("HTTP response headers exceeded 64 KiB"));
        }
        let step_deadline = min_instant(deadline, read_timeout.map(|d| Instant::now() + d));
        let n = match step_deadline {
            Some(dl) => {
                if dl <= Instant::now() {
                    return Err(Error::timeout("HTTP response header read timed out"));
                }
                tokio::time::timeout_at(tokio::time::Instant::from_std(dl), stream.read(&mut tmp))
                    .await
                    .map_err(|_| Error::timeout("HTTP response header read timed out"))?
                    .map_err(Error::from_io)?
            }
            None => stream.read(&mut tmp).await.map_err(Error::from_io)?,
        };
        if n == 0 {
            return Err(Error::protocol("unexpected EOF while reading HTTP response headers"));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

// ---------------------------------------------------------------------------
// Async Client / RequestBuilder / Response
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Client {
    config: ClientConfigInner,
}

#[derive(Clone, Debug, Default)]
pub struct ClientBuilder {
    config: ClientConfigInner,
}

impl ClientBuilder {
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.config.timeout = Some(timeout);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.config.connect_timeout = Some(timeout);
        self
    }

    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.config.read_timeout = Some(timeout);
        self
    }

    pub fn max_response_bytes(mut self, max_bytes: usize) -> Self {
        self.config.max_response_bytes = max_bytes;
        self
    }

    pub fn redirect(mut self, policy: redirect::Policy) -> Self {
        self.config.redirect = policy;
        self
    }

    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.config.user_agent = ua.into();
        self
    }

    pub fn pool_idle_timeout(self, _timeout: impl Into<Option<Duration>>) -> Self {
        self
    }

    pub fn pool_max_idle_per_host(self, _max: usize) -> Self {
        self
    }

    pub fn tcp_keepalive(self, _keepalive: impl Into<Option<Duration>>) -> Self {
        self
    }

    pub fn no_proxy(self) -> Self {
        self
    }

    pub fn https_only(mut self, enable: bool) -> Self {
        self.config.https_only = enable;
        self
    }

    pub fn use_rustls_tls(self) -> Self {
        self
    }

    pub fn build(self) -> Result<Client> {
        Ok(Client {
            config: self.config,
        })
    }
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn request(&self, method: Method, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder {
            client: self.clone(),
            method,
            url: url.as_ref().to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            has_body: false,
            timeout: self.config.timeout,
            error: None,
        }
    }

    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Get, url)
    }

    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Post, url)
    }

    pub fn put(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Put, url)
    }

    pub fn patch(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Patch, url)
    }

    pub fn delete(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Delete, url)
    }

    pub fn head(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Head, url)
    }
}

pub struct Request {
    method: Method,
    url: Url,
    headers: HeaderMap,
    body: Vec<u8>,
    has_body: bool,
    timeout: Option<Duration>,
}

impl Request {
    pub fn method(&self) -> Method {
        self.method
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        &mut self.headers
    }

    pub fn body(&self) -> Option<&[u8]> {
        if self.has_body {
            Some(&self.body)
        } else {
            None
        }
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }
}

pub struct RequestBuilder {
    client: Client,
    method: Method,
    url: String,
    headers: Vec<(String, HeaderValue)>,
    body: Vec<u8>,
    has_body: bool,
    timeout: Option<Duration>,
    error: Option<Error>,
}

impl RequestBuilder {
    pub fn header(mut self, name: impl AsRef<str>, value: impl IntoHeaderValue) -> Self {
        self.headers
            .push((name.as_ref().to_string(), value.into_header_value()));
        self
    }

    pub fn bearer_auth(self, token: impl fmt::Display) -> Self {
        self.header(header::AUTHORIZATION, format!("Bearer {token}"))
    }

    pub fn basic_auth(self, username: impl fmt::Display, password: Option<impl fmt::Display>) -> Self {
        let raw = match password {
            Some(pass) => format!("{username}:{pass}"),
            None => format!("{username}:"),
        };
        let encoded = crate::base64::encode_standard(raw.as_bytes());
        self.header(header::AUTHORIZATION, format!("Basic {encoded}"))
    }

    pub fn query<K: AsRef<str>, V: AsRef<str>>(mut self, params: &[(K, V)]) -> Self {
        if !params.is_empty() {
            let encoded = encode_pairs(params);
            append_query_to_url(&mut self.url, &encoded);
        }
        self
    }

    pub fn form<K: AsRef<str>, V: AsRef<str>>(mut self, params: &[(K, V)]) -> Self {
        let encoded = encode_pairs(params);
        self.body = encoded.into_bytes();
        self.has_body = true;
        if !self
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(header::CONTENT_TYPE))
        {
            self.headers.push((
                header::CONTENT_TYPE.to_string(),
                "application/x-www-form-urlencoded".into_header_value(),
            ));
        }
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self.has_body = true;
        self
    }

    #[cfg(feature = "http-json")]
    pub fn json<T: automater_json::JsonSerialize + ?Sized>(mut self, value: &T) -> Self {
        match automater_json::to_vec(value) {
            Ok(bytes) => {
                self.body = bytes;
                self.has_body = true;
                if !self
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case(header::CONTENT_TYPE))
                {
                    self.headers.push((
                        header::CONTENT_TYPE.to_string(),
                        "application/json".into_header_value(),
                    ));
                }
            }
            Err(err) => {
                self.error = Some(Error::builder(format!("JSON serialize error: {err}")));
            }
        }
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn build(self) -> Result<Request> {
        if let Some(err) = self.error {
            return Err(err);
        }
        let url = parse_url(&self.url)?;
        let mut headers = HeaderMap::new();
        for (k, v) in self.headers {
            headers.append(k, v);
        }
        Ok(Request {
            method: self.method,
            url,
            headers,
            body: self.body,
            has_body: self.has_body,
            timeout: self.timeout,
        })
    }

    pub async fn send(self) -> Result<Response> {
        if let Some(err) = self.error {
            return Err(err);
        }
        let deadline = self.timeout.map(|d| Instant::now() + d);
        let fut = self.send_inner(deadline);
        match deadline {
            Some(dl) => tokio::time::timeout_at(tokio::time::Instant::from_std(dl), fut)
                .await
                .map_err(|_| Error::timeout("HTTP request timed out"))?,
            None => fut.await,
        }
    }

    async fn send_inner(mut self, deadline: Option<Instant>) -> Result<Response> {
        let mut current_url = parse_url(&self.url)?;
        validate_http_url(&current_url, self.client.config.https_only, false)?;
        let mut redirects_done = 0usize;

        loop {
            validate_http_url(&current_url, self.client.config.https_only, redirects_done > 0)?;
            let connect_deadline = min_instant(
                self.client.config.connect_timeout.map(|c| Instant::now() + c),
                deadline,
            );

            let mut stream = connect_async(&current_url, connect_deadline).await?;
            let content_len = if self.has_body {
                Some(self.body.len() as u64)
            } else {
                None
            };
            let head = format_request_head(
                self.method,
                &current_url,
                &self.headers,
                content_len,
                &self.client.config.user_agent,
            )?;
            if self.body.is_empty() {
                stream.write_all(&head).await.map_err(Error::from_io)?;
            } else if self.body.len() <= 64 * 1024 {
                let mut combined = Vec::with_capacity(head.len() + self.body.len());
                combined.extend_from_slice(&head);
                combined.extend_from_slice(&self.body);
                stream.write_all(&combined).await.map_err(Error::from_io)?;
            } else {
                stream.write_all(&head).await.map_err(Error::from_io)?;
                stream.write_all(&self.body).await.map_err(Error::from_io)?;
            }
            stream.flush().await.map_err(Error::from_io)?;

            let (status, headers, leftover) =
                read_async_head(&mut stream, deadline, self.client.config.read_timeout).await?;

            if is_redirect_status(status) && self.client.config.redirect.max_redirects > 0 {
                if let Some(loc) = headers.get(header::LOCATION) {
                    if redirects_done >= self.client.config.redirect.max_redirects {
                        return Err(Error::redirect("too many redirects"));
                    }
                    let next_url = current_url
                        .join(loc.value.trim())
                        .map_err(|e| Error::redirect(format!("invalid redirect location: {e}")))?;
                    validate_http_url(&next_url, self.client.config.https_only, true)?;
                    let mut drop_body = false;
                    apply_redirect_transform(
                        status,
                        &current_url,
                        &next_url,
                        &mut self.method,
                        &mut self.headers,
                        &mut drop_body,
                    );
                    if drop_body {
                        self.body.clear();
                        self.has_body = false;
                    }
                    current_url = next_url;
                    redirects_done += 1;
                    continue;
                }
            }

            let framing = determine_framing(self.method, status, &headers)?;
            let state = match framing {
                BodyFraming::Empty => AsyncBodyState::Done,
                BodyFraming::Fixed(rem) => AsyncBodyState::Fixed { remaining: rem },
                BodyFraming::Chunked => AsyncBodyState::Chunked(ChunkedState::ReadingSize),
                BodyFraming::Eof => AsyncBodyState::Eof,
            };

            return Ok(Response {
                url: current_url,
                status,
                headers,
                stream,
                buf: leftover,
                buf_pos: 0,
                state,
                deadline,
                read_timeout: self.client.config.read_timeout,
                max_response_bytes: self.client.config.max_response_bytes,
            });
        }
    }
}

#[derive(Debug)]
enum ChunkedState {
    ReadingSize,
    ReadingData(usize),
    ReadingDataCrLf,
    Done,
}

enum AsyncBodyState {
    Fixed { remaining: u64 },
    Chunked(ChunkedState),
    Eof,
    Done,
}

pub struct Response {
    url: Url,
    status: StatusCode,
    headers: HeaderMap,
    stream: AsyncStream,
    buf: Vec<u8>,
    buf_pos: usize,
    state: AsyncBodyState,
    deadline: Option<Instant>,
    read_timeout: Option<Duration>,
    max_response_bytes: usize,
}

impl Response {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn content_length(&self) -> Option<u64> {
        self.headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.value.trim().parse::<u64>().ok())
    }

    pub fn error_for_status(self) -> Result<Self> {
        if self.status.is_client_error() || self.status.is_server_error() {
            Err(Error::from_status(self.status, &self.url))
        } else {
            Ok(self)
        }
    }

    fn next_read_deadline(&self) -> Result<Option<Instant>> {
        if let Some(dl) = self.deadline {
            if dl <= Instant::now() {
                return Err(Error::timeout("HTTP response timed out"));
            }
        }
        Ok(min_instant(
            self.deadline,
            self.read_timeout.map(|d| Instant::now() + d),
        ))
    }

    async fn fill_buf(&mut self) -> Result<usize> {
        if self.buf_pos >= self.buf.len() {
            self.buf.clear();
            self.buf_pos = 0;
        } else if self.buf_pos > 4096 {
            self.buf.drain(..self.buf_pos);
            self.buf_pos = 0;
        }
        let mut tmp = [0u8; 16 * 1024];
        let n = match self.next_read_deadline()? {
            Some(dl) => tokio::time::timeout_at(
                tokio::time::Instant::from_std(dl),
                self.stream.read(&mut tmp),
            )
            .await
            .map_err(|_| Error::timeout("HTTP response read timed out"))?
            .map_err(Error::from_io)?,
            None => self.stream.read(&mut tmp).await.map_err(Error::from_io)?,
        };
        if n > 0 {
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(n)
    }

    async fn read_crlf_line(&mut self) -> Result<Vec<u8>> {
        loop {
            let slice = &self.buf[self.buf_pos..];
            if let Some(pos) = slice.windows(2).position(|w| w == b"\r\n") {
                let line = slice[..pos].to_vec();
                self.buf_pos += pos + 2;
                return Ok(line);
            }
            if slice.len() > 8192 {
                return Err(Error::protocol("chunked framing line too long"));
            }
            let n = self.fill_buf().await?;
            if n == 0 {
                return Err(Error::protocol("unexpected EOF in chunked body"));
            }
        }
    }

    /// Stream the next chunk of response body bytes. Returns `Ok(None)` at EOF.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            match &mut self.state {
                AsyncBodyState::Done => return Ok(None),
                AsyncBodyState::Fixed { remaining } => {
                    let rem = *remaining;
                    if rem == 0 {
                        self.state = AsyncBodyState::Done;
                        return Ok(None);
                    }
                    if self.buf_pos >= self.buf.len() {
                        let n = self.fill_buf().await?;
                        if n == 0 {
                            return Err(Error::protocol("unexpected EOF before Content-Length"));
                        }
                    }
                    let avail = self.buf.len() - self.buf_pos;
                    let take = (avail as u64).min(rem) as usize;
                    let out = self.buf[self.buf_pos..self.buf_pos + take].to_vec();
                    self.buf_pos += take;
                    let new_rem = rem - take as u64;
                    if new_rem == 0 {
                        self.state = AsyncBodyState::Done;
                    } else {
                        self.state = AsyncBodyState::Fixed { remaining: new_rem };
                    }
                    return Ok(Some(out));
                }
                AsyncBodyState::Eof => {
                    if self.buf_pos >= self.buf.len() {
                        let n = self.fill_buf().await?;
                        if n == 0 {
                            self.state = AsyncBodyState::Done;
                            return Ok(None);
                        }
                    }
                    let out = self.buf[self.buf_pos..].to_vec();
                    self.buf.clear();
                    self.buf_pos = 0;
                    return Ok(Some(out));
                }
                AsyncBodyState::Chunked(ChunkedState::Done) => {
                    self.state = AsyncBodyState::Done;
                    return Ok(None);
                }
                AsyncBodyState::Chunked(ChunkedState::ReadingSize) => {
                    let line = self.read_crlf_line().await?;
                    let size = parse_chunk_size_line(&line)?;
                    if size == 0 {
                        // Consume optional trailer headers until empty line.
                        loop {
                            let trailer = self.read_crlf_line().await?;
                            if trailer.is_empty() {
                                break;
                            }
                        }
                        self.state = AsyncBodyState::Chunked(ChunkedState::Done);
                        return Ok(None);
                    }
                    self.state = AsyncBodyState::Chunked(ChunkedState::ReadingData(size));
                }
                AsyncBodyState::Chunked(ChunkedState::ReadingData(rem)) => {
                    let rem_val = *rem;
                    if self.buf_pos >= self.buf.len() {
                        let n = self.fill_buf().await?;
                        if n == 0 {
                            return Err(Error::protocol("unexpected EOF inside chunk data"));
                        }
                    }
                    let avail = self.buf.len() - self.buf_pos;
                    let take = avail.min(rem_val);
                    let out = self.buf[self.buf_pos..self.buf_pos + take].to_vec();
                    self.buf_pos += take;
                    let new_rem = rem_val - take;
                    if new_rem == 0 {
                        self.state = AsyncBodyState::Chunked(ChunkedState::ReadingDataCrLf);
                    } else {
                        self.state = AsyncBodyState::Chunked(ChunkedState::ReadingData(new_rem));
                    }
                    return Ok(Some(out));
                }
                AsyncBodyState::Chunked(ChunkedState::ReadingDataCrLf) => {
                    let line = self.read_crlf_line().await?;
                    if !line.is_empty() {
                        return Err(Error::protocol("expected CRLF after chunk data"));
                    }
                    self.state = AsyncBodyState::Chunked(ChunkedState::ReadingSize);
                }
            }
        }
    }

    pub async fn bytes(mut self) -> Result<Vec<u8>> {
        if matches!(self.state, AsyncBodyState::Done) {
            return Ok(Vec::new());
        }
        let limit = self.max_response_bytes;
        if let Some(cl) = self.content_length() {
            if cl > limit as u64 {
                return Err(Error::protocol(format!(
                    "response Content-Length {cl} exceeds max_response_bytes ({limit})"
                )));
            }
        }
        let mut out = self
            .content_length()
            .and_then(|n| usize::try_from(n.min(4 * 1024 * 1024).min(limit as u64)).ok())
            .map(Vec::with_capacity)
            .unwrap_or_default();
        while let Some(chunk) = self.chunk().await? {
            if out.len().saturating_add(chunk.len()) > limit {
                return Err(Error::protocol(format!(
                    "response body exceeded max_response_bytes ({limit})"
                )));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    pub async fn text(self) -> Result<String> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    #[cfg(feature = "http-json")]
    pub async fn json<T: automater_json::JsonDeserialize>(self) -> Result<T> {
        let bytes = self.bytes().await?;
        automater_json::from_slice(&bytes)
            .map_err(|e| Error::decode(format!("JSON decode error: {e}"), Some(Box::new(e))))
    }
}

// ---------------------------------------------------------------------------
// Blocking HTTP/1.1 Client (pure std TcpStream + rustls StreamOwned — no tokio)
// ---------------------------------------------------------------------------

pub mod blocking {
    use super::*;

    enum SyncStream {
        Plain(TcpStream),
        Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    }

    impl SyncStream {
        fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            match self {
                Self::Plain(s) => s.set_read_timeout(dur),
                Self::Tls(s) => s.sock.set_read_timeout(dur),
            }
        }

        fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
            match self {
                Self::Plain(s) => s.set_write_timeout(dur),
                Self::Tls(s) => s.sock.set_write_timeout(dur),
            }
        }
    }

    impl io::Read for SyncStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self {
                Self::Plain(s) => s.read(buf),
                Self::Tls(s) => s.read(buf),
            }
        }
    }

    impl io::Write for SyncStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Self::Plain(s) => s.write(buf),
                Self::Tls(s) => s.write(buf),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            match self {
                Self::Plain(s) => s.flush(),
                Self::Tls(s) => s.flush(),
            }
        }
    }

    const DNS_POOL_WORKERS: usize = 6;
    const DNS_POOL_QUEUE_CAP: usize = 64;
    const WRITE_CHUNK_BYTES: usize = 32 * 1024;

    struct DnsJob {
        host: String,
        port: u16,
        reply: std::sync::mpsc::SyncSender<io::Result<Vec<std::net::SocketAddr>>>,
    }

    struct DnsPool {
        tx: std::sync::mpsc::SyncSender<DnsJob>,
    }

    fn dns_pool() -> &'static DnsPool {
        static POOL: std::sync::OnceLock<DnsPool> = std::sync::OnceLock::new();
        POOL.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<DnsJob>(DNS_POOL_QUEUE_CAP);
            let shared_rx = Arc::new(std::sync::Mutex::new(rx));
            for i in 0..DNS_POOL_WORKERS {
                let worker_rx = Arc::clone(&shared_rx);
                let _ = std::thread::Builder::new()
                    .name(format!("automater-http-dns-{i}"))
                    .spawn(move || loop {
                        let job = {
                            let guard = worker_rx
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match guard.recv() {
                                Ok(job) => job,
                                Err(_) => break,
                            }
                        };
                        let res = (job.host.as_str(), job.port)
                            .to_socket_addrs()
                            .map(|it| it.collect::<Vec<_>>());
                        let _ = job.reply.try_send(res);
                    });
            }
            DnsPool { tx }
        })
    }

    fn write_all_with_deadline(
        stream: &mut SyncStream,
        mut data: &[u8],
        deadline: Option<Instant>,
    ) -> Result<()> {
        while !data.is_empty() {
            let rem = remaining_until(deadline, "HTTP request write timed out")?;
            let _ = stream.set_write_timeout(rem);
            let chunk = &data[..data.len().min(WRITE_CHUNK_BYTES)];
            match stream.write(chunk) {
                Ok(0) => {
                    return Err(Error::from_io(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write whole request buffer",
                    )));
                }
                Ok(n) => {
                    data = &data[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::from_io(e)),
            }
        }
        Ok(())
    }

    pub(super) fn resolve_addrs_with_deadline(
        host: &str,
        port: u16,
        deadline: Option<Instant>,
    ) -> Result<Vec<std::net::SocketAddr>> {
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Ok(vec![std::net::SocketAddr::new(ip, port)]);
        }
        let Some(dl) = deadline else {
            return (host, port)
                .to_socket_addrs()
                .map(|it| it.collect())
                .map_err(|e| {
                    Error::connect(
                        format!("DNS resolve failed for {host}:{port}: {e}"),
                        Some(Box::new(e)),
                    )
                });
        };
        let rem = dl.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(Error::timeout(format!("DNS resolve timed out for {host}:{port}")));
        }
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        let job = DnsJob {
            host: host.to_string(),
            port,
            reply: reply_tx,
        };
        if dns_pool().tx.try_send(job).is_err() {
            return Err(Error::timeout(format!(
                "DNS resolver queue saturated for {host}:{port}"
            )));
        }
        match reply_rx.recv_timeout(rem) {
            Ok(Ok(addrs)) => Ok(addrs),
            Ok(Err(e)) => Err(Error::connect(
                format!("DNS resolve failed for {host}:{port}: {e}"),
                Some(Box::new(e)),
            )),
            Err(_) => Err(Error::timeout(format!(
                "DNS resolve timed out for {host}:{port}"
            ))),
        }
    }

    fn connect_sync(
        url: &Url,
        connect_deadline: Option<Instant>,
        overall_deadline: Option<Instant>,
    ) -> Result<SyncStream> {
        let (host, port, _) = url_host_port(url)?;
        let addrs = resolve_addrs_with_deadline(&host, port, connect_deadline)?;
        if addrs.is_empty() {
            return Err(Error::connect(format!("no addresses resolved for {host}:{port}"), None));
        }

        let mut last_err = None;
        let mut connected = None;
        for addr in addrs {
            let res = match connect_deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(Error::timeout(format!(
                            "connect timed out for {host}:{port}"
                        )));
                    }
                    TcpStream::connect_timeout(&addr, rem)
                }
                None => TcpStream::connect(addr),
            };
            match res {
                Ok(s) => {
                    connected = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let mut tcp = match connected {
            Some(s) => s,
            None => {
                let err = last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "connect failed"));
                if matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                    return Err(Error::timeout(format!("connect timed out for {host}:{port}")));
                }
                return Err(Error::connect(
                    format!("connect failed for {host}:{port}: {err}"),
                    Some(Box::new(err)),
                ));
            }
        };
        let _ = tcp.set_nodelay(true);

        if url.scheme() == "https" {
            let server_name = ServerName::try_from(host.clone())
                .map_err(|_| Error::builder(format!("invalid TLS server name: {host}")))?;
            let mut conn =
                rustls::ClientConnection::new(Arc::clone(shared_tls_config()), server_name)
                    .map_err(|e| Error::connect(format!("TLS init failed: {e}"), Some(Box::new(e))))?;
            // Complete TLS handshake eagerly within the connect/overall deadline.
            let tls_deadline = min_instant(connect_deadline, overall_deadline);
            while conn.is_handshaking() {
                let rem = remaining_until(tls_deadline, "TLS handshake timed out")?;
                let _ = tcp.set_read_timeout(rem);
                let _ = tcp.set_write_timeout(rem);
                conn.complete_io(&mut tcp).map_err(|e| {
                    if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                        Error::timeout(format!("TLS handshake timed out for {host}"))
                    } else {
                        Error::connect(format!("TLS handshake failed: {e}"), Some(Box::new(e)))
                    }
                })?;
            }
            let io_rem = remaining_until(overall_deadline, "HTTP request timed out")?;
            let _ = tcp.set_read_timeout(io_rem);
            let _ = tcp.set_write_timeout(io_rem);
            Ok(SyncStream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
        } else {
            let io_rem = remaining_until(overall_deadline, "HTTP request timed out")?;
            let _ = tcp.set_read_timeout(io_rem);
            let _ = tcp.set_write_timeout(io_rem);
            Ok(SyncStream::Plain(tcp))
        }
    }

    fn read_sync_head(
        stream: &mut SyncStream,
        deadline: Option<Instant>,
        read_timeout: Option<Duration>,
    ) -> Result<(StatusCode, HeaderMap, Vec<u8>)> {
        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 4096];

        loop {
            if let Some(end) = find_header_end(&buf) {
                let (status, headers) = parse_response_head(&buf[..end])?;
                let leftover = buf[end..].to_vec();
                if status.is_informational() && status.as_u16() != 101 {
                    buf = leftover;
                    continue;
                }
                return Ok((status, headers, leftover));
            }
            if buf.len() >= MAX_HEADER_BYTES {
                return Err(Error::protocol("HTTP response headers exceeded 64 KiB"));
            }
            let step_dl = min_instant(deadline, read_timeout.map(|d| Instant::now() + d));
            let rem = remaining_until(step_dl, "HTTP response header read timed out")?;
            let _ = stream.set_read_timeout(rem);
            let n = stream.read(&mut tmp).map_err(Error::from_io)?;
            if n == 0 {
                return Err(Error::protocol(
                    "unexpected EOF while reading HTTP response headers",
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    pub enum Body {
        Empty,
        Bytes(Vec<u8>),
        SizedReader {
            reader: Box<dyn io::Read + Send>,
            len: u64,
        },
    }

    impl Body {
        pub fn sized<R: io::Read + Send + 'static>(reader: R, len: u64) -> Self {
            Self::SizedReader {
                reader: Box::new(reader),
                len,
            }
        }

        fn content_length(&self) -> Option<u64> {
            match self {
                Self::Empty => None,
                Self::Bytes(b) => Some(b.len() as u64),
                Self::SizedReader { len, .. } => Some(*len),
            }
        }
    }

    impl From<Vec<u8>> for Body {
        fn from(v: Vec<u8>) -> Self {
            Self::Bytes(v)
        }
    }

    impl From<String> for Body {
        fn from(s: String) -> Self {
            Self::Bytes(s.into_bytes())
        }
    }

    impl From<&'static str> for Body {
        fn from(s: &'static str) -> Self {
            Self::Bytes(s.as_bytes().to_vec())
        }
    }

    impl From<&'static [u8]> for Body {
        fn from(s: &'static [u8]) -> Self {
            Self::Bytes(s.to_vec())
        }
    }

    #[derive(Clone, Debug, Default)]
    pub struct Client {
        config: ClientConfigInner,
    }

    #[derive(Clone, Debug, Default)]
    pub struct ClientBuilder {
        config: ClientConfigInner,
    }

    impl ClientBuilder {
        pub fn timeout(mut self, timeout: Duration) -> Self {
            self.config.timeout = Some(timeout);
            self
        }

        pub fn connect_timeout(mut self, timeout: Duration) -> Self {
            self.config.connect_timeout = Some(timeout);
            self
        }

        pub fn read_timeout(mut self, timeout: Duration) -> Self {
            self.config.read_timeout = Some(timeout);
            self
        }

        pub fn max_response_bytes(mut self, max_bytes: usize) -> Self {
            self.config.max_response_bytes = max_bytes;
            self
        }

        pub fn redirect(mut self, policy: redirect::Policy) -> Self {
            self.config.redirect = policy;
            self
        }

        pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
            self.config.user_agent = ua.into();
            self
        }

        pub fn pool_idle_timeout(self, _timeout: impl Into<Option<Duration>>) -> Self {
            self
        }

        pub fn pool_max_idle_per_host(self, _max: usize) -> Self {
            self
        }

        pub fn tcp_keepalive(self, _keepalive: impl Into<Option<Duration>>) -> Self {
            self
        }

        pub fn no_proxy(self) -> Self {
            self
        }

        pub fn https_only(mut self, enable: bool) -> Self {
            self.config.https_only = enable;
            self
        }

        pub fn use_rustls_tls(self) -> Self {
            self
        }

        pub fn build(self) -> Result<Client> {
            Ok(Client {
                config: self.config,
            })
        }
    }

    impl Client {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn builder() -> ClientBuilder {
            ClientBuilder::default()
        }

        pub fn request(&self, method: Method, url: impl AsRef<str>) -> RequestBuilder {
            RequestBuilder {
                client: self.clone(),
                method,
                url: url.as_ref().to_string(),
                headers: Vec::new(),
                body: Body::Empty,
                timeout: self.config.timeout,
                error: None,
            }
        }

        pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Get, url)
        }

        pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Post, url)
        }

        pub fn put(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Put, url)
        }

        pub fn patch(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Patch, url)
        }

        pub fn delete(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Delete, url)
        }

        pub fn head(&self, url: impl AsRef<str>) -> RequestBuilder {
            self.request(Method::Head, url)
        }
    }

    pub struct RequestBuilder {
        client: Client,
        method: Method,
        url: String,
        headers: Vec<(String, HeaderValue)>,
        body: Body,
        timeout: Option<Duration>,
        error: Option<Error>,
    }

    impl RequestBuilder {
        pub fn header(mut self, name: impl AsRef<str>, value: impl IntoHeaderValue) -> Self {
            self.headers
                .push((name.as_ref().to_string(), value.into_header_value()));
            self
        }

        pub fn bearer_auth(self, token: impl fmt::Display) -> Self {
            self.header(header::AUTHORIZATION, format!("Bearer {token}"))
        }

        pub fn basic_auth(
            self,
            username: impl fmt::Display,
            password: Option<impl fmt::Display>,
        ) -> Self {
            let raw = match password {
                Some(pass) => format!("{username}:{pass}"),
                None => format!("{username}:"),
            };
            let encoded = crate::base64::encode_standard(raw.as_bytes());
            self.header(header::AUTHORIZATION, format!("Basic {encoded}"))
        }

        pub fn query<K: AsRef<str>, V: AsRef<str>>(mut self, params: &[(K, V)]) -> Self {
            if !params.is_empty() {
                let encoded = encode_pairs(params);
                append_query_to_url(&mut self.url, &encoded);
            }
            self
        }

        pub fn form<K: AsRef<str>, V: AsRef<str>>(mut self, params: &[(K, V)]) -> Self {
            let encoded = encode_pairs(params);
            self.body = Body::Bytes(encoded.into_bytes());
            if !self
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(header::CONTENT_TYPE))
            {
                self.headers.push((
                    header::CONTENT_TYPE.to_string(),
                    "application/x-www-form-urlencoded".into_header_value(),
                ));
            }
            self
        }

        pub fn body(mut self, body: impl Into<Body>) -> Self {
            self.body = body.into();
            self
        }

        #[cfg(feature = "http-json")]
        pub fn json<T: automater_json::JsonSerialize + ?Sized>(mut self, value: &T) -> Self {
            match automater_json::to_vec(value) {
                Ok(bytes) => {
                    self.body = Body::Bytes(bytes);
                    if !self
                        .headers
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case(header::CONTENT_TYPE))
                    {
                        self.headers.push((
                            header::CONTENT_TYPE.to_string(),
                            "application/json".into_header_value(),
                        ));
                    }
                }
                Err(err) => {
                    self.error = Some(Error::builder(format!("JSON serialize error: {err}")));
                }
            }
            self
        }

        pub fn timeout(mut self, timeout: Duration) -> Self {
            self.timeout = Some(timeout);
            self
        }

        pub fn send(mut self) -> Result<Response> {
            if let Some(err) = self.error {
                return Err(err);
            }
            let deadline = self.timeout.map(|d| Instant::now() + d);
            let mut current_url = parse_url(&self.url)?;
            validate_http_url(&current_url, self.client.config.https_only, false)?;
            let mut redirects_done = 0usize;

            loop {
                validate_http_url(&current_url, self.client.config.https_only, redirects_done > 0)?;
                let _ = remaining_until(deadline, "HTTP request timed out")?;
                let connect_deadline = min_instant(
                    self.client.config.connect_timeout.map(|c| Instant::now() + c),
                    deadline,
                );

                let mut stream = connect_sync(&current_url, connect_deadline, deadline)?;
                let head = format_request_head(
                    self.method,
                    &current_url,
                    &self.headers,
                    self.body.content_length(),
                    &self.client.config.user_agent,
                )?;
                match &mut self.body {
                    Body::Empty => {
                        write_all_with_deadline(&mut stream, &head, deadline)?;
                    }
                    Body::Bytes(bytes) if bytes.is_empty() => {
                        write_all_with_deadline(&mut stream, &head, deadline)?;
                    }
                    Body::Bytes(bytes) if bytes.len() <= 64 * 1024 => {
                        let mut combined = Vec::with_capacity(head.len() + bytes.len());
                        combined.extend_from_slice(&head);
                        combined.extend_from_slice(bytes);
                        write_all_with_deadline(&mut stream, &combined, deadline)?;
                    }
                    Body::Bytes(bytes) => {
                        write_all_with_deadline(&mut stream, &head, deadline)?;
                        write_all_with_deadline(&mut stream, bytes, deadline)?;
                    }
                    Body::SizedReader { reader, len } => {
                        write_all_with_deadline(&mut stream, &head, deadline)?;
                        let mut remaining_bytes = *len;
                        let mut buf = [0u8; WRITE_CHUNK_BYTES];
                        let mut copied = 0u64;
                        while remaining_bytes > 0 {
                            let _ = remaining_until(deadline, "HTTP request write timed out")?;
                            let to_read = (remaining_bytes as usize).min(buf.len());
                            let n = match reader.read(&mut buf[..to_read]) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(Error::from_io(e)),
                            };
                            write_all_with_deadline(&mut stream, &buf[..n], deadline)?;
                            copied += n as u64;
                            remaining_bytes -= n as u64;
                        }
                        if copied != *len {
                            return Err(Error::protocol(format!(
                                "request body reader ended early ({copied} < {len})"
                            )));
                        }
                    }
                }
                let flush_rem = remaining_until(deadline, "HTTP request write timed out")?;
                let _ = stream.set_write_timeout(flush_rem);
                stream.flush().map_err(Error::from_io)?;

                let (status, headers, leftover) =
                    read_sync_head(&mut stream, deadline, self.client.config.read_timeout)?;

                if is_redirect_status(status) && self.client.config.redirect.max_redirects > 0 {
                    if let Some(loc) = headers.get(header::LOCATION) {
                        if redirects_done >= self.client.config.redirect.max_redirects {
                            return Err(Error::redirect("too many redirects"));
                        }
                        let next_url = current_url
                            .join(loc.value.trim())
                            .map_err(|e| Error::redirect(format!("invalid redirect location: {e}")))?;
                        validate_http_url(&next_url, self.client.config.https_only, true)?;
                        let mut drop_body = false;
                        apply_redirect_transform(
                            status,
                            &current_url,
                            &next_url,
                            &mut self.method,
                            &mut self.headers,
                            &mut drop_body,
                        );
                        if drop_body {
                            self.body = Body::Empty;
                        } else if matches!(self.body, Body::SizedReader { .. }) {
                            return Err(Error::redirect(
                                "cannot replay non-rewindable streaming body across redirect",
                            ));
                        }
                        current_url = next_url;
                        redirects_done += 1;
                        continue;
                    }
                }

                let framing = determine_framing(self.method, status, &headers)?;
                let state = match framing {
                    BodyFraming::Empty => AsyncBodyState::Done,
                    BodyFraming::Fixed(rem) => AsyncBodyState::Fixed { remaining: rem },
                    BodyFraming::Chunked => AsyncBodyState::Chunked(ChunkedState::ReadingSize),
                    BodyFraming::Eof => AsyncBodyState::Eof,
                };

                return Ok(Response {
                    url: current_url,
                    status,
                    headers,
                    stream,
                    buf: leftover,
                    buf_pos: 0,
                    state,
                    deadline,
                    read_timeout: self.client.config.read_timeout,
                    max_response_bytes: self.client.config.max_response_bytes,
                });
            }
        }
    }

    pub struct Response {
        url: Url,
        status: StatusCode,
        headers: HeaderMap,
        stream: SyncStream,
        buf: Vec<u8>,
        buf_pos: usize,
        state: AsyncBodyState,
        deadline: Option<Instant>,
        read_timeout: Option<Duration>,
        max_response_bytes: usize,
    }

    impl Response {
        pub fn status(&self) -> StatusCode {
            self.status
        }

        pub fn headers(&self) -> &HeaderMap {
            &self.headers
        }

        pub fn url(&self) -> &Url {
            &self.url
        }

        pub fn content_length(&self) -> Option<u64> {
            self.headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.value.trim().parse::<u64>().ok())
        }

        pub fn error_for_status(self) -> Result<Self> {
            if self.status.is_client_error() || self.status.is_server_error() {
                Err(Error::from_status(self.status, &self.url))
            } else {
                Ok(self)
            }
        }

        fn fill_buf(&mut self) -> io::Result<usize> {
            let step_dl = min_instant(
                self.deadline,
                self.read_timeout.map(|d| Instant::now() + d),
            );
            if let Some(dl) = step_dl {
                let rem = dl.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "HTTP response timed out"));
                }
                let _ = self.stream.set_read_timeout(Some(rem));
                let _ = self.stream.set_write_timeout(Some(rem));
            }
            if self.buf_pos >= self.buf.len() {
                self.buf.clear();
                self.buf_pos = 0;
            } else if self.buf_pos > 4096 {
                self.buf.drain(..self.buf_pos);
                self.buf_pos = 0;
            }
            let mut tmp = [0u8; 16 * 1024];
            let n = self.stream.read(&mut tmp)?;
            if n > 0 {
                self.buf.extend_from_slice(&tmp[..n]);
            }
            Ok(n)
        }

        fn read_crlf_line(&mut self) -> io::Result<Vec<u8>> {
            loop {
                let slice = &self.buf[self.buf_pos..];
                if let Some(pos) = slice.windows(2).position(|w| w == b"\r\n") {
                    let line = slice[..pos].to_vec();
                    self.buf_pos += pos + 2;
                    return Ok(line);
                }
                if slice.len() > 8192 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "chunked framing line too long",
                    ));
                }
                let n = self.fill_buf()?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF in chunked body",
                    ));
                }
            }
        }

        pub fn bytes(mut self) -> Result<Vec<u8>> {
            if matches!(self.state, AsyncBodyState::Done) {
                return Ok(Vec::new());
            }
            let limit = self.max_response_bytes;
            if let Some(cl) = self.content_length() {
                if cl > limit as u64 {
                    return Err(Error::protocol(format!(
                        "response Content-Length {cl} exceeds max_response_bytes ({limit})"
                    )));
                }
            }
            let mut out = self
                .content_length()
                .and_then(|n| usize::try_from(n.min(4 * 1024 * 1024).min(limit as u64)).ok())
                .map(Vec::with_capacity)
                .unwrap_or_default();
            let mut tmp = [0u8; 16 * 1024];
            loop {
                let n = self.read(&mut tmp).map_err(Error::from_io)?;
                if n == 0 {
                    break;
                }
                if out.len().saturating_add(n) > limit {
                    return Err(Error::protocol(format!(
                        "response body exceeded max_response_bytes ({limit})"
                    )));
                }
                out.extend_from_slice(&tmp[..n]);
            }
            Ok(out)
        }

        pub fn text(self) -> Result<String> {
            let bytes = self.bytes()?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }

        #[cfg(feature = "http-json")]
        pub fn json<T: automater_json::JsonDeserialize>(self) -> Result<T> {
            let bytes = self.bytes()?;
            automater_json::from_slice(&bytes)
                .map_err(|e| Error::decode(format!("JSON decode error: {e}"), Some(Box::new(e))))
        }
    }

    impl io::Read for Response {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            if dst.is_empty() {
                return Ok(0);
            }
            loop {
                match &mut self.state {
                    AsyncBodyState::Done => return Ok(0),
                    AsyncBodyState::Fixed { remaining } => {
                        let rem = *remaining;
                        if rem == 0 {
                            self.state = AsyncBodyState::Done;
                            return Ok(0);
                        }
                        if self.buf_pos >= self.buf.len() {
                            let n = self.fill_buf()?;
                            if n == 0 {
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "unexpected EOF before Content-Length",
                                ));
                            }
                        }
                        let avail = self.buf.len() - self.buf_pos;
                        let take = (avail as u64).min(rem).min(dst.len() as u64) as usize;
                        dst[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
                        self.buf_pos += take;
                        let new_rem = rem - take as u64;
                        if new_rem == 0 {
                            self.state = AsyncBodyState::Done;
                        } else {
                            self.state = AsyncBodyState::Fixed { remaining: new_rem };
                        }
                        return Ok(take);
                    }
                    AsyncBodyState::Eof => {
                        if self.buf_pos >= self.buf.len() {
                            let n = self.fill_buf()?;
                            if n == 0 {
                                self.state = AsyncBodyState::Done;
                                return Ok(0);
                            }
                        }
                        let avail = self.buf.len() - self.buf_pos;
                        let take = avail.min(dst.len());
                        dst[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
                        self.buf_pos += take;
                        return Ok(take);
                    }
                    AsyncBodyState::Chunked(ChunkedState::Done) => {
                        self.state = AsyncBodyState::Done;
                        return Ok(0);
                    }
                    AsyncBodyState::Chunked(ChunkedState::ReadingSize) => {
                        let line = self.read_crlf_line()?;
                        let size = parse_chunk_size_line(&line).map_err(|e| {
                            io::Error::new(io::ErrorKind::InvalidData, e.to_string())
                        })?;
                        if size == 0 {
                            loop {
                                let trailer = self.read_crlf_line()?;
                                if trailer.is_empty() {
                                    break;
                                }
                            }
                            self.state = AsyncBodyState::Chunked(ChunkedState::Done);
                            return Ok(0);
                        }
                        self.state = AsyncBodyState::Chunked(ChunkedState::ReadingData(size));
                    }
                    AsyncBodyState::Chunked(ChunkedState::ReadingData(rem)) => {
                        let rem_val = *rem;
                        if self.buf_pos >= self.buf.len() {
                            let n = self.fill_buf()?;
                            if n == 0 {
                                return Err(io::Error::new(
                                    io::ErrorKind::UnexpectedEof,
                                    "unexpected EOF inside chunk data",
                                ));
                            }
                        }
                        let avail = self.buf.len() - self.buf_pos;
                        let take = avail.min(rem_val).min(dst.len());
                        dst[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
                        self.buf_pos += take;
                        let new_rem = rem_val - take;
                        if new_rem == 0 {
                            self.state = AsyncBodyState::Chunked(ChunkedState::ReadingDataCrLf);
                        } else {
                            self.state = AsyncBodyState::Chunked(ChunkedState::ReadingData(new_rem));
                        }
                        return Ok(take);
                    }
                    AsyncBodyState::Chunked(ChunkedState::ReadingDataCrLf) => {
                        let line = self.read_crlf_line()?;
                        if !line.is_empty() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "expected CRLF after chunk data",
                            ));
                        }
                        self.state = AsyncBodyState::Chunked(ChunkedState::ReadingSize);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Loopback HTTP/1.1 Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn spawn_one_shot(response: Vec<u8>) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(end) = find_header_end(&req) {
                    let head = std::str::from_utf8(&req[..end]).unwrap_or("");
                    let cl: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if req.len() >= end + cl {
                        break;
                    }
                }
            }
            let _ = sock.write_all(&response).await;
            let _ = sock.shutdown().await;
            String::from_utf8_lossy(&req).into_owned()
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[tokio::test]
    async fn async_get_post_headers_auth_query() {
        let (base, handle) = spawn_one_shot(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Echo: yes\r\n\r\nhello".to_vec(),
        )
        .await;

        let client = Client::new();
        let resp = client
            .post(format!("{base}/v1/items"))
            .query(&[("q", "a b"), ("k", "1")])
            .bearer_auth("secret-tok")
            .header("X-Custom", "42")
            .body(b"payload".to_vec())
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get("x-echo").unwrap().to_str().unwrap(), "yes");
        assert_eq!(resp.text().await.unwrap(), "hello");

        let raw_req = handle.await.unwrap();
        assert!(raw_req.starts_with("POST /v1/items?q=a%20b&k=1 HTTP/1.1\r\n"));
        assert!(raw_req.contains("authorization: Bearer secret-tok\r\n"));
        assert!(raw_req.contains("X-Custom: 42\r\n"));
        assert!(raw_req.ends_with("\r\n\r\npayload"));
    }

    #[tokio::test]
    async fn async_chunked_streaming() {
        let body = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
            5\r\nhello\r\n\
            1\r\n \r\n\
            5;ext=1\r\nworld\r\n\
            0\r\n\
            X-Trailer: done\r\n\
            \r\n";
        let (base, _handle) = spawn_one_shot(body.to_vec()).await;

        let mut resp = Client::new().get(format!("{base}/stream")).send().await.unwrap();
        let mut collected = Vec::new();
        let mut chunks = 0usize;
        while let Some(chunk) = resp.chunk().await.unwrap() {
            collected.extend_from_slice(&chunk);
            chunks += 1;
        }
        assert!(chunks >= 1);
        assert_eq!(collected, b"hello world");
    }

    #[tokio::test]
    async fn async_redirects_and_policy_none() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /start ") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n")
                        .await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone")
                        .await;
                }
                let _ = sock.shutdown().await;
            }
        });

        // Default policy follows redirect.
        let resp = Client::new()
            .get(format!("{base}/start"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.url().as_str().ends_with("/final"));
        assert_eq!(resp.text().await.unwrap(), "done");

        // Policy::none() stops at 302.
        let no_redir = Client::builder()
            .redirect(redirect::Policy::none())
            .build()
            .unwrap();
        let resp = no_redir
            .get(format!("{base}/start"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);

        server.await.unwrap();
    }

    #[tokio::test]
    async fn async_status_error_and_timeout() {
        let (base, _h) =
            spawn_one_shot(b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnope".to_vec())
                .await;
        let err = Client::new()
            .get(format!("{base}/missing"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .err()
            .unwrap();
        assert!(err.is_status());
        assert_eq!(err.status(), Some(StatusCode::NOT_FOUND));

        // Slow server triggers timeout.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _slow = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let client = Client::builder()
            .timeout(Duration::from_millis(80))
            .build()
            .unwrap();
        let err = client
            .get(format!("http://127.0.0.1:{}/slow", addr.port()))
            .send()
            .await
            .err()
            .unwrap();
        assert!(err.is_timeout());
    }

    #[test]
    fn blocking_client_get_chunked_and_sized_upload() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(end) = find_header_end(&req) {
                    if req.len() >= end + 9 {
                        break;
                    }
                }
            }
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
            );
            String::from_utf8_lossy(&req).into_owned()
        });

        let cursor = io::Cursor::new(b"123456789".to_vec());
        let mut resp = blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .put(format!("http://127.0.0.1:{}/upload", addr.port()))
            .basic_auth("user", Some("pass"))
            .body(blocking::Body::sized(cursor, 9))
            .send()
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        let mut out = String::new();
        resp.read_to_string(&mut out).unwrap();
        assert_eq!(out, "ok");

        let raw_req = server.join().unwrap();
        assert!(raw_req.starts_with("PUT /upload HTTP/1.1\r\n"));
        assert!(raw_req.contains("Content-Length: 9\r\n"));
        assert!(raw_req.contains("authorization: Basic dXNlcjpwYXNz\r\n"));
        assert!(raw_req.ends_with("\r\n\r\n123456789"));
    }

    #[test]
    fn format_request_head_rejects_crlf_and_control_headers_and_encodes_target() {
        let url = Url::parse("http://example.com/a b/c\r\n?x=1 2\x07é").unwrap();
        let head = format_request_head(Method::Get, &url, &[], None, DEFAULT_USER_AGENT).unwrap();
        let head_str = std::str::from_utf8(&head).unwrap();
        assert!(
            head_str.starts_with("GET /a%20b/c%0D%0A?x=1%202%07%C3%A9 HTTP/1.1\r\n"),
            "got: {head_str:?}"
        );

        let clean_url = Url::parse("http://example.com/ok").unwrap();
        // CRLF in header value
        let err = format_request_head(
            Method::Get,
            &clean_url,
            &[("X-Test".to_string(), "val\r\nX-Injected: evil".into_header_value())],
            None,
            DEFAULT_USER_AGENT,
        )
        .unwrap_err();
        assert!(err.is_builder());

        // Control char (BEL / NUL) in header value
        let err = format_request_head(
            Method::Get,
            &clean_url,
            &[("X-Test".to_string(), "val\x07".into_header_value())],
            None,
            DEFAULT_USER_AGENT,
        )
        .unwrap_err();
        assert!(err.is_builder());

        // CRLF / space / colon in header name
        for bad_name in ["X-Bad\r\nName", "X Bad", "X:Bad", ""] {
            let err = format_request_head(
                Method::Get,
                &clean_url,
                &[(bad_name.to_string(), "ok".into_header_value())],
                None,
                DEFAULT_USER_AGENT,
            )
            .unwrap_err();
            assert!(err.is_builder(), "expected error for header name {bad_name:?}");
        }
    }

    #[test]
    fn p1_14_framing_rejects_conflicting_cl_and_strict_te() {
        // Conflicting Content-Length headers rejected
        let mut h = HeaderMap::new();
        h.append(header::CONTENT_LENGTH, "5");
        h.append(header::CONTENT_LENGTH, "10");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h).is_err());

        // Comma-separated conflicting Content-Length rejected
        let mut h_csv = HeaderMap::new();
        h_csv.append(header::CONTENT_LENGTH, "5, 10");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_csv).is_err());

        // Identical repeated Content-Length accepted
        let mut h_same = HeaderMap::new();
        h_same.append(header::CONTENT_LENGTH, "5");
        h_same.append(header::CONTENT_LENGTH, "5");
        assert_eq!(
            determine_framing(Method::Get, StatusCode::OK, &h_same).unwrap(),
            BodyFraming::Fixed(5)
        );

        // Both Transfer-Encoding and Content-Length rejected
        let mut h_both = HeaderMap::new();
        h_both.append(header::TRANSFER_ENCODING, "chunked");
        h_both.append(header::CONTENT_LENGTH, "5");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_both).is_err());

        // Substring "notchunked" rejected
        let mut h_sub = HeaderMap::new();
        h_sub.append(header::TRANSFER_ENCODING, "notchunked");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_sub).is_err());

        // chunked not final token rejected
        let mut h_order = HeaderMap::new();
        h_order.append(header::TRANSFER_ENCODING, "chunked, gzip");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_order).is_err());

        // duplicate chunked rejected
        let mut h_dup = HeaderMap::new();
        h_dup.append(header::TRANSFER_ENCODING, "chunked, chunked");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_dup).is_err());

        // unsupported transfer coding (gzip, chunked) rejected
        let mut h_gzip = HeaderMap::new();
        h_gzip.append(header::TRANSFER_ENCODING, "gzip, chunked");
        assert!(determine_framing(Method::Get, StatusCode::OK, &h_gzip).is_err());

        // valid identity + final chunked accepted
        let mut h_ok = HeaderMap::new();
        h_ok.append(header::TRANSFER_ENCODING, "identity, chunked");
        assert_eq!(
            determine_framing(Method::Get, StatusCode::OK, &h_ok).unwrap(),
            BodyFraming::Chunked
        );
    }

    #[test]
    fn p1_15_blocking_overall_deadline_bounds_slow_drip_headers() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf);
            // Drip header bytes slowly so per-read timeout would never trigger on its own.
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\n");
            for i in 0..20 {
                std::thread::sleep(Duration::from_millis(30));
                if sock.write_all(format!("X-Drip-{i}: a\r\n").as_bytes()).is_err() {
                    break;
                }
            }
        });

        let start = Instant::now();
        let err = blocking::Client::builder()
            .timeout(Duration::from_millis(120))
            .build()
            .unwrap()
            .get(format!("http://127.0.0.1:{}/drip", addr.port()))
            .send()
            .err()
            .unwrap();
        assert!(err.is_timeout(), "expected timeout error, got: {err}");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "slow-drip header exceeded overall deadline: {:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn p1_16_redirect_enforces_scheme_and_strips_cross_origin_headers() {
        // 1. Cross-origin redirect strips Authorization, Proxy-Authorization, Cookie, and Host
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let target_handle = tokio::spawn(async move {
            let (mut sock, _) = target_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });

        let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        let target_url = format!("http://127.0.0.1:{}/dest", target_addr.port());
        let origin_handle = tokio::spawn(async move {
            let (mut sock, _) = origin_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let resp = Client::new()
            .get(format!("http://127.0.0.1:{}/start", origin_addr.port()))
            .header("Authorization", "Bearer secret")
            .header("Proxy-Authorization", "Basic cHJveHk=")
            .header("Cookie", "sid=abc")
            .header("Host", "custom-origin.example")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        origin_handle.await.unwrap();
        let target_req = target_handle.await.unwrap();
        let lower = target_req.to_ascii_lowercase();
        assert!(!lower.contains("authorization:"), "leaked Authorization: {target_req}");
        assert!(!lower.contains("proxy-authorization:"), "leaked Proxy-Authorization: {target_req}");
        assert!(!lower.contains("cookie:"), "leaked Cookie: {target_req}");
        assert!(!lower.contains("custom-origin.example"), "leaked Host: {target_req}");
        assert!(
            target_req.contains(&format!("Host: 127.0.0.1:{}\r\n", target_addr.port())),
            "expected regenerated Host header, got: {target_req}"
        );

        // 2. Non-HTTP(S) redirect scheme (e.g. ftp://) rejected
        let (base, _h) = spawn_one_shot(
            b"HTTP/1.1 302 Found\r\nLocation: ftp://example.com/file\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        )
        .await;
        let err = Client::new().get(format!("{base}/start")).send().await.err().unwrap();
        assert!(err.is_redirect(), "expected redirect error for ftp://, got: {err}");
    }

    #[test]
    fn p1_17_sized_reader_rejected_on_301_put_and_303_preserves_head() {
        // 1. 301 on PUT with Body::sized must fail with redirect error (cannot replay reader)
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 301 Moved Permanently\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n",
            );
        });
        let err = blocking::Client::new()
            .put(format!("http://127.0.0.1:{}/upload", addr.port()))
            .body(blocking::Body::sized(io::Cursor::new(b"hello".to_vec()), 5))
            .send()
            .err()
            .unwrap();
        assert!(err.is_redirect(), "expected redirect error on 301 PUT sized reader, got: {err}");

        // 2. 303 See Other keeps HEAD as HEAD (RFC 9110 §15.4.4)
        let u1 = Url::parse("http://example.com/a").unwrap();
        let u2 = Url::parse("http://example.com/b").unwrap();
        let mut method = Method::Head;
        let mut headers = Vec::new();
        let mut drop_body = false;
        apply_redirect_transform(
            StatusCode::SEE_OTHER,
            &u1,
            &u2,
            &mut method,
            &mut headers,
            &mut drop_body,
        );
        assert_eq!(method, Method::Head);
    }

    #[tokio::test]
    async fn p1_18_max_response_bytes_caps_buffered_reads() {
        let (base, _h) = spawn_one_shot(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n"
                .to_vec(),
        )
        .await;
        let client = Client::builder().max_response_bytes(8).build().unwrap();
        let resp = client.get(format!("{base}/big")).send().await.unwrap();
        let err = resp.bytes().await.unwrap_err();
        assert!(
            err.to_string().contains("max_response_bytes"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn p2_46_query_inserts_before_fragment() {
        let mut url = "https://example.com/path#section".to_string();
        append_query_to_url(&mut url, "a=1&b=2");
        assert_eq!(url, "https://example.com/path?a=1&b=2#section");

        let mut url2 = "https://example.com/path?x=0#section".to_string();
        append_query_to_url(&mut url2, "a=1");
        assert_eq!(url2, "https://example.com/path?x=0&a=1#section");
    }

    #[tokio::test]
    async fn p1_19_race_cancel_aborts_stalled_send_and_chunk_promptly() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // 1. Stalled send()
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stalled_send = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            cancel_clone.store(true, Ordering::SeqCst);
        });

        let start = Instant::now();
        let res = race_cancel(
            &cancel,
            Client::new()
                .get(format!("http://127.0.0.1:{}/hang", addr.port()))
                .send(),
        )
        .await;
        assert!(res.is_none(), "expected race_cancel to abort stalled send()");
        assert!(start.elapsed() < Duration::from_millis(500));

        // 2. Stalled chunk() after headers received
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let _stalled_body = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart")
                .await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        });

        let mut resp = Client::new()
            .get(format!("http://127.0.0.1:{}/body-hang", addr2.port()))
            .send()
            .await
            .unwrap();
        // First chunk ("part") arrives immediately.
        let first = resp.chunk().await.unwrap().unwrap();
        assert_eq!(first, b"part");

        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel2_clone = Arc::clone(&cancel2);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            cancel2_clone.store(true, Ordering::SeqCst);
        });
        let start2 = Instant::now();
        let next = race_cancel(&cancel2, resp.chunk()).await;
        assert!(next.is_none(), "expected race_cancel to abort stalled chunk()");
        assert!(start2.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn p1_13_rejects_unsupported_transfer_encoding_codings() {
        for bad in ["gzip, chunked", "deflate, chunked", "br, chunked", "identity", "gzip"] {
            let mut headers = HeaderMap::new();
            headers.insert(header::TRANSFER_ENCODING, bad);
            let err = determine_framing(Method::Get, StatusCode::OK, &headers)
                .expect_err(&format!("expected Transfer-Encoding '{bad}' to be rejected"));
            assert!(
                err.to_string().contains("Transfer-Encoding"),
                "unexpected error for '{bad}': {err}"
            );
        }
        for good in ["chunked", "identity, chunked"] {
            let mut headers = HeaderMap::new();
            headers.insert(header::TRANSFER_ENCODING, good);
            assert_eq!(
                determine_framing(Method::Get, StatusCode::OK, &headers).unwrap(),
                BodyFraming::Chunked
            );
        }
    }

    #[test]
    fn p1_11_blocking_upload_enforces_total_deadline_across_chunks() {
        use std::io::Read;
        use std::net::TcpListener;

        struct SlowReader {
            remaining: usize,
        }
        impl Read for SlowReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.remaining == 0 {
                    return Ok(0);
                }
                std::thread::sleep(Duration::from_millis(35));
                let n = self.remaining.min(buf.len()).min(32 * 1024);
                buf[..n].fill(b'a');
                self.remaining -= n;
                Ok(n)
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                while let Ok(n) = sock.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                }
            }
        });

        let total = 20 * 32 * 1024usize;
        let client = blocking::Client::builder()
            .timeout(Duration::from_millis(120))
            .build()
            .unwrap();
        let start = Instant::now();
        let res = client
            .post(format!("http://127.0.0.1:{}/upload", addr.port()))
            .body(blocking::Body::sized(
                SlowReader { remaining: total },
                total as u64,
            ))
            .send();
        match res {
            Ok(_) => panic!("expected slow upload to fail with deadline timeout"),
            Err(err) => assert!(
                err.is_timeout(),
                "expected timeout error on slow upload, got: {err}"
            ),
        }
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "slow upload exceeded total deadline: {:?}",
            start.elapsed()
        );
        let _ = server.join();
    }

    #[test]
    fn p1_12_dns_pool_handles_repeated_deadlines_without_unbounded_threads() {
        // Resolve localhost repeatedly via the bounded DNS pool with a deadline.
        for _ in 0..24 {
            let addrs = blocking::resolve_addrs_with_deadline(
                "localhost",
                80,
                Some(Instant::now() + Duration::from_secs(2)),
            )
            .expect("localhost resolution via bounded DNS pool");
            assert!(!addrs.is_empty());
        }
        // Already-expired deadline returns timeout immediately without enqueuing.
        let err = blocking::resolve_addrs_with_deadline(
            "localhost",
            80,
            Some(Instant::now() - Duration::from_millis(1)),
        )
        .expect_err("expired deadline must time out");
        assert!(err.is_timeout());
    }

    #[test]
    fn p2_2_bodyless_responses_ignore_large_metadata_content_length() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        for (method, status_line) in [
            ("HEAD", "HTTP/1.1 200 OK"),
            ("GET", "HTTP/1.1 304 Not Modified"),
            ("GET", "HTTP/1.1 204 No Content"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let status_owned = status_line.to_string();
            let server = std::thread::spawn(move || {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf);
                let resp = format!("{status_owned}\r\nContent-Length: 999999999\r\n\r\n");
                let _ = sock.write_all(resp.as_bytes());
            });

            let client = blocking::Client::builder()
                .max_response_bytes(1024)
                .build()
                .unwrap();
            let url = format!("http://127.0.0.1:{}/meta", addr.port());
            let resp = if method == "HEAD" {
                client.head(url).send().unwrap()
            } else {
                client.get(url).send().unwrap()
            };
            let body = resp.bytes().expect("bodyless response with large Content-Length must succeed");
            assert!(body.is_empty());
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn p2_2_async_bodyless_responses_ignore_large_metadata_content_length() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 999999999\r\n\r\n")
                .await;
        });

        let client = Client::builder().max_response_bytes(1024).build().unwrap();
        let resp = client
            .get(format!("http://127.0.0.1:{}/meta", addr.port()))
            .send()
            .await
            .unwrap();
        let body = resp.bytes().await.expect("async 304 with large Content-Length must succeed");
        assert!(body.is_empty());
        server.await.unwrap();
    }
}
