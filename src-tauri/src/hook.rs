// SPDX-License-Identifier: MPL-2.0
//! `automater-mini hook`: the command Mini writes into a project's Claude
//! Code hooks. It reads one hook document on stdin, works out the line the
//! Automater hook client (`automater_tts.py --hook`) would say, and posts it
//! to the first Automater app that accepts, walking the same endpoint files
//! in the same order: Lite, Desktop, Mini, then the legacy `tts.json`.
//!
//! It never opens a window, never prints, never fails the hook (exit 0
//! whatever happens) and never leaves this computer: only loopback
//! addresses are posted to. `AUTOMATER_TTS_DISABLE` turns it off.
//!
//! Not ported from the Python client: the PulseAudio, cloud and offline
//! rungs, typed replies, `AUTOMATER_TTS_URL`, `AUTOMATER_TTS_META`, the WSL
//! profile roots and its Windows dead-pid check.

use crate::paths;
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// Probe order (the client's `ENDPOINT_FILES`).
const ENDPOINT_FILES: [&str; 4] = [
    "voice/endpoints/lite.json",
    "voice/endpoints/desktop.json",
    "voice/endpoints/mini.json",
    "tts.json",
];
/// The client's `AUTOMATER_TTS_TIMEOUT` default, per endpoint.
const TIMEOUT: Duration = Duration::from_secs(2);
/// A hook document is a few KiB; anything past this is not one.
const STDIN_LIMIT: u64 = 1024 * 1024;
const GENERIC_IDLE_MESSAGE: &str = "Claude is waiting for your input";
const COMPLETION_MESSAGES: [&str; 5] = ["Work complete!", "All done!", "Task finished!", "Job complete!", "Ready for next task!"];
/// The client caps every meta value.
const META_CAP: usize = 256;

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// The hook mode, from `main` before anything else starts. Always 0.
pub fn run() -> i32 {
    let mut input = Vec::new();
    let _ = std::io::stdin().take(STDIN_LIMIT).read_to_end(&mut input);
    let env = |key: &str| std::env::var_os(key);
    if let Some(root) = config_root(&env) {
        let pick = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|now| now.subsec_nanos() as usize).unwrap_or(0);
        announce(&input, &root, &env, pick);
    }
    0
}

/// `AUTOMATER_VOICE_CONFIG_DIR`, else `<home>/.automater`.
fn config_root(env: Env) -> Option<PathBuf> {
    if let Some(dir) = env("AUTOMATER_VOICE_CONFIG_DIR").filter(|dir| !dir.to_string_lossy().trim().is_empty()) {
        return Some(PathBuf::from(dir));
    }
    paths::user_home(paths::Os::current(), &env).map(|home| home.join(".automater"))
}

/// Speaks the hook document's line at the first endpoint under `root` that
/// accepts; the accepting URL, if any. `pick` chooses the Stop line.
pub(crate) fn announce(input: &[u8], root: &Path, env: Env, pick: usize) -> Option<String> {
    let hook: Value = serde_json::from_slice(input).ok().filter(Value::is_object)?;
    let line = spoken_line(&hook, pick)?;
    if truthy(env("AUTOMATER_TTS_DISABLE")) {
        return None;
    }
    let payload = payload(&hook, &line, env).to_string();
    endpoints(root).into_iter().find(|(url, token)| post_speak(url, token, &payload)).map(|(url, _)| url)
}

/// What `automater_tts.py --hook` says for a hook document, if anything: a
/// short completion line for Stop (never the reply), the notification's
/// message (not the idle reminder, sign-in or question dialogs), "Subagent
/// complete" for SubagentStop, and nothing on a Stop re-entered from a stop
/// decision.
pub(crate) fn spoken_line(hook: &Value, pick: usize) -> Option<String> {
    let message = hook["message"].as_str().map(str::trim).unwrap_or("");
    let line = match hook["hook_event_name"].as_str().unwrap_or("") {
        "Notification" => {
            let dialog = matches!(hook["notification_type"].as_str(), Some("auth_success" | "elicitation_dialog"));
            if message == GENERIC_IDLE_MESSAGE || dialog {
                ""
            } else {
                message
            }
        }
        _ if python_truthy(&hook["stop_hook_active"]) => "",
        "Stop" => COMPLETION_MESSAGES[pick % COMPLETION_MESSAGES.len()],
        "SubagentStop" => "Subagent complete",
        _ => message,
    };
    (!line.is_empty()).then(|| line.to_string())
}

