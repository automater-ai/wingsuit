//! Zero-dependency URL parsing, serialization, and form-urlencoded helpers built on `std`.

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

/// Error returned when parsing a URL fails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseError(&'static str);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ParseError {}

/// Parsed host component of a URL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Host<S = String> {
    Domain(S),
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}

/// Compatibility `form_urlencoded` module matching the `url::form_urlencoded` API.
pub mod form_urlencoded {
    use std::borrow::Cow;

    /// Iterator returned by `form_urlencoded::parse`.
    pub struct Parse {
        inner: std::vec::IntoIter<(String, String)>,
    }

    impl Parse {
        pub fn into_owned(self) -> std::vec::IntoIter<(String, String)> {
            self.inner
        }
    }

    impl Iterator for Parse {
        type Item = (Cow<'static, str>, Cow<'static, str>);

        fn next(&mut self) -> Option<Self::Item> {
            self.inner
                .next()
                .map(|(k, v)| (Cow::Owned(k), Cow::Owned(v)))
        }
    }

    /// Parse an `application/x-www-form-urlencoded` byte slice into `(key, value)` pairs.
    pub fn parse(input: &[u8]) -> Parse {
        let s = String::from_utf8_lossy(input);
        Parse {
            inner: super::parse_form_urlencoded(&s).into_iter(),
        }
    }

    /// Percent-encode bytes according to `application/x-www-form-urlencoded`.
    pub fn byte_serialize(input: &[u8]) -> impl Iterator<Item = String> + '_ {
        input.iter().map(|&b| encode_form_byte(b))
    }

    pub(crate) fn encode_form_str(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for &b in input.as_bytes() {
            push_form_byte(&mut out, b);
        }
        out
    }

    fn encode_form_byte(b: u8) -> String {
        let mut s = String::with_capacity(3);
        push_form_byte(&mut s, b);
        s
    }

    fn push_form_byte(out: &mut String, b: u8) {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
}

/// Parsed URL with scheme, optional authority (userinfo, host, port), path, query, and fragment.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Url {
    scheme: String,
    has_authority: bool,
    username: String,
    password: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
    serialized: String,
}

impl Url {
    /// Parse an absolute URL string.
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        let trimmed = input.trim_matches(|c: char| c.is_ascii_control() || c == ' ');
        let colon = trimmed.find(':').ok_or(ParseError("relative URL without a base"))?;
        let scheme_raw = &trimmed[..colon];
        if !is_valid_scheme(scheme_raw) {
            return Err(ParseError("invalid scheme"));
        }
        let scheme = scheme_raw.to_ascii_lowercase();
        let after_colon = &trimmed[colon + 1..];

        // Split fragment first
        let (before_frag, fragment) = match after_colon.split_once('#') {
            Some((b, f)) => (b, Some(f.to_string())),
            None => (after_colon, None),
        };
        // Split query
        let (before_query, query) = match before_frag.split_once('?') {
            Some((b, q)) => (b, Some(percent_encode_request_target(q))),
            None => (before_frag, None),
        };

        let is_special = matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp");

