// SPDX-License-Identifier: Apache-2.0
//! Minimal protocol-v2 tray-control client for apps that project a section into
//! Automater Core's single OS tray icon without taking any closed Core library
//! dependency.
//!
//! Reads `<shared_dir>/tray-control.json` and `<shared_dir>/tray-control-token.json`,
//! authenticates over loopback TCP (`127.0.0.1`), publishes the client's section
//! projection, reports whether Core's tray icon is currently drawn, and forwards
//! incoming `action_request` frames to the caller's callback.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use automater_json::{json, Value};

const DESCRIPTOR_FILE: &str = "tray-control.json";
const TOKEN_FILE: &str = "tray-control-token.json";
const TRAY_CONTROL_CAPABILITY: &str = "tray.control.v1";
const PROTOCOL_VERSION_V2: u8 = 2;
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_POLL: Duration = Duration::from_millis(1_500);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(15);

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(0);
static PROJECTION_REV: AtomicU64 = AtomicU64::new(0);

/// One menu row projected into Core's unified tray.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedMenuItem {
    pub id: String,
    pub label: String,
    pub action: String,
    pub enabled: bool,
}

impl ProjectedMenuItem {
    pub fn action(id: &str, label: &str, action: &str, enabled: bool) -> Self {
        Self {
            id: id.to_string(),
            label: label.to_string(),
            action: action.to_string(),
            enabled,
        }
    }
}

/// Snapshot projected by a v2 tray client (for example `"mini"`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientTrayProjection {
    pub status: String,
    pub title: String,
    pub tooltip: String,
    pub status_text: Option<String>,
    pub menu_items: Vec<ProjectedMenuItem>,
}

/// Validated view of `<shared_dir>/tray-control.json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrayDescriptor {
    pub generation: u64,
    pub port: u16,
    pub lease_expires_at_ms: u64,
    pub icon_drawn: bool,
    pub owner_app: Option<String>,
}

/// Callbacks wired by the host application.
pub struct ProjectorCallbacks {
    pub client_app: String,
    pub build_projection: Arc<dyn Fn() -> ClientTrayProjection + Send + Sync>,
    pub on_action: Arc<dyn Fn(String) + Send + Sync>,
    pub on_linked_drawn: Arc<dyn Fn(bool) + Send + Sync>,
}

/// Handle to stop the background projector loop cleanly on app exit.
pub struct TrayProjectorHandle {
    stop: Arc<AtomicBool>,
}

impl TrayProjectorHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for TrayProjectorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn next_request_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        REQUEST_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// Parse `<shared_dir>/tray-control.json` and check that an active tray owner
/// with a non-expired lease is listening on loopback.
pub fn read_live_descriptor(shared_dir: &Path, current_ms: u64) -> Option<TrayDescriptor> {
    let bytes = fs::read(shared_dir.join(DESCRIPTOR_FILE)).ok()?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let descriptor: Value = automater_json::from_slice(&bytes).ok()?;
    if descriptor["protocolVersion"].as_u64() != Some(1) {
        return None;
    }
    let caps = descriptor["capabilities"].as_array()?;
    if !caps
        .iter()
        .any(|c| c.as_str() == Some(TRAY_CONTROL_CAPABILITY))
    {
        return None;
    }
    if descriptor["owner"].as_str() != Some("lite") {
        return None;
    }
    if descriptor["tokenRef"].as_str() != Some(TOKEN_FILE) {
        return None;
    }
    let transport = descriptor.get("transport")?;
    if transport["kind"].as_str() != Some("tcp") || transport["host"].as_str() != Some("127.0.0.1") {
        return None;
    }
    let port = transport["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)?;
    let generation = descriptor["generation"].as_u64()?;
    let owner_state = descriptor.get("ownerState")?;
    if owner_state["owner"].as_str() != Some("lite")
        || owner_state["generation"].as_u64() != Some(generation)
    {
        return None;
    }
    let lease_expires_at_ms = owner_state["leaseExpiresAtMs"].as_u64()?;
    if lease_expires_at_ms <= current_ms {
        return None;
    }
    let icon_drawn = descriptor["iconDrawn"].as_bool().unwrap_or(true);
    let owner_app = descriptor["ownerApp"].as_str().map(str::to_string);
    Some(TrayDescriptor {
        generation,
        port,
        lease_expires_at_ms,
        icon_drawn,
        owner_app,
    })
}

fn read_token(shared_dir: &Path) -> Option<String> {
    let bytes = fs::read(shared_dir.join(TOKEN_FILE)).ok()?;
    if bytes.len() > 1_024 {
        return None;
    }
    let parsed: Value = automater_json::from_slice(&bytes).ok()?;
    let token = parsed["token"].as_str()?;
    (!token.is_empty() && token.len() <= 512).then(|| token.to_string())
}

fn write_json_line(stream: &mut TcpStream, value: &Value) -> Result<(), String> {
    let mut bytes = automater_json::to_vec(value).map_err(|e| format!("encode json: {e}"))?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err("payload exceeds max tray-control size".to_string());
    }
    bytes.push(b'\n');
    stream
        .write_all(&bytes)
        .and_then(|_| stream.flush())
        .map_err(|e| format!("write tray-control frame: {e}"))
}

