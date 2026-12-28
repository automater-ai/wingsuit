// SPDX-License-Identifier: Apache-2.0
//! Optional, versioned native client. Neither the daemon credential nor a Core
//! library is needed by standalone Mini. No operation is replayed after send.
use automater_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

struct Endpoint {
    path: PathBuf,
    app: &'static str,
}
static ENDPOINT: OnceLock<Endpoint> = OnceLock::new();
static CONTROL: Mutex<Weak<Mutex<Link>>> = Mutex::new(Weak::new());
static MIC: Mutex<Weak<Mutex<Link>>> = Mutex::new(Weak::new());
static LOCAL_TAKES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HISTORY: Mutex<(String, Vec<Value>)> = Mutex::new((String::new(), Vec::new()));
static ONLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const UNAVAILABLE: &str = "Core voice session unavailable. Try again.";
const JOIN: Duration = Duration::from_millis(350);
pub fn configure(shared: &Path, app: &'static str) {
    let _ = ENDPOINT.set(Endpoint {
        path: shared.join("voice-session.json"),
        app,
    });
}
pub fn available() -> bool {
    ONLINE.load(std::sync::atomic::Ordering::Acquire)
}
pub fn recent() -> Vec<Value> {
    HISTORY.lock().unwrap_or_else(|e| e.into_inner()).1.clone()
}

/// Use a content-free presence check until the host has consent to show
/// local screen tasks. Changing to a private target clears this view.
pub fn refresh(include_history: bool) -> bool {
    let since = HISTORY.lock().unwrap_or_else(|e| e.into_inner()).0.clone();
    let status = connect().ok().flatten().and_then(|mut link| {
        let request = if include_history {
            json!({"op":"status","since":since.clone()})
        } else {
            json!({"op":"presence"})
        };
        link.call(request).ok()
    });
    let online = status.is_some();
    let mut old = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if old.0 != since {
        return false;
    }
    let changed = ONLINE.swap(online, std::sync::atomic::Ordering::AcqRel) != online;
    if !include_history || !online {
        *old = Default::default();
        return changed || !since.is_empty();
    }
    if let Some(s) = status {
        if let Some(turns) = s["turns"].as_array() {
            *old = (
                s["revision"].as_str().unwrap_or_default().to_owned(),
                turns.clone(),
            );
            return true;
        }
    }
    changed
}