        if let Some(rest) = before_query.strip_prefix("//") {
            let path_start = rest.find('/').unwrap_or(rest.len());
            let authority = &rest[..path_start];
            let raw_path = &rest[path_start..];

            if authority
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            {
                return Err(ParseError("invalid authority character"));
            }

            let (username, password, host_port) = match authority.rsplit_once('@') {
                Some((userinfo, hp)) => match userinfo.split_once(':') {
                    Some((u, p)) => (u.to_string(), Some(p.to_string()), hp),
                    None => (userinfo.to_string(), None, hp),
                },
                None => (String::new(), None, authority),
            };

            let (host, port) = if host_port.is_empty() {
                if is_special {
                    return Err(ParseError("empty host"));
                }
                (None, None)
            } else {
                parse_host_port(host_port, &scheme)?
            };

            let path = if raw_path.is_empty() {
                if is_special {
                    "/".to_string()
                } else {
                    String::new()
                }
            } else {
                percent_encode_request_target(&normalize_dot_segments(raw_path))
            };

            let mut url = Self {
                scheme,
                has_authority: true,
                username,
                password,
                host,
                port,
                path,
                query,
                fragment,
                serialized: String::new(),
            };
            url.rebuild();
            Ok(url)
        } else {
            if is_special {
                return Err(ParseError("missing '//' after special scheme"));
            }
            let mut url = Self {
                scheme,
                has_authority: false,
                username: String::new(),
                password: None,
                host: None,
                port: None,
                path: before_query.to_string(),
                query,
                fragment,
                serialized: String::new(),
            };
            url.rebuild();
            Ok(url)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.serialized
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    pub fn host_str(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub fn host(&self) -> Option<Host<&str>> {
        let h = self.host.as_deref()?;
        if let Some(inner) = h.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Ok(ip) = inner.parse::<Ipv6Addr>() {
                return Some(Host::Ipv6(ip));
            }
        }
        if let Ok(ip) = h.parse::<Ipv4Addr>() {
            return Some(Host::Ipv4(ip));
        }
        Some(Host::Domain(h))
    }

    pub fn set_host(&mut self, host: Option<&str>) -> Result<(), ParseError> {
        let is_special = matches!(self.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp");
        match host {
            None | Some("") => {
                if is_special {
                    return Err(ParseError("empty host"));
                }
                self.host = None;
                self.port = None;
                self.rebuild();
                Ok(())
            }
            Some(h) => {
                if h.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || matches!(b, b'/' | b'?' | b'#')) {
                    return Err(ParseError("invalid host"));
                }
                let normalized = if h.starts_with('[') && h.ends_with(']') {
                    let inner = &h[1..h.len() - 1];
                    inner.parse::<Ipv6Addr>().map_err(|_| ParseError("invalid IPv6 host"))?;
                    h.to_ascii_lowercase()
                } else {
                    h.to_ascii_lowercase()
                };
                self.host = Some(normalized);
                self.has_authority = true;
                self.rebuild();
                Ok(())
            }
        }
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn port_or_known_default(&self) -> Option<u16> {
        self.port.or_else(|| default_port(&self.scheme))
    }

    pub fn origin(&self) -> Origin {
        if matches!(self.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
            if let Some(host) = &self.host {
                let mut s = format!("{}://{}", self.scheme, host);
                if let Some(port) = self.port {
                    s.push(':');
                    s.push_str(&port.to_string());
                }
                return Origin(s);
            }
        }
        Origin("null".to_string())
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn path_segments(&self) -> Option<std::str::Split<'_, char>> {
        if !self.has_authority {
            return None;
        }
        let stripped = self.path.strip_prefix('/').unwrap_or(&self.path);
        Some(stripped.split('/'))
    }

    pub fn set_path(&mut self, path: &str) {
        let encoded = if self.has_authority {
            percent_encode_url_path(path)
        } else {
            percent_encode_url_path(path)
        };
        if self.has_authority && !encoded.is_empty() && !encoded.starts_with('/') {
            self.path = format!("/{encoded}");
        } else if self.has_authority
            && encoded.is_empty()
            && matches!(self.scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp")
        {
            self.path = "/".to_string();
        } else {
            self.path = encoded;
        }
        self.rebuild();
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    pub fn set_query(&mut self, query: Option<&str>) {
        self.query = query.map(percent_encode_url_query);
        self.rebuild();
    }

    /// Returns the HTTP request target (`path` + optional `?query`) with spaces,
    /// control characters, and non-ASCII bytes percent-encoded.
    pub fn request_target(&self) -> String {
        let raw_path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        let encoded_path = percent_encode_request_target(raw_path);
        match self.query.as_deref() {
            Some(q) => format!("{encoded_path}?{}", percent_encode_request_target(q)),
            None => encoded_path,
        }
    }

    pub fn query_pairs(&self) -> impl Iterator<Item = (Cow<'static, str>, Cow<'static, str>)> {
        let q = self.query.as_deref().unwrap_or("");
        parse_form_urlencoded(q)
            .into_iter()
            .map(|(k, v)| (Cow::Owned(k), Cow::Owned(v)))
    }

    pub fn query_pairs_mut(&mut self) -> QueryPairsMut<'_> {
        QueryPairsMut { url: self }
    }

    pub fn path_segments_mut(&mut self) -> Result<PathSegmentsMut<'_>, ()> {
        if self.host.is_none() && !self.path.starts_with('/') {
            return Err(());
        }
        Ok(PathSegmentsMut { url: self })
    }

    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    pub fn set_fragment(&mut self, fragment: Option<&str>) {
        self.fragment = fragment.map(str::to_string);
        self.rebuild();
    }

    /// Convert a `file://` URL to a local filesystem path.
    pub fn to_file_path(&self) -> Result<PathBuf, ()> {
        if self.scheme != "file" {
            return Err(());
        }
        if let Some(host) = &self.host {
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return Err(());
            }
        }
        let decoded = percent_decode_path(&self.path);
        #[cfg(windows)]
        {
            let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
            let bytes = trimmed.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return Ok(PathBuf::from(trimmed.replace('/', "\\")));
            }
            return Err(());
        }
        #[cfg(not(windows))]
        {
            if !decoded.starts_with('/') {
                return Err(());
            }
            Ok(PathBuf::from(decoded))
        }
    }