/// The client's `/speak` body, without the reply hold (Mini's hook cannot
/// hand a typed reply back).
fn payload(hook: &Value, line: &str, env: Env) -> Value {
    let text = |key: &str| env(key).map(|value| value.to_string_lossy().trim().to_string()).filter(|value| !value.is_empty());
    let capped = |value: &str| value.chars().take(META_CAP).collect::<String>();
    let event_type = match hook["hook_event_name"].as_str() {
        Some("Stop") => "stop",
        Some("SubagentStop") => "subagent-stop",
        Some("Notification") => "notification",
        _ => "manual",
    };
    let role = match text("AUTOMATER_VOICE_ROLE").map(|role| role.to_lowercase()).as_deref() {
        Some(role @ ("child" | "root")) => role.to_string(),
        _ if event_type == "subagent-stop" => "child".into(),
        _ => "root".into(),
    };
    let mut meta = Map::new();
    meta.insert("eventType".into(), event_type.into());
    if event_type == "notification" {
        if let Some(kind @ ("permission_prompt" | "idle_prompt")) = hook["notification_type"].as_str() {
            meta.insert("notificationType".into(), kind.into());
        }
    }
    meta.insert("role".into(), role.into());
    let grant = match text("AUTOMATER_VOICE_SPEAK").map(|grant| grant.to_lowercase()).as_deref() {
        Some("allow" | "on" | "1" | "true" | "yes" | "speak") => Some("allow"),
        Some("deny" | "off" | "0" | "false" | "no" | "silent" | "mute") => Some("deny"),
        _ => None,
    };
    if let Some(grant) = grant {
        meta.insert("speak".into(), grant.into());
    }
    let host = text("WSL_DISTRO_NAME").map(|distro| format!("{distro} (WSL)")).or_else(|| text("COMPUTERNAME")).or_else(|| text("HOSTNAME"));
    let session = hook["session_id"].as_str().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string).or_else(|| text("CLAUDE_CODE_SESSION_ID"));
    let cwd = hook["cwd"].as_str().map(str::trim).filter(|cwd| !cwd.is_empty()).map(str::to_string).or_else(|| {
        std::env::current_dir().ok().map(|dir| dir.to_string_lossy().into_owned())
    });
    for (key, value) in [("host", host), ("sessionId", session), ("cwd", cwd)] {
        if let Some(value) = value {
            meta.insert(key.into(), capped(&value).into());
        }
    }
    let mut body = json!({
        "text": line,
        "source": text("AUTOMATER_AUDIO_SOURCE").unwrap_or_else(|| "claude-hook".into()),
        "requestId": request_id(),
        "meta": meta,
    });
    let agent = text("AGENT_ID").or_else(|| text("AUTOMATER_TTS_AGENT")).or_else(|| truthy(env("CLAUDECODE")).then(|| "claude-code".into()));
    if let Some(agent) = agent {
        body["agentId"] = agent.chars().take(256).collect::<String>().into();
    }
    if let Some(voice) = text("AUTOMATER_VOICE_NAME") {
        body["voice"] = voice.chars().take(64).collect::<String>().into();
    }
    body
}

