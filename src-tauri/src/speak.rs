// SPDX-License-Identifier: MPL-2.0
//! The local speak endpoint: while talk back is on, a small HTTP server on
//! the loopback address takes what a coding agent's hook sends and hands it
//! to the speech queue. Standard library only.
//!
//! The routes and shapes are what the Automater hook client
//! (`automater_tts.py`) and Lite's loopback server already use:
//! - `GET /health` answers `200 {"ok":true}` without a token, as Lite and
//!   Desktop do.
//! - `POST /speak {text, voice?, volume?, source?, agentId?, requestId?}`
//!   needs `Authorization: Bearer <token>` (else `401`), at most 64 KiB
//!   (else `413`), a non-empty `text` (else `400`), and answers `202` once
//!   the text is queued. A decline is `200 {ok:false, reason, requestId,
//!   redirect:{available:false, reason:"off"}}`, so the client walks on.
//! - Mini has no `/redirect` (no cloud) and no `/reply` (no typed replies):
//!   those, and anything else, are `404 {ok:false, reason:"not_found"}`.
//!
//! Port 45733 when it is free, else one the system picks; the real one goes
//! into `~/.automater/voice/endpoints/mini.json` with a fresh random token,
//! written atomically and readable by the user only, and removed when the
//! endpoint stops. Neither the token nor the spoken text is ever logged.

use serde_json::{json, Value};
use std::{
    fs,
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The port the Automater apps try first.
pub const PREFERRED_PORT: u16 = 45733;
const BODY_LIMIT: usize = 64 * 1024;
const HEADER_LIMIT: usize = 16 * 1024;
/// Lite's cap on one line of speech.
const MAX_TEXT_CHARS: usize = 20_000;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// A request that trickles in slower than this is dropped.
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// Connections handled at once; more are closed at once.
const MAX_CONNECTIONS: usize = 8;
const TOKEN_BYTES: usize = 32;

/// Optional local event classification for the caption.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeKind {
    Agent,
    Message,
    NeedsYou,
    Status,
    News,
}

impl NoticeKind {
    fn from_meta(meta: &Value) -> Self {
        match meta["eventType"].as_str() {
            Some("notification") if matches!(meta["notificationType"].as_str(), Some("permission_prompt" | "idle_prompt")) => Self::NeedsYou,
            Some("notification" | "message") => Self::Message,
            Some("stop" | "subagent-stop" | "status") => Self::Status,
            Some("news") => Self::News,
            _ => Self::Agent,
        }
    }
}

/// One line of speech as the hook sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeakRequest {
    pub text: String,
    pub kind: NoticeKind,
    pub voice: Option<String>,
    /// 0 to 1, when the caller gave one.
    pub volume: Option<f32>,
}

/// Queues a line, or answers why not (the decline's `reason`).
pub type OnSpeak = Arc<dyn Fn(SpeakRequest) -> Result<(), &'static str> + Send + Sync>;

/// Shared 4-option summary receiver preference stored in `~/.automater/voice/receiver.json`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReceiverPreference {
    #[default]
    Auto,
    Mini,
    Lite,
    Desktop,
}

impl ReceiverPreference {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "mini" => Some(Self::Mini),
            "lite" => Some(Self::Lite),
            "desktop" => Some(Self::Desktop),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Mini => "mini",
            Self::Lite => "lite",
            Self::Desktop => "desktop",
        }
    }

    /// Hook probe order for local voice endpoint files under `<automater_home>`.
    pub fn endpoint_files(self) -> [&'static str; 4] {
        match self {
            Self::Mini => [
                "voice/endpoints/mini.json",
                "voice/endpoints/lite.json",
                "voice/endpoints/desktop.json",
                "tts.json",
            ],
            Self::Lite => [
                "voice/endpoints/lite.json",
                "voice/endpoints/mini.json",
                "voice/endpoints/desktop.json",
                "tts.json",
            ],
            Self::Desktop => [
                "voice/endpoints/desktop.json",
                "voice/endpoints/lite.json",
                "voice/endpoints/mini.json",
                "tts.json",
            ],
            Self::Auto => [
                "voice/endpoints/lite.json",
                "voice/endpoints/desktop.json",
                "voice/endpoints/mini.json",
                "tts.json",
            ],
        }
    }
}