    /// Convert an absolute filesystem path to a `file://` URL.
    pub fn from_file_path<P: AsRef<Path>>(path: P) -> Result<Self, ()> {
        let path = path.as_ref();
        if !path.is_absolute() {
            return Err(());
        }
        let raw = path.to_str().ok_or(())?;
        let normalized = raw.replace('\\', "/");
        let with_slash = if normalized.starts_with('/') {
            normalized
        } else {
            format!("/{normalized}")
        };
        let encoded = percent_encode_path(&with_slash);
        Self::parse(&format!("file://{encoded}")).map_err(|_| ())
    }

    /// Convert an absolute directory path to a `file://` URL with a trailing slash.
    pub fn from_directory_path<P: AsRef<Path>>(path: P) -> Result<Self, ()> {
        let mut url = Self::from_file_path(path)?;
        if !url.path.ends_with('/') {
            url.path.push('/');
            url.rebuild();
        }
        Ok(url)
    }

    /// Resolve a relative URL reference against this base URL.
    pub fn join(&self, input: &str) -> Result<Self, ParseError> {
        let trimmed = input.trim_matches(|c: char| c.is_ascii_control() || c == ' ');
        if trimmed.is_empty() {
            let mut copy = self.clone();
            copy.fragment = None;
            copy.rebuild();
            return Ok(copy);
        }

        // Check if `input` has a scheme
        if let Some(colon) = trimmed.find(':') {
            let maybe_scheme = &trimmed[..colon];
            if !maybe_scheme.contains('/')
                && !maybe_scheme.contains('?')
                && !maybe_scheme.contains('#')
                && is_valid_scheme(maybe_scheme)
            {
                return Self::parse(trimmed);
            }
        }

        if trimmed.starts_with("//") {
            return Self::parse(&format!("{}:{trimmed}", self.scheme));
        }

        let (before_frag, fragment) = match trimmed.split_once('#') {
            Some((b, f)) => (b, Some(f.to_string())),
            None => (trimmed, None),
        };
        let (rel_path, query) = match before_frag.split_once('?') {
            Some((b, q)) => (b, Some(percent_encode_request_target(q))),
            None => (before_frag, None),
        };

        let mut next = self.clone();
        next.fragment = fragment;

        if rel_path.is_empty() {
            if query.is_some() {
                next.query = query;
            }
        } else if rel_path.starts_with('/') {
            next.path = percent_encode_request_target(&normalize_dot_segments(rel_path));
            next.query = query;
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(idx) => &self.path[..=idx],
                None => "/",
            };
            next.path =
                percent_encode_request_target(&normalize_dot_segments(&format!("{base_dir}{rel_path}")));
            next.query = query;
        }