fn read_json_line(reader: &mut BufReader<TcpStream>) -> Result<Option<Value>, String> {
    let mut line = Vec::new();
    match reader
        .by_ref()
        .take((MAX_PAYLOAD_BYTES + 1) as u64)
        .read_until(b'\n', &mut line)
    {
        Ok(0) => Err("eof".to_string()),
        Ok(_) => {
            if line.len() > MAX_PAYLOAD_BYTES + 1 || line.last() != Some(&b'\n') {
                return Err("oversized or unterminated frame".to_string());
            }
            let parsed = automater_json::from_slice(&line)
                .map_err(|e| format!("invalid json frame: {e}"))?;
            Ok(Some(parsed))
        }
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(format!("read tray-control frame: {err}")),
    }
}

fn build_projection_frame(
    client_app: &str,
    generation: u64,
    revision: u64,
    projection: &ClientTrayProjection,
    issued_at_ms: u64,
) -> Value {
    let menu_items: Vec<Value> = projection
        .menu_items
        .iter()
        .map(|item| {
            json!({
                "id": item.id,
                "kind": "action",
                "label": item.label,
                "action": item.action,
                "enabled": item.enabled,
                "checked": Value::Null,
            })
        })
        .collect();
    json!({
        "type": "projection",
        "protocolVersion": PROTOCOL_VERSION_V2,
        "requestId": next_request_id(&format!("{client_app}-proj")),
        "issuedAtMs": issued_at_ms,
        "deadlineAtMs": issued_at_ms.saturating_add(5_000),
        "replaySequence": 0,
        "owner": "lite",
        "ownerGeneration": generation,
        "projection": {
            "revision": revision,
            "status": projection.status,
            "title": projection.title,
            "tooltip": projection.tooltip,
            "statusText": projection.status_text,
            "badgeCount": Value::Null,
            "progress": Value::Null,
            "menuItems": menu_items,
        }
    })
}

/// Start the background projector thread. Never blocks the caller.
pub fn start(shared_dir: PathBuf, callbacks: ProjectorCallbacks) -> TrayProjectorHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let _ = std::thread::Builder::new()
        .name(format!("tray-projector-{}", callbacks.client_app))
        .spawn(move || run_loop(&shared_dir, &callbacks, &thread_stop));
    TrayProjectorHandle { stop }
}