/// A uuid4, as the client sends, so receivers can dedupe across hops.
fn request_id() -> String {
    let mut raw = [0u8; 16];
    if getrandom::getrandom(&mut raw).is_err() {
        return String::new();
    }
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn truthy(value: Option<OsString>) -> bool {
    value.is_some_and(|value| matches!(value.to_string_lossy().trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Python's truth for a JSON value, as `if data.get(...)` reads it.
fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `(url, token)` from each endpoint file in probe order, skipping the
/// unreadable ones and repeated URLs.
pub(crate) fn endpoints(root: &Path) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for file in ENDPOINT_FILES {
        let Some(document) = fs::read(root.join(file)).ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()) else {
            continue;
        };
        let url = document["url"].as_str().unwrap_or("").trim().trim_end_matches('/').to_string();
        if url.is_empty() || found.iter().any(|(seen, _)| *seen == url) {
            continue;
        }
        found.push((url, document["token"].as_str().unwrap_or("").trim().to_string()));
    }
    found
}

/// A loopback `http://host:port[/base]` as an address and a base path.
fn loopback(url: &str) -> Option<(SocketAddr, &str)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, base) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    let (host, port) = authority.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let ip = match host {
        "127.0.0.1" | "localhost" => Ipv4Addr::LOCALHOST.into(),
        "[::1]" => Ipv6Addr::LOCALHOST.into(),
        _ => return None,
    };
    Some((SocketAddr::new(ip, port), base))
}