/// `~/.automater/voice/endpoints/mini.json`
pub fn endpoint_path(automater_home: &Path) -> PathBuf {
    automater_home.join("voice").join("endpoints").join("mini.json")
}

/// `~/.automater/voice/receiver.json`
pub fn receiver_path(automater_home: &Path) -> PathBuf {
    automater_home.join("voice").join("receiver.json")
}

/// Reads the preferred summary receiver from `<root>/voice/receiver.json`,
/// defaulting cleanly to `"auto"` when missing, unreadable, or corrupt.
pub fn read_receiver_preference(root: &Path) -> String {
    fs::read(receiver_path(root))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(Value::is_object)
        .and_then(|document| document["preferred"].as_str().and_then(ReceiverPreference::parse))
        .unwrap_or_default()
        .as_str()
        .to_string()
}

/// Atomically writes `{"version":1,"preferred":...}` to `<root>/voice/receiver.json`.
pub fn write_receiver_preference(root: &Path, pref: &str) -> Result<(), String> {
    let parsed = ReceiverPreference::parse(pref)
        .ok_or_else(|| "invalid_summary_receiver".to_string())?;
    let document = json!({
        "version": 1,
        "preferred": parsed.as_str(),
    });
    write_endpoint_file(&receiver_path(root), &document)
        .map_err(|error| format!("receiver_not_saved: {error}"))
}

/// A running endpoint. Stopping it (or dropping it) closes the port and
/// removes Mini's endpoint file.
pub struct SpeakServer {
    addr: SocketAddr,
    token: String,
    endpoint_file: PathBuf,
    shutdown: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl SpeakServer {
    /// Binds `127.0.0.1:preferred_port` (the system's pick when that is
    /// taken), writes the endpoint file under `automater_home` and starts
    /// answering. Fails with `talkback_port_unavailable`.
    pub fn start(automater_home: &Path, preferred_port: u16, on_speak: OnSpeak) -> Result<Self, String> {
        let unavailable = |what: &str, error: &dyn std::fmt::Display| {
            eprintln!("[mini] talk back: {what}: {error}");
            "talkback_port_unavailable".to_string()
        };
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, preferred_port)) {
            Ok(listener) => listener,
            Err(error) if error.kind() == ErrorKind::AddrInUse => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .map_err(|error| unavailable("no local port", &error))?,
            Err(error) => return Err(unavailable("no local port", &error)),
        };
        let addr = listener.local_addr().map_err(|error| unavailable("no local port", &error))?;
        let token = random_hex(TOKEN_BYTES).map_err(|error| unavailable("no token", &error))?;
        let endpoint_file = endpoint_path(automater_home);
        write_endpoint_file(&endpoint_file, &endpoint_document(addr.port(), &token))
            .map_err(|error| unavailable("the endpoint file was not written", &error))?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept = {
            let (shutdown, token) = (Arc::clone(&shutdown), token.clone());
            thread::Builder::new()
                .name("mini-speak".into())
                .spawn(move || accept_loop(listener, &token, &on_speak, &shutdown))
        };
        let accept = match accept {
            Ok(accept) => accept,
            Err(error) => {
                remove_if_ours(&endpoint_file, &token);
                return Err(unavailable("no endpoint thread", &error));
            }
        };
        eprintln!("[mini] talk back: listening on {addr}");
        Ok(Self { addr, token, endpoint_file, shutdown, accept: Some(accept) })
    }

    /// `127.0.0.1:45733`
    pub fn address(&self) -> String {
        self.addr.to_string()
    }

    /// Closes the port and removes the endpoint file while it is still Mini's.
    pub fn stop(&mut self) {
        let Some(accept) = self.accept.take() else { return };
        self.shutdown.store(true, Ordering::SeqCst);
        // The accept loop blocks; a connection of our own wakes it.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        let _ = accept.join();
        remove_if_ours(&self.endpoint_file, &self.token);
        eprintln!("[mini] talk back: stopped listening");
    }
}