struct Link(BufReader<TcpStream>);
impl Link {
    fn exchange(&mut self, request: Value) -> Result<Value, String> {
        let bytes = automater_json::to_vec(&request).map_err(|_| UNAVAILABLE)?;
        if bytes.len() >= 24 * 1024 * 1024 {
            return Err("Voice message too long".into());
        }
        let socket = self.0.get_mut();
        socket
            .write_all(&bytes)
            .and_then(|_| socket.write_all(b"\n"))
            .map_err(|_| UNAVAILABLE)?;
        let mut frame = Vec::new();
        self.0
            .by_ref()
            .take(48 * 1024 * 1024)
            .read_until(b'\n', &mut frame)
            .map_err(|_| UNAVAILABLE)?;
        if frame.last() != Some(&b'\n') {
            return Err(UNAVAILABLE.into());
        }
        automater_json::from_slice(&frame).map_err(|_| UNAVAILABLE.to_owned())
    }
    fn call(&mut self, request: Value) -> Result<Value, String> {
        let response = self.exchange(request)?;
        if response["ok"].as_bool() != Some(true) {
            return Err(response["error"].as_str().unwrap_or(UNAVAILABLE).into());
        }
        Ok(response["result"].clone())
    }
    fn speech(&mut self, body: Value) -> Result<Value, String> {
        self.0
            .get_mut()
            .set_read_timeout(Some(Duration::from_secs(120)))
            .map_err(|_| UNAVAILABLE)?;
        let result = self.call(json!({"op":"speech","request":body}));
        let _ = self.0.get_mut().set_read_timeout(Some(JOIN));
        result
    }
}
fn open(endpoint: &Endpoint) -> Result<Option<Link>, String> {
    let raw = match fs::read(&endpoint.path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    let descriptor: Value = automater_json::from_slice(&raw).map_err(|_| UNAVAILABLE)?;
    if descriptor["version"].as_u64() != Some(1) {
        return Ok(None);
    }
    let port = descriptor["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|p| *p > 0)
        .ok_or(UNAVAILABLE)?;
    let ticket = descriptor["ticket"]
        .as_str()
        .filter(|s| s.len() == 64)
        .ok_or(UNAVAILABLE)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let socket = match TcpStream::connect_timeout(&addr, JOIN) {
        Ok(stream) => stream,
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    let _ = socket.set_nodelay(true);
    socket
        .set_read_timeout(Some(JOIN))
        .map_err(|_| UNAVAILABLE)?;
    socket
        .set_write_timeout(Some(Duration::from_secs(3)))
        .map_err(|_| UNAVAILABLE)?;
    let mut link = Link(BufReader::new(socket));
    let reply = link.exchange(
        json!({"command":"voice:session","args":{"version":1,"ticket":ticket,"app":endpoint.app,"pid":std::process::id()}}),
    )?;
    if reply["ok"].as_bool() != Some(true) || reply["version"].as_u64() != Some(1) {
        return Err(UNAVAILABLE.into());
    }
    Ok(Some(link))
}
fn connect() -> Result<Option<Link>, String> {
    match ENDPOINT.get() {
        Some(endpoint) => open(endpoint),
        None => Ok(None),
    }
}
pub struct Lease(Arc<Mutex<Link>>);
impl Lease {
    pub fn finish(
        &self,
        utterance: &str,
        answer: &str,
        mode: &str,
        steps: usize,
        elapsed_ms: f64,
        instant: bool,
    ) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .call(json!({"op":"finish","utterance":utterance,"answer":answer,"mode":mode,"stepCount":steps,"totalMs":elapsed_ms,"usedInstant":instant}))?;
        refresh(true);
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        // Wait for the acknowledgement so an immediate next press cannot
        // race the socket close on another connection.
        if let Ok(mut link) = self.0.lock() {
            let _ = link.call(json!({"op":"release"}));
        }
    }
}
fn acquire(op: &str) -> Result<Option<Lease>, String> {
    let Some(mut link) = connect()? else {
        return if available() {
            Err(UNAVAILABLE.into())
        } else {
            Ok(None)
        };
    };
    link.call(json!({"op":op}))?;
    let lease = Lease(Arc::new(Mutex::new(link)));
    let slot = if op == "wingsuit" { &CONTROL } else { &MIC };
    *slot.lock().map_err(|_| UNAVAILABLE)? = Arc::downgrade(&lease.0);
    Ok(Some(lease))
}
/// Combine Core's newest completed turns with local private/pending results.
/// The host retains its richer metrics for turns it executed itself.
pub fn merge<T: Clone>(
    local: &[T],
    decode: impl Fn(Value) -> Option<T>,
    text: impl Fn(&T) -> &str,
) -> Vec<T> {
    let turns = recent();
    if turns.is_empty() {
        return local.to_vec();
    }
    let mut rows = Vec::new();
    let mut used = vec![false; local.len()];
    for turn in turns {
        if ENDPOINT
            .get()
            .is_some_and(|e| turn["app"].as_str() == Some(e.app))
        {
            if let Some((i, item)) = local
                .iter()
                .enumerate()
                .find(|(i, t)| !used[*i] && Some(text(t)) == turn["utterance"].as_str())
            {
                rows.push(item.clone());
                used[i] = true;
                continue;
            }
        }
        if let Some(item) = decode(turn) {
            rows.push(item)
        }
    }
    let leading = used.iter().position(|v| *v).unwrap_or(0);
    rows.splice(0..0, local[..leading].iter().cloned());
    rows.extend(
        local
            .iter()
            .enumerate()
            .skip(leading)
            .filter(|(i, _)| !used[*i])
            .map(|(_, item)| item.clone()),
    );
    rows.truncate(20);
    rows
}
/// Keep the routing decision for the entire capture. Core coming online
/// mid-take must not redirect a standalone stream, and losing a Core socket
/// must not replay the remaining audio to a new worker.
pub struct Microphone(Option<Lease>);
impl Microphone {
    pub fn shared(&self) -> bool {
        self.0.is_some()
    }
}
impl Drop for Microphone {
    fn drop(&mut self) {
        if !self.shared() {
            LOCAL_TAKES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
}
pub fn microphone() -> Result<Microphone, String> {
    let lease = acquire("mic")?;
    if lease.is_none() {
        LOCAL_TAKES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    Ok(Microphone(lease))
}

/// Called by the existing ownership monitors, never from an audio callback.
/// A busy speech request already has its own timeout and holds the link.
pub fn microphone_lost() -> bool {
    let Some(held) = MIC.lock().ok().and_then(|link| link.upgrade()) else {
        return false;
    };
    let Ok(mut link) = held.try_lock() else {
        return false;
    };
    link.call(json!({"op":"check"})).is_err()
}

pub struct SpeechLink(Arc<Mutex<Link>>);
impl SpeechLink {
    pub fn speech(&self, body: Value) -> Result<Value, String> {
        self.0.lock().map_err(|_| UNAVAILABLE)?.speech(body)
    }
}
pub fn speech_link() -> Result<Option<SpeechLink>, String> {
    if let Some(link) = MIC.lock().map_err(|_| UNAVAILABLE)?.upgrade() {
        return Ok(Some(SpeechLink(link)));
    }
    if LOCAL_TAKES.load(std::sync::atomic::Ordering::Acquire) != 0 {
        return Ok(None);
    }
    Ok(connect()?.map(|link| SpeechLink(Arc::new(Mutex::new(link)))))
}
pub fn wingsuit() -> Result<Option<Lease>, String> {
    acquire("wingsuit")
}
pub(crate) fn controls_screen() -> Option<bool> {
    let held = CONTROL.lock().ok()?.upgrade()?;
    let live = held.lock().ok()?.call(json!({"op":"check"})).is_ok();
    Some(live)
}