/// POST `{url}/speak`; true when the app took it (2xx and not `ok:false`).
fn post_speak(url: &str, token: &str, payload: &str) -> bool {
    let Some((addr, base)) = loopback(url) else { return false };
    let deadline = Instant::now() + TIMEOUT;
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, TIMEOUT) else { return false };
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let auth = if token.is_empty() { String::new() } else { format!("Authorization: Bearer {token}\r\n") };
    let request = format!(
        "POST {base}/speak HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut answer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => answer.extend_from_slice(&chunk[..read]),
            Err(_) => return false,
        }
        if answer.len() > 64 * 1024 {
            break;
        }
    }
    let answer = String::from_utf8_lossy(&answer);
    let status: u16 = answer.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    // The body's JSON object, whatever framing came around it.
    let body = answer.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or("");
    let declined = match (body.find('{'), body.rfind('}')) {
        (Some(start), Some(end)) if start < end => {
            serde_json::from_str::<Value>(&body[start..=end]).is_ok_and(|reply| reply["ok"] == false)
        }
        _ => false,
    };
    (200..300).contains(&status) && !declined
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        paths::tests::Scratch,
        speak::{endpoint_path, OnSpeak, SpeakRequest, SpeakServer},
    };
    use std::{
        collections::HashMap,
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs.iter().map(|(key, value)| (key.to_string(), value.into())).collect();
        move |key| map.get(key).cloned()
    }

    fn hook(json: Value) -> Vec<u8> {
        json.to_string().into_bytes()
    }

    #[test]
    fn the_three_events_say_what_the_python_client_says() {
        let stop = json!({
            "session_id": "abc", "hook_event_name": "Stop", "stop_hook_active": false,
            "transcript_path": "/tmp/t.jsonl", "cwd": "/work/shop"
        });
        assert_eq!(spoken_line(&stop, 0).as_deref(), Some("Work complete!"));
        assert_eq!(spoken_line(&stop, 6).as_deref(), Some("All done!"));
        assert!((0..5).all(|pick| COMPLETION_MESSAGES.contains(&spoken_line(&stop, pick).expect("line").as_str())));
        assert_eq!(spoken_line(&json!({ "hook_event_name": "Stop", "stop_hook_active": true }), 0), None, "re-entered stop");

        let subagent = json!({ "hook_event_name": "SubagentStop", "stop_hook_active": false });
        assert_eq!(spoken_line(&subagent, 0).as_deref(), Some("Subagent complete"));

        let notification = |message: &str, kind: Option<&str>| {
            let mut hook = json!({ "hook_event_name": "Notification", "message": message });
            if let Some(kind) = kind {
                hook["notification_type"] = kind.into();
            }
            spoken_line(&hook, 0)
        };
        assert_eq!(notification("  Claude needs your permission to use Bash  ", None).as_deref(), Some("Claude needs your permission to use Bash"));
        assert_eq!(notification("Claude is waiting for your input", None), None);
        assert_eq!(notification("Signed in", Some("auth_success")), None);
        assert_eq!(notification("Pick one", Some("elicitation_dialog")), None);
        assert_eq!(notification("   ", None), None);
        assert_eq!(notification("Permission needed", Some("permission_prompt")).as_deref(), Some("Permission needed"));
        assert_eq!(spoken_line(&json!({ "hook_event_name": "Other", "message": "hi" }), 0).as_deref(), Some("hi"));
        assert_eq!(spoken_line(&json!({ "hook_event_name": "Other" }), 0), None);
    }

    /// A stand-in app on a system-picked port: answers every request with
    /// `status` and `body`, recording the request bodies.
    fn fake_app(status: u16, body: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(read) = stream.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let length = head.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    if body.len() >= length {
                        record.lock().expect("seen").push(text);
                        break;
                    }
                }
                let reply = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, seen)
    }

    /// A port nothing listens on.
    fn closed_url() -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        format!("http://{}", listener.local_addr().expect("addr"))
    }

    fn write_endpoint(root: &Path, file: &str, url: &str, token: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("dir")).expect("dir");
        fs::write(path, json!({ "version": 1, "url": url, "token": token }).to_string()).expect("endpoint");
    }

    #[test]
    fn endpoints_are_walked_lite_desktop_mini_legacy_and_the_first_that_accepts_speaks() {
        let scratch = Scratch::new("hook-order");
        let root = scratch.0.join(".automater");
        let (desktop_url, desktop) = fake_app(200, r#"{"ok":false,"reason":"disabled","redirect":{"available":false,"reason":"off"}}"#);
        let (legacy_url, legacy) = fake_app(200, r#"{"ok":true}"#);
        // Lite's file names a dead port: refused, and the walk goes on.
        write_endpoint(&root, "voice/endpoints/lite.json", &closed_url(), "lite-token");
        write_endpoint(&root, "voice/endpoints/desktop.json", &desktop_url, "desktop-token");
        write_endpoint(&root, "tts.json", &legacy_url, "legacy-token");
        // Mini's own endpoint, the real server.
        let heard = Arc::new(Mutex::new(Vec::<SpeakRequest>::new()));
        let sink = Arc::clone(&heard);
        let on_speak: OnSpeak = Arc::new(move |line| {
            sink.lock().expect("heard").push(line);
            Ok(())
        });
        let mini = SpeakServer::start(&root, 0, on_speak).expect("mini");
        assert!(endpoint_path(&root).exists());
        let urls: Vec<String> = endpoints(&root).into_iter().map(|(url, _)| url).collect();
        assert_eq!(urls.len(), 4);
        assert_eq!(urls[1..], [desktop_url.clone(), format!("http://{}", mini.address()), legacy_url.clone()]);

        let env = env_of(&[("CLAUDECODE", "1")]);
        let stop = hook(json!({ "hook_event_name": "Stop", "session_id": "s-1", "cwd": "/work/shop" }));
        assert_eq!(announce(&stop, &root, &env, 1), Some(format!("http://{}", mini.address())));
        assert_eq!(heard.lock().expect("heard").as_slice(), [SpeakRequest { text: "All done!".into(), kind: crate::speak::NoticeKind::Status, voice: None, volume: None }]);
        assert!(legacy.lock().expect("legacy").is_empty(), "the walk stops at the first that accepts");
        let declined = desktop.lock().expect("desktop").clone();
        assert_eq!(declined.len(), 1);
        assert!(declined[0].starts_with("POST /speak HTTP/1.1\r\n"));
        assert!(declined[0].contains("Authorization: Bearer desktop-token\r\n"));
        let body: Value = serde_json::from_str(declined[0].split_once("\r\n\r\n").expect("body").1).expect("json");
        assert_eq!(body["text"], "All done!");
        assert_eq!(body["source"], "claude-hook");
        assert_eq!(body["agentId"], "claude-code");
        assert_eq!(body["meta"]["eventType"], "stop");
        assert_eq!(body["meta"]["role"], "root");
        assert_eq!((body["meta"]["sessionId"].as_str(), body["meta"]["cwd"].as_str()), (Some("s-1"), Some("/work/shop")));
        assert_eq!(body["requestId"].as_str().map(str::len), Some(36));
        assert!(body.get("conversation").is_none(), "no reply hold");

        // A child's line says so, and a closed Mini falls through to the legacy file.
        drop(mini);
        let subagent = hook(json!({ "hook_event_name": "SubagentStop" }));
        assert_eq!(announce(&subagent, &root, &env, 0), Some(legacy_url));
        let sent = legacy.lock().expect("legacy").clone();
        let body: Value = serde_json::from_str(sent[0].split_once("\r\n\r\n").expect("body").1).expect("json");
        assert_eq!((body["text"].as_str(), body["meta"]["role"].as_str()), (Some("Subagent complete"), Some("child")));
    }

    #[test]
    fn the_kill_switch_nothing_to_say_and_a_bad_document_post_nothing() {
        let scratch = Scratch::new("hook-quiet");
        let root = scratch.0.join(".automater");
        let (url, app) = fake_app(202, r#"{"ok":true}"#);
        write_endpoint(&root, "voice/endpoints/lite.json", &url, "token");
        let stop = hook(json!({ "hook_event_name": "Stop" }));
        for off in ["1", "true", "YES", " on "] {
            assert_eq!(announce(&stop, &root, &env_of(&[("AUTOMATER_TTS_DISABLE", off)]), 0), None, "{off}");
        }
        assert_eq!(announce(b"not json", &root, &env_of(&[]), 0), None);
        assert_eq!(announce(b"[]", &root, &env_of(&[]), 0), None);
        assert_eq!(announce(&hook(json!({ "hook_event_name": "Stop", "stop_hook_active": true })), &root, &env_of(&[]), 0), None);
        assert!(app.lock().expect("app").is_empty());
        // The switch off (or unset): it speaks.
        assert_eq!(announce(&stop, &root, &env_of(&[("AUTOMATER_TTS_DISABLE", "0")]), 0), Some(url));
        assert_eq!(app.lock().expect("app").len(), 1);
    }

    #[test]
    fn errors_and_unreadable_files_fall_through_and_only_loopback_is_posted_to() {
        let scratch = Scratch::new("hook-fall-through");
        let root = scratch.0.join(".automater");
        let (broken_url, broken) = fake_app(500, r#"{"ok":true}"#);
        let (good_url, good) = fake_app(200, "not json");
        fs::create_dir_all(root.join("voice/endpoints")).expect("dir");
        fs::write(root.join("voice/endpoints/lite.json"), "{ torn").expect("torn");
        write_endpoint(&root, "voice/endpoints/desktop.json", "http://192.0.2.1:45733", "remote");
        write_endpoint(&root, "voice/endpoints/mini.json", &broken_url, "token");
        write_endpoint(&root, "tts.json", &format!("{good_url}/"), "token");
        let notification = hook(json!({ "hook_event_name": "Notification", "message": "Claude needs your permission" }));
        // A 2xx with an unreadable body counts as spoken, as in the client.
        assert_eq!(announce(&notification, &root, &env_of(&[("AUTOMATER_VOICE_NAME", "bf_emma")]), 0), Some(good_url));
        assert_eq!(broken.lock().expect("broken").len(), 1);
        let sent = good.lock().expect("good").clone();
        let body: Value = serde_json::from_str(sent[0].split_once("\r\n\r\n").expect("body").1).expect("json");
        assert_eq!((body["voice"].as_str(), body["meta"]["eventType"].as_str()), (Some("bf_emma"), Some("notification")));
        assert_eq!(loopback("http://192.0.2.1:45733"), None);
        assert_eq!(loopback("https://127.0.0.1:45733"), None);
        assert!(loopback("http://localhost:45733").is_some() && loopback("http://[::1]:45733").is_some());
    }

    #[test]
    fn the_config_root_is_the_override_or_home_dot_automater() {
        let scratch = Scratch::new("hook-root");
        let home = scratch.0.join("home");
        let home = home.to_str().expect("utf-8");
        let os_home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        assert_eq!(config_root(&env_of(&[(os_home, home)])), Some(Path::new(home).join(".automater")));
        assert_eq!(config_root(&env_of(&[(os_home, home), ("AUTOMATER_VOICE_CONFIG_DIR", "/elsewhere")])), Some(PathBuf::from("/elsewhere")));
        assert_eq!(config_root(&env_of(&[])), None);
    }
}