        next.rebuild();
        Ok(next)
    }

    fn rebuild(&mut self) {
        let mut out = String::new();
        out.push_str(&self.scheme);
        out.push(':');
        if self.has_authority {
            out.push_str("//");
            if !self.username.is_empty() || self.password.is_some() {
                out.push_str(&self.username);
                if let Some(pw) = &self.password {
                    out.push(':');
                    out.push_str(pw);
                }
                out.push('@');
            }
            if let Some(host) = &self.host {
                out.push_str(host);
            }
            if let Some(port) = self.port {
                out.push(':');
                out.push_str(&port.to_string());
            }
        }
        out.push_str(&self.path);
        if let Some(q) = &self.query {
            out.push('?');
            out.push_str(q);
        }
        if let Some(f) = &self.fragment {
            out.push('#');
            out.push_str(f);
        }
        self.serialized = out;
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.serialized)
    }
}

impl From<Url> for String {
    fn from(url: Url) -> String {
        url.serialized
    }
}

impl AsRef<str> for Url {
    fn as_ref(&self) -> &str {
        &self.serialized
    }
}

/// Component boundary index for slicing `Url` (`url[Position::BeforePath..]`),
/// matching `url::Position`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Position {
    BeforeScheme,
    AfterScheme,
    BeforeUsername,
    AfterUsername,
    BeforePassword,
    AfterPassword,
    BeforeHost,
    AfterHost,
    BeforePort,
    AfterPort,
    BeforePath,
    AfterPath,
    BeforeQuery,
    AfterQuery,
    BeforeFragment,
    AfterFragment,
}

impl Url {
    fn position_index(&self, pos: Position) -> usize {
        let scheme_end = self.scheme.len();
        let after_scheme = scheme_end + 1;
        let auth_start = if self.has_authority { after_scheme + 2 } else { after_scheme };
        let user_end = auth_start + self.username.len();
        let pw_start = if self.password.is_some() { user_end + 1 } else { user_end };
        let pw_end = pw_start + self.password.as_ref().map_or(0, String::len);
        let host_start = if self.has_authority && (!self.username.is_empty() || self.password.is_some()) {
            pw_end + 1
        } else {
            auth_start
        };
        let host_end = host_start + self.host.as_ref().map_or(0, String::len);
        let port_start = if self.port.is_some() { host_end + 1 } else { host_end };
        let port_end = port_start + self.port.map_or(0, |p| p.to_string().len());
        let path_start = port_end;
        let path_end = path_start + self.path.len();
        let query_start = if self.query.is_some() { path_end + 1 } else { path_end };
        let query_end = query_start + self.query.as_ref().map_or(0, String::len);
        let frag_start = if self.fragment.is_some() { query_end + 1 } else { query_end };
        let frag_end = frag_start + self.fragment.as_ref().map_or(0, String::len);
        match pos {
            Position::BeforeScheme => 0,
            Position::AfterScheme => scheme_end,
            Position::BeforeUsername => auth_start,
            Position::AfterUsername => user_end,
            Position::BeforePassword => pw_start,
            Position::AfterPassword => pw_end,
            Position::BeforeHost => host_start,
            Position::AfterHost => host_end,
            Position::BeforePort => port_start,
            Position::AfterPort => port_end,
            Position::BeforePath => path_start,
            Position::AfterPath => path_end,
            Position::BeforeQuery => query_start,
            Position::AfterQuery => query_end,
            Position::BeforeFragment => frag_start,
            Position::AfterFragment => frag_end,
        }
    }
}

impl std::ops::Index<std::ops::RangeFrom<Position>> for Url {
    type Output = str;
    fn index(&self, range: std::ops::RangeFrom<Position>) -> &str {
        &self.serialized[self.position_index(range.start)..]
    }
}