impl Drop for SpeakServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, token: &str, on_speak: &OnSpeak, shutdown: &AtomicBool) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        // Only this thread adds, so the check cannot race past the cap.
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let (active_done, token, on_speak) = (Arc::clone(&active), token.to_string(), Arc::clone(on_speak));
        let spawned = thread::Builder::new().name("mini-speak-conn".into()).spawn(move || {
            handle(stream, &token, &on_speak);
            active_done.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

enum ReadError {
    TooLarge,
    Bad,
}

fn handle(mut stream: TcpStream, token: &str, on_speak: &OnSpeak) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let (status, body) = match read_request(&mut stream) {
        Ok(request) => route(&request, token, on_speak),
        Err(ReadError::TooLarge) => (413, json!({ "ok": false, "reason": "body_too_large" })),
        Err(ReadError::Bad) => (400, json!({ "ok": false, "reason": "invalid_request" })),
    };
    let _ = write_response(&mut stream, status, &body);
}

fn route(request: &Request, token: &str, on_speak: &OnSpeak) -> (u16, Value) {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/health") => (200, json!({ "ok": true })),
        ("POST", "/speak") => speak(request, token, on_speak),
        // No /redirect and no /reply here: a 404 is the client's "not this
        // app, try the next one".
        _ => (404, json!({ "ok": false, "reason": "not_found" })),
    }
}

