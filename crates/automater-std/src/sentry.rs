//! Sentry Envelope v7 JSON crash/event uploader over `automater_std::http`.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use automater_json::{json, Value};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dsn {
    pub scheme: String,
    pub public_key: String,
    pub host: String,
    pub port: Option<u16>,
    pub project_id: String,
    pub envelope_url: String,
}

#[derive(Debug)]
pub struct DsnError(String);

impl fmt::Display for DsnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DsnError {}

impl FromStr for Dsn {
    type Err = DsnError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parsed = crate::url::Url::parse(s).map_err(|e| DsnError(e.to_string()))?;
        let scheme = parsed.scheme().to_string();
        if scheme != "https" && scheme != "http" {
            return Err(DsnError("Sentry DSN scheme must be http or https".into()));
        }
        let public_key = parsed.username().to_string();
        if public_key.is_empty() {
            return Err(DsnError("Sentry DSN missing public key".into()));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| DsnError("Sentry DSN missing host".into()))?
            .to_string();
        let port = parsed.port();
        let project_id = parsed
            .path()
            .trim_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string();
        if project_id.is_empty() {
            return Err(DsnError("Sentry DSN missing project id".into()));
        }
        let port_suffix = port.map(|p| format!(":{p}")).unwrap_or_default();
        let prefix = parsed
            .path()
            .trim_matches('/')
            .strip_suffix(&project_id)
            .unwrap_or("")
            .trim_matches('/');
        let base_path = if prefix.is_empty() {
            format!("/api/{project_id}/envelope/")
        } else {
            format!("/{prefix}/api/{project_id}/envelope/")
        };
        let envelope_url = format!("{scheme}://{host}{port_suffix}{base_path}");
        Ok(Self {
            scheme,
            public_key,
            host,
            port,
            project_id,
            envelope_url,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub function: Option<String>,
    pub filename: Option<String>,
    pub abs_path: Option<String>,
    pub lineno: Option<u64>,
    pub colno: Option<u64>,
    pub in_app: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct Stacktrace {
    pub frames: Vec<Frame>,
}

#[derive(Clone, Debug, Default)]
pub struct ExceptionValue {
    pub ty: String,
    pub value: Option<String>,
    pub stacktrace: Option<Stacktrace>,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub event_id: String,
    pub timestamp: String,
    pub level: Level,
    pub message: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub server_name: Option<String>,
    pub platform: String,
    pub exception: Vec<ExceptionValue>,
    pub extra: BTreeMap<String, Value>,
    pub tags: BTreeMap<String, String>,
}

impl Default for Event {
    fn default() -> Self {
        Self::new()
    }
}

impl Event {
    pub fn new() -> Self {
        Self {
            event_id: generate_event_id(),
            timestamp: crate::time::OffsetDateTime::now_utc()
                .format(&crate::time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
            level: Level::Error,
            message: None,
            release: None,
            environment: None,
            server_name: None,
            platform: "other".into(),
            exception: Vec::new(),
            extra: BTreeMap::new(),
            tags: BTreeMap::new(),
        }
    }
}

pub fn generate_event_id() -> String {
    let bytes = crate::rand::random_array::<16>().unwrap_or([0x42u8; 16]);
    crate::hex::encode(bytes)
}

pub type BeforeSendHook = Arc<dyn Fn(Event) -> Option<Event> + Send + Sync>;

#[derive(Clone)]
pub struct ClientOptions {
    pub dsn: Option<Dsn>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub server_name: Option<String>,
    pub sample_rate: f32,
    pub send_default_pii: bool,
    pub before_send: Option<BeforeSendHook>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientOptions {
    pub fn new() -> Self {
        Self {
            dsn: None,
            release: None,
            environment: None,
            server_name: None,
            sample_rate: 1.0,
            send_default_pii: false,
            before_send: None,
        }
    }

    pub fn release(mut self, release: impl Into<String>) -> Self {
        self.release = Some(release.into());
        self
    }

    pub fn environment(mut self, env: impl Into<String>) -> Self {
        self.environment = Some(env.into());
        self
    }

    pub fn sample_rate(mut self, rate: f32) -> Self {
        self.sample_rate = rate.clamp(0.0, 1.0);
        self
    }

    pub fn send_default_pii(mut self, pii: bool) -> Self {
        self.send_default_pii = pii;
        self
    }

    pub fn before_send<F>(mut self, hook: F) -> Self
    where
        F: Fn(Event) -> Option<Event> + Send + Sync + 'static,
    {
        self.before_send = Some(Arc::new(hook));
        self
    }
}

/// Format a Sentry Envelope v7 payload (`{header}\n{item_header}\n{event_json}\n`).
pub fn encode_envelope_v7(dsn: &Dsn, event: &Event) -> String {
    let env_hdr = json!({
        "event_id": event.event_id,
        "sent_at": event.timestamp,
        "dsn": dsn.envelope_url,
    });
    let mut ev_map = automater_json::Map::new();
    ev_map.insert("event_id".into(), Value::from(event.event_id.as_str()));
    ev_map.insert("timestamp".into(), Value::from(event.timestamp.as_str()));
    ev_map.insert("level".into(), Value::from(event.level.as_str()));
    ev_map.insert("platform".into(), Value::from(event.platform.as_str()));
    if let Some(msg) = &event.message {
        ev_map.insert("message".into(), json!({ "formatted": msg }));
    }
    if let Some(rel) = &event.release {
        ev_map.insert("release".into(), Value::from(rel.as_str()));
    }
    if let Some(env) = &event.environment {
        ev_map.insert("environment".into(), Value::from(env.as_str()));
    }
    if let Some(srv) = &event.server_name {
        ev_map.insert("server_name".into(), Value::from(srv.as_str()));
    }
    if !event.tags.is_empty() {
        let mut t = automater_json::Map::new();
        for (k, v) in &event.tags {
            t.insert(k.clone(), Value::from(v.as_str()));
        }
        ev_map.insert("tags".into(), Value::Object(t));
    }
    if !event.extra.is_empty() {
        let mut x = automater_json::Map::new();
        for (k, v) in &event.extra {
            x.insert(k.clone(), v.clone());
        }
        ev_map.insert("extra".into(), Value::Object(x));
    }
    if !event.exception.is_empty() {
        let vals: Vec<Value> = event
            .exception
            .iter()
            .map(|ex| {
                let mut m = automater_json::Map::new();
                m.insert("type".into(), Value::from(ex.ty.as_str()));
                if let Some(v) = &ex.value {
                    m.insert("value".into(), Value::from(v.as_str()));
                }
                if let Some(st) = &ex.stacktrace {
                    let frames: Vec<Value> = st
                        .frames
                        .iter()
                        .map(|f| {
                            let mut fm = automater_json::Map::new();
                            if let Some(fn_name) = &f.function {
                                fm.insert("function".into(), Value::from(fn_name.as_str()));
                            }
                            if let Some(file) = &f.filename {
                                fm.insert("filename".into(), Value::from(file.as_str()));
                            }
                            if let Some(abs) = &f.abs_path {
                                fm.insert("abs_path".into(), Value::from(abs.as_str()));
                            }
                            if let Some(ln) = f.lineno {
                                fm.insert("lineno".into(), Value::from(ln));
                            }
                            if let Some(in_app) = f.in_app {
                                fm.insert("in_app".into(), Value::from(in_app));
                            }
                            Value::Object(fm)
                        })
                        .collect();
                    m.insert("stacktrace".into(), json!({ "frames": frames }));
                }
                Value::Object(m)
            })
            .collect();
        ev_map.insert("exception".into(), json!({ "values": vals }));
    }

    let ev_json = automater_json::to_string(&Value::Object(ev_map)).unwrap_or_default();
    let item_hdr = json!({
        "type": "event",
        "length": ev_json.len(),
        "content_type": "application/json",
    });
    format!(
        "{}\n{}\n{}\n",
        automater_json::to_string(&env_hdr).unwrap_or_default(),
        automater_json::to_string(&item_hdr).unwrap_or_default(),
        ev_json
    )
}

struct QueueState {
    pending: Vec<(Dsn, String)>,
    in_flight: usize,
    shutdown: bool,
}

pub struct Client {
    options: ClientOptions,
    state: Arc<(Mutex<QueueState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl Client {
    pub fn init(options: ClientOptions) -> Arc<Self> {
        let state = Arc::new((
            Mutex::new(QueueState {
                pending: Vec::new(),
                in_flight: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let state_bg = Arc::clone(&state);
        let worker = if options.dsn.is_some() {
            thread::Builder::new()
                .name("automater-sentry-upload".into())
                .spawn(move || worker_loop(state_bg))
                .ok()
        } else {
            None
        };
        Arc::new(Self {
            options,
            state,
            worker,
        })
    }

    pub fn capture_event(&self, mut event: Event) -> String {
        let Some(dsn) = &self.options.dsn else {
            return event.event_id;
        };
        if self.options.sample_rate <= 0.0 {
            return event.event_id;
        }
        if event.release.is_none() {
            event.release = self.options.release.clone();
        }
        if event.environment.is_none() {
            event.environment = self.options.environment.clone();
        }
        if event.server_name.is_none() {
            event.server_name = self.options.server_name.clone();
        }
        if let Some(hook) = &self.options.before_send {
            match hook(event) {
                Some(e) => event = e,
                None => return String::new(),
            }
        }
        let id = event.event_id.clone();
        let envelope = encode_envelope_v7(dsn, &event);
        let (lock, cv) = &*self.state;
        let mut g = lock.lock().unwrap();
        if g.pending.len() < 64 {
            g.pending.push((dsn.clone(), envelope));
            cv.notify_all();
        }
        id
    }

    pub fn capture_message(&self, msg: &str, level: Level) -> String {
        let mut ev = Event::new();
        ev.level = level;
        ev.message = Some(msg.to_string());
        self.capture_event(ev)
    }

    pub fn flush(&self, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|d| Instant::now() + d);
        let (lock, cv) = &*self.state;
        let mut g = lock.lock().unwrap();
        while !g.pending.is_empty() || g.in_flight > 0 {
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return false;
                    }
                    let (ng, res) = cv.wait_timeout(g, rem).unwrap();
                    g = ng;
                    if res.timed_out() && (!g.pending.is_empty() || g.in_flight > 0) {
                        return false;
                    }
                }
                None => {
                    g = cv.wait(g).unwrap();
                }
            }
        }
        true
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut g = lock.lock().unwrap();
            g.shutdown = true;
            cv.notify_all();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn worker_loop(state: Arc<(Mutex<QueueState>, Condvar)>) {
    let (lock, cv) = &*state;
    loop {
        let next = {
            let mut g = lock.lock().unwrap();
            while g.pending.is_empty() && !g.shutdown {
                g = cv.wait(g).unwrap();
            }
            if g.pending.is_empty() && g.shutdown {
                break;
            }
            let item = g.pending.remove(0);
            g.in_flight += 1;
            item
        };
        send_envelope(&next.0, &next.1);
        let mut g = lock.lock().unwrap();
        g.in_flight = g.in_flight.saturating_sub(1);
        cv.notify_all();
    }
}

#[cfg(feature = "http")]
fn send_envelope(dsn: &Dsn, envelope: &str) {
    let Ok(client) = crate::http::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return;
    };
    let auth = format!(
        "Sentry sentry_version=7, sentry_client=automater-std/0.1, sentry_key={}",
        dsn.public_key
    );
    let _ = client
        .post(&dsn.envelope_url)
        .header("Content-Type", "application/x-sentry-envelope")
        .header("X-Sentry-Auth", auth)
        .body(envelope.as_bytes().to_vec())
        .send();
}

#[cfg(not(feature = "http"))]
fn send_envelope(_dsn: &Dsn, _envelope: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dsn_and_encodes_envelope_v7() {
        let dsn: Dsn = "https://abc123@automater.ai/456789".parse().unwrap();
        assert_eq!(dsn.public_key, "abc123");
        assert_eq!(dsn.project_id, "456789");
        assert_eq!(
            dsn.envelope_url,
            "https://automater.ai/api/456789/envelope/"
        );

        let mut ev = Event::new();
        ev.message = Some("boom".into());
        ev.release = Some("automater@1.0".into());
        let env = encode_envelope_v7(&dsn, &ev);
        let lines: Vec<&str> = env.lines().collect();
        assert_eq!(lines.len(), 3);
        let hdr: Value = automater_json::from_str(lines[0]).unwrap();
        assert_eq!(hdr["dsn"].as_str(), Some(dsn.envelope_url.as_str()));
        let item: Value = automater_json::from_str(lines[1]).unwrap();
        assert_eq!(item["type"].as_str(), Some("event"));
        let body: Value = automater_json::from_str(lines[2]).unwrap();
        assert_eq!(body["message"]["formatted"].as_str(), Some("boom"));
        assert_eq!(body["release"].as_str(), Some("automater@1.0"));
    }
}