impl std::ops::Index<std::ops::RangeTo<Position>> for Url {
    type Output = str;
    fn index(&self, range: std::ops::RangeTo<Position>) -> &str {
        &self.serialized[..self.position_index(range.end)]
    }
}

impl std::ops::Index<std::ops::Range<Position>> for Url {
    type Output = str;
    fn index(&self, range: std::ops::Range<Position>) -> &str {
        &self.serialized[self.position_index(range.start)..self.position_index(range.end)]
    }
}

/// Serialized URL origin matching `url::Origin::ascii_serialization`.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Origin(String);

impl Origin {
    pub fn ascii_serialization(&self) -> String {
        self.0.clone()
    }
}

/// Mutable query-pair builder returned by `Url::query_pairs_mut`.
pub struct QueryPairsMut<'a> {
    url: &'a mut Url,
}

impl<'a> QueryPairsMut<'a> {
    pub fn clear(&mut self) -> &mut Self {
        self.url.query = None;
        self.url.rebuild();
        self
    }

    pub fn append_pair(&mut self, name: &str, value: &str) -> &mut Self {
        let encoded_k = form_urlencoded::encode_form_str(name);
        let encoded_v = form_urlencoded::encode_form_str(value);
        match &mut self.url.query {
            Some(q) if !q.is_empty() => {
                q.push('&');
                q.push_str(&encoded_k);
                q.push('=');
                q.push_str(&encoded_v);
            }
            slot => {
                *slot = Some(format!("{encoded_k}={encoded_v}"));
            }
        }
        self.url.rebuild();
        self
    }

    pub fn extend_pairs<I, K, V>(&mut self, iter: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        for (k, v) in iter {
            self.append_pair(k.as_ref(), v.as_ref());
        }
        self
    }

    pub fn finish(&mut self) -> &mut Url {
        self.url
    }
}

pub struct PathSegmentsMut<'a> {
    url: &'a mut Url,
}

impl<'a> PathSegmentsMut<'a> {
    pub fn clear(&mut self) -> &mut Self {
        self.url.path = "/".to_string();
        self.url.rebuild();
        self
    }

    pub fn pop_if_empty(&mut self) -> &mut Self {
        if self.url.path.len() > 1 && self.url.path.ends_with('/') {
            self.url.path.pop();
            self.url.rebuild();
        }
        self
    }

    pub fn pop(&mut self) -> &mut Self {
        if let Some(pos) = self.url.path.rfind('/') {
            if pos == 0 {
                self.url.path = "/".to_string();
            } else {
                self.url.path.truncate(pos);
            }
            self.url.rebuild();
        }
        self
    }

    pub fn push(&mut self, segment: &str) -> &mut Self {
        let encoded = percent_encode_url_path(segment).replace('/', "%2F");
        if self.url.path == "/" {
            self.url.path.push_str(&encoded);
        } else {
            if !self.url.path.ends_with('/') {
                self.url.path.push('/');
            }
            self.url.path.push_str(&encoded);
        }
        self.url.rebuild();
        self
    }

    pub fn extend<I, S>(&mut self, segments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for s in segments {
            self.push(s.as_ref());
        }
        self
    }
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn parse_host_port(host_port: &str, scheme: &str) -> Result<(Option<String>, Option<u16>), ParseError> {
    let (raw_host, raw_port) = if host_port.starts_with('[') {
        let close = host_port.find(']').ok_or(ParseError("unclosed IPv6 literal"))?;
        let inner = &host_port[1..close];
        let ip: Ipv6Addr = inner.parse().map_err(|_| ParseError("invalid IPv6 address"))?;
        let after = &host_port[close + 1..];
        let port_str = if after.is_empty() {
            None
        } else if let Some(p) = after.strip_prefix(':') {
            Some(p)
        } else {
            return Err(ParseError("invalid characters after IPv6 literal"));
        };
        (format!("[{ip}]"), port_str)
    } else {
        let (h, p) = match host_port.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if h.is_empty() {
            return Err(ParseError("empty host"));
        }
        if h.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'#' | b'/' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'^' | b'|'
                )
        }) {
            return Err(ParseError("invalid host character"));
        }
        let normalized = if let Ok(ip) = h.parse::<Ipv4Addr>() {
            ip.to_string()
        } else {
            h.to_ascii_lowercase()
        };
        (normalized, p)
    };

    let port = match raw_port {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ParseError("invalid port"));
            }
            let parsed = p.parse::<u16>().map_err(|_| ParseError("port out of range"))?;
            if default_port(scheme) == Some(parsed) {
                None
            } else {
                Some(parsed)
            }
        }
    };

    Ok((Some(raw_host), port))
}