fn speak(request: &Request, token: &str, on_speak: &OnSpeak) -> (u16, Value) {
    let invalid = (400, json!({ "ok": false, "reason": "invalid_request" }));
    if !bearer_matches(request.authorization.as_deref(), token) {
        return (401, json!({ "ok": false, "reason": "unauthorized" }));
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else { return invalid };
    if !body.is_object() {
        return invalid;
    }
    let text = body["text"].as_str().map(str::trim).unwrap_or("");
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return invalid;
    }
    let request_id = body["requestId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .map(str::to_string)
        .unwrap_or_else(|| random_hex(16).unwrap_or_default());
    // Mini only plays on this computer's speakers; the client's PulseAudio
    // rung falls through on this, as it does with Lite.
    if body["deliver"] == "caller" {
        return (200, decline("unsupported_deliver", &request_id));
    }
    let line = SpeakRequest {
        text: text.to_string(),
        kind: NoticeKind::from_meta(&body["meta"]),
        voice: body["voice"].as_str().map(str::to_string),
        volume: body["volume"].as_f64().filter(|volume| volume.is_finite()).map(|volume| volume.clamp(0.0, 1.0) as f32),
    };
    match on_speak(line) {
        Ok(()) => (
            202,
            json!({
                "ok": true, "requestId": request_id, "accepted": true,
                "engine": "kokoro-82m", "conversation": { "open": false },
            }),
        ),
        Err(reason) => (200, decline(reason, &request_id)),
    }
}

/// Lite's decline shape; Mini never offers a redirect.
fn decline(reason: &str, request_id: &str) -> Value {
    json!({
        "ok": false, "reason": reason, "requestId": request_id,
        "redirect": { "available": false, "reason": "off" },
    })
}

/// `Bearer <token>`
fn bearer_matches(header: Option<&str>, token: &str) -> bool {
    header.and_then(|value| value.strip_prefix("Bearer ")).is_some_and(|presented| same_token(presented.trim(), token))
}

/// Compared in constant time.
pub(crate) fn same_token(presented: &str, token: &str) -> bool {
    let (presented, expected) = (presented.as_bytes(), token.as_bytes());
    presented.len() == expected.len()
        && presented.iter().zip(expected).fold(0u8, |differ, (a, b)| differ | (a ^ b)) == 0
}

fn read_request(stream: &mut TcpStream) -> Result<Request, ReadError> {
    let started = Instant::now();
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let mut more = |buffer: &mut Vec<u8>| -> Result<(), ReadError> {
        if started.elapsed() > REQUEST_DEADLINE {
            return Err(ReadError::Bad);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => Err(ReadError::Bad),
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                Ok(())
            }
        }
    };
    let header_end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if buffer.len() > HEADER_LIMIT {
            return Err(ReadError::Bad);
        }
        more(&mut buffer)?;
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or("").split_whitespace();
    let method = request_line.next().ok_or(ReadError::Bad)?.to_string();
    let target = request_line.next().ok_or(ReadError::Bad)?;
    let path = target.split('?').next().unwrap_or(target).to_string();
    let (mut authorization, mut content_length) = (None, 0usize);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        match name.trim().to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value.trim().to_string()),
            "content-length" => content_length = value.trim().parse().map_err(|_| ReadError::Bad)?,
            _ => {}
        }
    }
    if content_length > BODY_LIMIT {
        return Err(ReadError::TooLarge);
    }
    let mut body = buffer.split_off(header_end + 4);
    while body.len() < content_length {
        more(&mut body)?;
    }
    body.truncate(content_length);
    Ok(Request { method, path, authorization, body })
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) -> io::Result<()> {
    let body = body.to_string();
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, automater_std::rand::Error> {
    let mut raw = vec![0u8; bytes];
    automater_std::rand::fill_bytes(&mut raw)?;
    Ok(raw.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `VoiceEndpointFileV1` with `app: "mini"` (Mini has no device id).
fn endpoint_document(port: u16, token: &str) -> Value {
    json!({
        "version": 1,
        "app": "mini",
        "url": format!("http://127.0.0.1:{port}"),
        "token": token,
        "pid": std::process::id(),
        "deviceId": "",
        "updatedAt": automater_std::time::OffsetDateTime::now_utc()
            .format(&automater_std::time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    })
}

/// Temp file (readable by the user only on unix), then rename.
pub(crate) fn write_endpoint_file(path: &Path, document: &Value) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("json.tmp-{}-{seq}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options.open(&temp).and_then(|mut file| {
        file.write_all(document.to_string().as_bytes())?;
        file.sync_all()
    });
    written.and_then(|()| fs::rename(&temp, path)).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Removes the endpoint file only while it still holds this run's token.
pub(crate) fn remove_if_ours(path: &Path, token: &str) {
    let ours = fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .is_some_and(|document| document["token"] == token);
    if ours {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use std::sync::Mutex;

    #[test]
    fn caption_labels_require_explicit_local_metadata() {
        assert_eq!(NoticeKind::from_meta(&Value::Null), NoticeKind::Agent);
        assert_eq!(NoticeKind::from_meta(&json!({"eventType": "notification"})), NoticeKind::Message);
        assert_eq!(NoticeKind::from_meta(&json!({"eventType": "notification", "notificationType": "permission_prompt"})), NoticeKind::NeedsYou);
        assert_eq!(NoticeKind::from_meta(&json!({"eventType": "subagent-stop"})), NoticeKind::Status);
        assert_eq!(NoticeKind::from_meta(&json!({"eventType": "news"})), NoticeKind::News);
    }

    /// One raw request to `addr`; the answer's status and JSON body.
    pub(crate) fn exchange(addr: &str, raw: &[u8]) -> (u16, Value) {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        stream.write_all(raw).expect("send");
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        let answer = String::from_utf8_lossy(&answer).into_owned();
        let status = answer.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
        let body = answer.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or("");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    pub(crate) fn post(addr: &str, path: &str, token: Option<&str>, body: &str) -> (u16, Value) {
        let auth = token.map(|token| format!("Authorization: Bearer {token}\r\n")).unwrap_or_default();
        let raw = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        exchange(addr, raw.as_bytes())
    }

    struct Rig {
        scratch: Scratch,
        server: SpeakServer,
        heard: Arc<Mutex<Vec<SpeakRequest>>>,
    }

    impl Rig {
        fn new(label: &str, answer: Result<(), &'static str>) -> Self {
            let scratch = Scratch::new(label);
            let heard = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&heard);
            let on_speak: OnSpeak = Arc::new(move |line| {
                sink.lock().expect("heard").push(line);
                answer
            });
            let server = SpeakServer::start(&scratch.0, 0, on_speak).expect("start");
            Self { scratch, server, heard }
        }

        fn file(&self) -> Value {
            serde_json::from_slice(&fs::read(endpoint_path(&self.scratch.0)).expect("endpoint file")).expect("json")
        }

        fn token(&self) -> String {
            self.file()["token"].as_str().expect("token").to_string()
        }

        fn heard(&self) -> Vec<SpeakRequest> {
            self.heard.lock().expect("heard").clone()
        }
    }

    #[test]
    fn the_endpoint_file_names_the_real_port_and_a_fresh_token_and_goes_on_stop() {
        let mut rig = Rig::new("speak-file", Ok(()));
        let file = rig.file();
        let address = rig.server.address();
        assert!(address.starts_with("127.0.0.1:"));
        assert_eq!(file["version"], 1);
        assert_eq!(file["app"], "mini");
        assert_eq!(file["url"], format!("http://{address}"));
        assert_eq!(file["pid"], std::process::id());
        assert_eq!(file["deviceId"], "");
        assert!(file["updatedAt"].as_str().is_some_and(|at| at.ends_with('Z')));
        let token = rig.token();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(endpoint_path(&rig.scratch.0)).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let dir = endpoint_path(&rig.scratch.0).parent().expect("dir").to_path_buf();
        assert_eq!(fs::read_dir(&dir).expect("dir").count(), 1, "no temp file is left");

        rig.server.stop();
        assert!(!endpoint_path(&rig.scratch.0).exists());
        assert!(TcpStream::connect(&address).is_err(), "the port is closed");

        // A second start gets a new token; a file that is no longer Mini's stays.
        let again = SpeakServer::start(&rig.scratch.0, 0, Arc::new(|_| Ok(()))).expect("restart");
        assert_ne!(rig.token(), token);
        fs::write(endpoint_path(&rig.scratch.0), r#"{"token":"someone-else"}"#).expect("foreign");
        drop(again);
        assert!(endpoint_path(&rig.scratch.0).exists());
    }

    #[test]
    fn a_taken_port_falls_back_to_one_the_system_picks() {
        let scratch = Scratch::new("speak-port");
        let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("occupy");
        let port = taken.local_addr().expect("addr").port();
        let server = SpeakServer::start(&scratch.0, port, Arc::new(|_| Ok(()))).expect("start");
        assert_ne!(server.addr.port(), port);
        assert_eq!(server.addr.ip(), Ipv4Addr::LOCALHOST);
        let file: Value = serde_json::from_slice(&fs::read(endpoint_path(&scratch.0)).expect("file")).expect("json");
        assert_eq!(file["url"], format!("http://127.0.0.1:{}", server.addr.port()));
    }

    #[test]
    fn speak_needs_the_token_and_answers_202_once_queued() {
        let rig = Rig::new("speak-auth", Ok(()));
        let (addr, token) = (rig.server.address(), rig.token());
        let body = r#"{"text":"  Work complete!  ","voice":"bf_emma","volume":1.7,"source":"claude-hook","agentId":"claude-code","requestId":"req-1"}"#;
        assert_eq!(post(&addr, "/speak", None, body), (401, json!({ "ok": false, "reason": "unauthorized" })));
        let wrong = "0".repeat(64);
        assert_eq!(post(&addr, "/speak", Some(&wrong), body).0, 401);
        assert_eq!(post(&addr, "/speak", Some(&token[..63]), body).0, 401);
        assert!(rig.heard().is_empty(), "nothing is queued without the token");

        let (status, answer) = post(&addr, "/speak", Some(&token), body);
        assert_eq!(status, 202);
        assert_eq!(
            answer,
            json!({ "ok": true, "requestId": "req-1", "accepted": true, "engine": "kokoro-82m", "conversation": { "open": false } })
        );
        assert_eq!(
            rig.heard(),
            [SpeakRequest { text: "Work complete!".into(), kind: NoticeKind::Agent, voice: Some("bf_emma".into()), volume: Some(1.0) }]
        );
        // No requestId: one is made up.
        let (status, answer) = post(&addr, "/speak", Some(&token), r#"{"text":"hi"}"#);
        assert_eq!(status, 202);
        assert_eq!(answer["requestId"].as_str().map(str::len), Some(32));
    }

    #[test]
    fn bad_requests_get_lites_codes_and_queue_nothing() {
        let rig = Rig::new("speak-bad", Ok(()));
        let (addr, token) = (rig.server.address(), rig.token());
        for body in ["not json", "[1]", r#"{"text":"   "}"#, r#"{"voice":"af_heart"}"#] {
            assert_eq!(post(&addr, "/speak", Some(&token), body), (400, json!({ "ok": false, "reason": "invalid_request" })), "{body}");
        }
        let long = format!(r#"{{"text":"{}"}}"#, "a".repeat(MAX_TEXT_CHARS + 1));
        assert_eq!(post(&addr, "/speak", Some(&token), &long).0, 400);
        let huge = format!("POST /speak HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n", BODY_LIMIT + 1);
        assert_eq!(exchange(&addr, huge.as_bytes()), (413, json!({ "ok": false, "reason": "body_too_large" })));
        assert_eq!(exchange(&addr, b"\r\n\r\n").0, 400);
        let (status, answer) = post(&addr, "/speak", Some(&token), r#"{"text":"hi","deliver":"caller","requestId":"r"}"#);
        assert_eq!((status, answer["reason"].as_str()), (200, Some("unsupported_deliver")));
        assert!(rig.heard().is_empty());
    }

    #[test]
    fn health_answers_without_a_token_and_redirect_and_reply_are_not_here() {
        let rig = Rig::new("speak-routes", Ok(()));
        let (addr, token) = (rig.server.address(), rig.token());
        let get = |path: &str| exchange(&addr, format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes());
        assert_eq!(get("/health"), (200, json!({ "ok": true })));
        assert_eq!(get("/health?probe=1"), (200, json!({ "ok": true })));
        let not_found = (404, json!({ "ok": false, "reason": "not_found" }));
        assert_eq!(post(&addr, "/redirect", Some(&token), r#"{"text":"hi"}"#), not_found);
        assert_eq!(get("/reply/req-1"), not_found);
        assert_eq!(get("/speak"), not_found);
        assert_eq!(post(&addr, "/", None, "{}"), not_found);
        assert!(rig.heard().is_empty());
    }

    #[test]
    fn a_decline_carries_its_reason_and_no_redirect_offer() {
        let rig = Rig::new("speak-decline", Err("voice_missing"));
        let (status, answer) = post(&rig.server.address(), "/speak", Some(&rig.token()), r#"{"text":"hi","requestId":"req-2"}"#);
        assert_eq!(status, 200);
        assert_eq!(
            answer,
            json!({ "ok": false, "reason": "voice_missing", "requestId": "req-2", "redirect": { "available": false, "reason": "off" } })
        );
    }

    #[test]
    fn connections_past_the_cap_are_closed_at_once() {
        let rig = Rig::new("speak-cap", Ok(()));
        let addr = rig.server.address();
        let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|_| TcpStream::connect(&addr).expect("idle")).collect();
        thread::sleep(Duration::from_millis(200));
        let mut extra = TcpStream::connect(&addr).expect("extra");
        extra.set_read_timeout(Some(Duration::from_secs(2))).expect("timeout");
        let started = Instant::now();
        let mut answer = Vec::new();
        assert_eq!(extra.read_to_end(&mut answer).expect("closed"), 0, "closed without an answer");
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(idle);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let (status, _) = post(&addr, "/speak", Some(&rig.token()), r#"{"text":"hi"}"#);
            if status == 202 {
                break;
            }
            assert!(Instant::now() < deadline, "the endpoint never came back");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn receiver_preference_reads_writes_atomically_and_falls_back_on_missing_or_corrupt() {
        let scratch = Scratch::new("speak-receiver");
        let root = &scratch.0;
        assert_eq!(receiver_path(root), root.join("voice").join("receiver.json"));
        // Missing file -> "auto"
        assert_eq!(read_receiver_preference(root), "auto");

        // All 4 valid preferences round-trip atomically with exact schema.
        for (input, expected) in [
            ("mini", "mini"),
            ("LITE", "lite"),
            (" desktop ", "desktop"),
            ("auto", "auto"),
        ] {
            assert_eq!(write_receiver_preference(root, input), Ok(()));
            assert_eq!(read_receiver_preference(root), expected);
            let doc: Value = serde_json::from_slice(&fs::read(receiver_path(root)).expect("receiver file")).expect("json");
            assert_eq!(doc, json!({ "version": 1, "preferred": expected }));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(receiver_path(root)).expect("meta").permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            let receiver = receiver_path(root);
            let dir = receiver.parent().expect("dir");
            assert_eq!(fs::read_dir(dir).expect("dir").count(), 1, "no leftover temp file");
        }

        // Invalid write is refused and leaves the existing file untouched.
        assert_eq!(write_receiver_preference(root, "mini"), Ok(()));
        assert_eq!(write_receiver_preference(root, "cloud"), Err("invalid_summary_receiver".into()));
        assert_eq!(read_receiver_preference(root), "mini");

        // Corrupt JSON / non-object / unknown preferred value all fall back cleanly to "auto".
        for raw in ["{ torn", "[]", r#"{"version":1,"preferred":"bogus"}"#, r#"{"version":1}"#] {
            fs::write(receiver_path(root), raw).expect("write corrupt");
            assert_eq!(read_receiver_preference(root), "auto", "{raw}");
        }
    }
}