fn run_loop(shared_dir: &Path, callbacks: &ProjectorCallbacks, stop: &AtomicBool) {
    let mut backoff = RECONNECT_MIN;
    let mut last_linked_drawn = false;

    let set_linked_drawn = |next: bool, prev: &mut bool| {
        if *prev != next {
            *prev = next;
            (callbacks.on_linked_drawn)(next);
        }
    };

    while !stop.load(Ordering::SeqCst) {
        let Some(descriptor) = read_live_descriptor(shared_dir, now_ms()) else {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            backoff = (backoff * 2).min(RECONNECT_MAX);
            continue;
        };
        let Some(token) = read_token(shared_dir) else {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            backoff = (backoff * 2).min(RECONNECT_MAX);
            continue;
        };

        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, descriptor.port));
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) else {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            backoff = (backoff * 2).min(RECONNECT_MAX);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));

        let hello = json!({
            "type": "hello",
            "protocolVersion": PROTOCOL_VERSION_V2,
            "token": token,
            "clientApp": callbacks.client_app,
        });
        if write_json_line(&mut stream, &hello).is_err() {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            backoff = (backoff * 2).min(RECONNECT_MAX);
            continue;
        }

        let Ok(reader_stream) = stream.try_clone() else {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            continue;
        };
        let mut reader = BufReader::new(reader_stream);
        let ack_ok = match read_json_line(&mut reader) {
            Ok(Some(ack)) => {
                ack["type"].as_str() == Some("hello_ack")
                    && ack["accepted"].as_bool() == Some(true)
                    && ack["protocolVersion"].as_u64() == Some(u64::from(PROTOCOL_VERSION_V2))
            }
            _ => false,
        };
        if !ack_ok {
            set_linked_drawn(false, &mut last_linked_drawn);
            sleep_interruptible(backoff, stop);
            backoff = (backoff * 2).min(RECONNECT_MAX);
            continue;
        }

        backoff = RECONNECT_MIN;
        let _ = reader.get_mut().set_read_timeout(Some(READ_POLL));
        set_linked_drawn(descriptor.icon_drawn, &mut last_linked_drawn);

        let mut last_sent: Option<ClientTrayProjection> = None;
        let generation = descriptor.generation;
        let port = descriptor.port;

        while !stop.load(Ordering::SeqCst) {
            let current = (callbacks.build_projection)();
            if last_sent.as_ref() != Some(&current) {
                let rev = PROJECTION_REV.fetch_add(1, Ordering::Relaxed) + 1;
                let frame = build_projection_frame(
                    &callbacks.client_app,
                    generation,
                    rev,
                    &current,
                    now_ms(),
                );
                if write_json_line(&mut stream, &frame).is_err() {
                    break;
                }
                last_sent = Some(current);
            }

            match read_json_line(&mut reader) {
                Ok(Some(message)) => {
                    if message["type"].as_str() == Some("action_request")
                        && message["ownerGeneration"].as_u64() == Some(generation)
                    {
                        let expired = message["deadlineAtMs"]
                            .as_u64()
                            .is_some_and(|deadline| now_ms() >= deadline);
                        if !expired {
                            if let Some(action) = message["action"].as_str() {
                                (callbacks.on_action)(action.to_string());
                            }
                        }
                    }
                }
                Ok(None) => {
                    // Timeout tick: re-check descriptor for iconDrawn changes or owner turnover.
                    match read_live_descriptor(shared_dir, now_ms()) {
                        Some(fresh) if fresh.generation == generation && fresh.port == port => {
                            set_linked_drawn(fresh.icon_drawn, &mut last_linked_drawn);
                        }
                        _ => break,
                    }
                }
                Err(_) => break,
            }
        }
        set_linked_drawn(false, &mut last_linked_drawn);
    }
    set_linked_drawn(false, &mut last_linked_drawn);
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
    let mut remaining = duration;
    let step = Duration::from_millis(100);
    while !remaining.is_zero() && !stop.load(Ordering::SeqCst) {
        let nap = remaining.min(step);
        std::thread::sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn write_descriptor(dir: &Path, port: u16, generation: u64, icon_drawn: bool) {
        let now = now_ms();
        fs::write(
            dir.join(TOKEN_FILE),
            automater_json::to_vec(&json!({ "token": "test-tray-token-123" })).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(DESCRIPTOR_FILE),
            automater_json::to_vec(&json!({
                "schemaVersion": 1,
                "protocolVersion": 1,
                "capabilities": ["tray.control.v1"],
                "owner": "lite",
                "ownerApp": "core",
                "generation": generation,
                "transport": { "kind": "tcp", "host": "127.0.0.1", "port": port },
                "tokenRef": TOKEN_FILE,
                "iconDrawn": icon_drawn,
                "ownerState": {
                    "owner": "lite",
                    "generation": generation,
                    "updatedAtMs": now,
                    "leaseExpiresAtMs": now + 60_000
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn tray_projector_completes_v2_hello_projects_and_dispatches_actions() {
        let dir = std::env::temp_dir().join(format!(
            "wingsuit-tray-projector-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        write_descriptor(&dir, port, 7, true);

        let (action_tx, action_rx) = mpsc::channel();
        let (drawn_tx, drawn_rx) = mpsc::channel();

        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let hello: Value = automater_json::from_str(&line).unwrap();
            assert_eq!(hello["type"], "hello");
            assert_eq!(hello["protocolVersion"], 2);
            assert_eq!(hello["clientApp"], "mini");
            assert_eq!(hello["token"], "test-tray-token-123");

            let ack = json!({
                "type": "hello_ack",
                "protocolVersion": 2,
                "accepted": true
            });
            write_json_line(&mut sock, &ack).unwrap();

            line.clear();
            reader.read_line(&mut line).unwrap();
            let proj: Value = automater_json::from_str(&line).unwrap();
            assert_eq!(proj["type"], "projection");
            assert_eq!(proj["ownerGeneration"], 7);
            assert_eq!(proj["projection"]["title"], "Automater Mini");

            let now = now_ms();
            let req = json!({
                "type": "action_request",
                "protocolVersion": 2,
                "requestId": "req-1",
                "issuedAtMs": now,
                "deadlineAtMs": now + 5_000,
                "replaySequence": 0,
                "targetOwner": "lite",
                "ownerGeneration": 7,
                "action": "open_mini_wingsuit"
            });
            write_json_line(&mut sock, &req).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });

        let handle = start(
            dir.clone(),
            ProjectorCallbacks {
                client_app: "mini".to_string(),
                build_projection: Arc::new(|| ClientTrayProjection {
                    status: "active".to_string(),
                    title: "Automater Mini".to_string(),
                    tooltip: "Automater Mini".to_string(),
                    status_text: Some("Ready".to_string()),
                    menu_items: vec![ProjectedMenuItem::action(
                        "show-mini",
                        "Show Automater Mini",
                        "show_mini_window",
                        true,
                    )],
                }),
                on_action: Arc::new(move |action| {
                    let _ = action_tx.send(action);
                }),
                on_linked_drawn: Arc::new(move |drawn| {
                    let _ = drawn_tx.send(drawn);
                }),
            },
        );

        assert_eq!(drawn_rx.recv_timeout(Duration::from_secs(4)), Ok(true));
        assert_eq!(
            action_rx.recv_timeout(Duration::from_secs(4)).as_deref(),
            Ok("open_mini_wingsuit")
        );
        handle.stop();
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