fn normalize_dot_segments(path: &str) -> String {
    if !path.contains("/.") && path != "." && path != ".." {
        return path.to_string();
    }
    let leading_slash = path.starts_with('/');
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut out = String::new();
    if leading_slash {
        out.push('/');
    }
    out.push_str(&stack.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Parse an `application/x-www-form-urlencoded` query string (without leading `?`).
///
/// Matches `url::form_urlencoded::parse`: splits on `&`, ignores empty segments,
/// treats `+` as ASCII space, percent-decodes `%XX` sequences, and decodes bytes
/// with `String::from_utf8_lossy`.
pub fn parse_form_urlencoded(query: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = match segment.split_once('=') {
            Some((k, v)) => (k, v),
            None => (segment, ""),
        };
        pairs.push((form_decode(raw_key), form_decode(raw_val)));
    }
    pairs
}

fn form_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encode spaces, ASCII control characters, non-ASCII bytes, and `?`/`#`
/// delimiters so path mutations cannot inject query strings or fragments.
fn percent_encode_url_path(input: &str) -> String {
    if !input
        .bytes()
        .any(|b| b <= 0x20 || b >= 0x7F || b == b'?' || b == b'#')
    {
        return input.to_string();
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b <= 0x20 || b >= 0x7F || b == b'?' || b == b'#' {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Percent-encode spaces, ASCII control characters, non-ASCII bytes, and `#`
/// so query mutations cannot inject a fragment.
fn percent_encode_url_query(input: &str) -> String {
    if !input.bytes().any(|b| b <= 0x20 || b >= 0x7F || b == b'#') {
        return input.to_string();
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b <= 0x20 || b >= 0x7F || b == b'#' {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Percent-encode spaces, ASCII control characters (including CR, LF, NUL, DEL),
/// and non-ASCII bytes so a URL path/query is safe for HTTP/1.1 request lines.
pub(crate) fn percent_encode_request_target(input: &str) -> String {
    if !input.bytes().any(|b| b <= 0x20 || b >= 0x7F) {
        return input.to_string();
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b <= 0x20 || b >= 0x7F {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

fn percent_encode_path(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':')
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Extract the lowercase host from a URL of the form `scheme://[userinfo@]host[:port][/...]`.
///
/// Returns `None` if the URL has no valid scheme, no authority, an empty host,
/// or contains ASCII whitespace/control characters in the authority.
pub fn extract_host(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    if !is_valid_scheme(scheme) {
        return None;
    }

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }

    let host_port = match authority.rsplit_once('@') {
        Some((_, after_at)) => after_at,
        None => authority,
    };
    if host_port.is_empty() {
        return None;
    }

    let host = if host_port.starts_with('[') {
        let close = host_port.find(']')?;
        let after = &host_port[close + 1..];
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        &host_port[..=close]
    } else {
        match host_port.rsplit_once(':') {
            Some((h, port)) => {
                if !port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                h
            }
            None => host_port,
        }
    };

    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_urlencoded_decodes_pairs() {
        let pairs = parse_form_urlencoded("code=abc+123&state=foo%2Fbar%3Dbaz&empty=&flag");
        assert_eq!(
            pairs,
            vec![
                ("code".to_string(), "abc 123".to_string()),
                ("state".to_string(), "foo/bar=baz".to_string()),
                ("empty".to_string(), "".to_string()),
                ("flag".to_string(), "".to_string()),
            ]
        );
        assert!(parse_form_urlencoded("").is_empty());
    }

    #[test]
    fn extract_host_parses_standard_urls() {
        assert_eq!(
            extract_host("https://API.Z.AI/api/anthropic"),
            Some("api.z.ai".to_string())
        );
        assert_eq!(
            extract_host("https://open.bigmodel.cn:443/v1?x=1"),
            Some("open.bigmodel.cn".to_string())
        );
        assert_eq!(
            extract_host("http://user:pass@localhost:8080/path"),
            Some("localhost".to_string())
        );
        assert_eq!(
            extract_host("http://[::1]:8080/path"),
            Some("[::1]".to_string())
        );
        assert_eq!(extract_host("not-a-url"), None);
        assert_eq!(extract_host("https:///no-host"), None);
        assert_eq!(extract_host("https://bad host.com/a"), None);
    }

    #[test]
    fn url_parse_join_and_query_pairs() {
        let mut u = Url::parse("https://Example.COM:443/api/v1/").unwrap();
        assert_eq!(u.scheme(), "https");
        assert_eq!(u.host_str(), Some("example.com"));
        assert_eq!(u.port(), None);
        assert_eq!(u.port_or_known_default(), Some(443));
        assert_eq!(u.as_str(), "https://example.com/api/v1/");

        let joined = u.join("items?limit=10").unwrap();
        assert_eq!(joined.as_str(), "https://example.com/api/v1/items?limit=10");
        assert_eq!(joined.path(), "/api/v1/items");
        assert_eq!(joined.query(), Some("limit=10"));

        u.query_pairs_mut().append_pair("q", "hello world").append_pair("a", "b/c");
        assert_eq!(u.query(), Some("q=hello+world&a=b%2Fc"));

        let v6 = Url::parse("http://[::1]:8080/v1").unwrap();
        assert_eq!(v6.host(), Some(Host::Ipv6(Ipv6Addr::LOCALHOST)));
        assert_eq!(v6.host_str(), Some("[::1]"));

        let file_u = Url::parse("file:///tmp/a%20b.png").unwrap();
        assert_eq!(file_u.scheme(), "file");
        assert_eq!(file_u.path(), "/tmp/a%20b.png");
    }

    #[test]
    fn url_percent_encodes_spaces_controls_and_non_ascii_in_request_target() {
        let u = Url::parse("https://example.com/hello world/café\r\nX-Bad: 1?q=a b\t\0é").unwrap();
        assert_eq!(u.path(), "/hello%20world/caf%C3%A9%0D%0AX-Bad:%201");
        assert_eq!(u.query(), Some("q=a%20b%09%00%C3%A9"));
        let target = u.request_target();
        assert!(!target.contains(' '));
        assert!(!target.contains('\r'));
        assert!(!target.contains('\n'));
        assert!(!target.contains('\0'));
        assert!(target.is_ascii());
        assert_eq!(
            target,
            "/hello%20world/caf%C3%A9%0D%0AX-Bad:%201?q=a%20b%09%00%C3%A9"
        );
    }

    #[test]
    fn set_path_percent_encodes_question_mark_and_hash() {
        let mut u = Url::parse("https://example.com/base?x=1#frag").unwrap();
        u.set_path("/a?b=c#d");
        assert_eq!(u.path(), "/a%3Fb=c%23d");
        assert_eq!(u.query(), Some("x=1"));
        assert_eq!(u.fragment(), Some("frag"));
        assert_eq!(u.as_str(), "https://example.com/a%3Fb=c%23d?x=1#frag");

        // Re-parsing must preserve exact components.
        let reparsed = Url::parse(u.as_str()).unwrap();
        assert_eq!(reparsed.path(), "/a%3Fb=c%23d");
        assert_eq!(reparsed.query(), Some("x=1"));
        assert_eq!(reparsed.fragment(), Some("frag"));
    }
}
