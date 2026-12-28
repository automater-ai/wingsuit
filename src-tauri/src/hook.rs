// SPDX-License-Identifier: MPL-2.0
//! `automater-mini hook`: the command Mini writes into a project's Claude
//! Code hooks. It reads one hook document on stdin, works out the line the
//! Automater hook client (`automater_tts.py --hook`) would say, and posts it
//! to the first Automater app that accepts, walking the same endpoint files
//! in the same order: Lite, Desktop, Mini, then the legacy `tts.json`.
//!
//! It never opens a window, never fails the hook (exit 0 whatever happens)
//! and never leaves this computer: only loopback addresses are posted to.
//! `AUTOMATER_TTS_DISABLE` turns the voice off.
//!
//! A `PermissionRequest` is a question instead: it goes to a running Mini
//! (`answers`), and the person's answer there is printed for Claude, or with
//! `hook codex` for Codex. That is all it ever prints. Without an answer it
//! prints nothing, and the AI's own question decides.
//!
//! Not ported from the Python client: the PulseAudio, cloud and offline
//! rungs, typed replies, `AUTOMATER_TTS_URL`, `AUTOMATER_TTS_META`, the WSL
//! profile roots and its Windows dead-pid check.

use crate::{answers, hooks_installer, paths};
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    fs,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

/// The client's `AUTOMATER_TTS_TIMEOUT` default, per endpoint.
const TIMEOUT: Duration = Duration::from_secs(2);
/// A hook document is a few KiB; anything past this is not one.
const STDIN_LIMIT: u64 = 1024 * 1024;
const GENERIC_IDLE_MESSAGE: &str = "Claude is waiting for your input";
const COMPLETION_MESSAGES: [&str; 5] = ["Work complete!", "All done!", "Task finished!", "Job complete!", "Ready for next task!"];
/// The client caps every meta value.
const META_CAP: usize = 256;

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Seconds to wait where the AI keeps its own question open meanwhile: as
/// long as that takes, but the hook ends by itself.
pub const OPEN_HOLD: u64 = hooks_installer::CLAUDE_TIMEOUT - 60;
/// Seconds to wait where it hides its question until the hook ends.
pub const SHORT_HOLD: u64 = 30;
/// How often a waiting hook looks whether its AI still runs.
const PARENT_POLL: Duration = Duration::from_millis(500);

/// The hook mode, from `main` before anything else starts. Always 0.
/// `hook codex` is what Codex runs, for its questions only.
pub fn run() -> i32 {
    let mut input = Vec::new();
    let _ = std::io::stdin().take(STDIN_LIMIT).read_to_end(&mut input);
    let env = |key: &str| std::env::var_os(key);
    let codex = std::env::args_os().nth(2).is_some_and(|arg| arg == "codex");
    let Some(root) = config_root(&env) else { return 0 };
    let question = serde_json::from_slice::<Value>(&input).ok().filter(|hook| hook["hook_event_name"] == "PermissionRequest");
    if let Some(question) = question {
        ask(&question, codex, &root, &env);
    } else if !codex {
        let pick = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|now| now.subsec_nanos() as usize).unwrap_or(0);
        announce(&input, &root, &env, pick);
    }
    0
}

/// Shows the AI's question in Mini and prints the person's answer. `None`
/// (nothing printed) leaves the question to the AI.
fn ask(hook: &Value, codex: bool, root: &Path, env: Env) -> Option<()> {
    let hold = hold(hook, codex, env)?;
    let parent_runs = parent_watch();
    let project = env("CLAUDE_PROJECT_DIR").filter(|_| !codex).map(|dir| dir.to_string_lossy().into_owned());
    let mut mini = answers::call(root, json!({
        "agent": if codex { "codex" } else { "claude" },
        "project": project,
        // 0: as long as the AI's own question is open.
        "hold": if hold == SHORT_HOLD { hold } else { 0 },
        "document": hook,
    }))?;
    let answer = wait(&mut mini, Duration::from_secs(hold), &parent_runs)?;
    let mut line = decision(hook, codex, &answer)?.to_string();
    line.push('\n');
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(line.as_bytes()).and_then(|()| stdout.flush()).ok()?;
    mini.write_all(b"{\"printed\":true}\n").ok()
}

/// How many seconds to wait for the person; `None` to leave Mini alone.
fn hold(hook: &Value, codex: bool, env: Env) -> Option<u64> {
    // Nobody is asked in this mode, so a hook would only hold it up.
    if hook["permission_mode"] == "dontAsk" {
        return None;
    }
    if codex {
        return Some(SHORT_HOLD);
    }
    match env("CLAUDE_CODE_ENTRYPOINT")?.to_str()? {
        // A terminal hides a background helper's question while a hook runs.
        "cli" if hook["agent_id"].is_string() => Some(SHORT_HOLD),
        "cli" | "claude-desktop" | "claude-vscode" => Some(OPEN_HOLD),
        // `claude -p`, the SDK and whatever comes next: nobody sits there.
        _ => None,
    }
}

/// The answer from Mini; `None` when the time is up, Mini hangs up or the AI
/// is gone.
fn wait(mini: &mut TcpStream, hold: Duration, parent_runs: &dyn Fn() -> bool) -> Option<Value> {
    let until = Instant::now() + hold;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || !parent_runs() {
            return None;
        }
        mini.set_read_timeout(Some(left.min(PARENT_POLL))).ok()?;
        match mini.peek(&mut [0u8; 1]) {
            Ok(0) => return None,
            Ok(_) => return answers::read_line(mini),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(_) => return None,
        }
    }
}

/// What the AI reads. Only a plain yes allows, and Claude wants a plan or a
/// question back with it (Codex takes nothing back).
fn decision(hook: &Value, codex: bool, answer: &Value) -> Option<Value> {
    let decision = if let Some(message) = answer["deny"].as_str() {
        json!({ "behavior": "deny", "message": message })
    } else {
        let mut input = hook["tool_input"].as_object()?.clone();
        let tool = hook["tool_name"].as_str().filter(|_| !codex);
        if tool == Some("AskUserQuestion") {
            input.insert("answers".into(), answer["answers"].as_object()?.clone().into());
        } else if answer["allow"] != true {
            return None;
        }
        match tool {
            Some("AskUserQuestion" | "ExitPlanMode") => json!({ "behavior": "allow", "updatedInput": input }),
            _ => json!({ "behavior": "allow" }),
        }
    };
    Some(json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } }))
}

/// Whether the program that started this hook still runs. Claude leaves its
/// hooks behind when it is killed; the system then hands them to another
/// parent.
#[cfg(unix)]
fn parent_watch() -> impl Fn() -> bool {
    let parent = std::os::unix::process::parent_id();
    move || std::os::unix::process::parent_id() == parent
}

/// Whether the program that started this hook still runs; when the system
/// cannot say, it counts as running and the time limit ends the wait.
#[cfg(windows)]
fn parent_watch() -> impl Fn() -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
            Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        },
    };
    // SAFETY: the snapshot is closed here; the parent's handle stays open for
    // the life of this short program, so its number cannot be given away.
    let parent = unsafe {
        CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok().and_then(|snapshot| {
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
            while more && entry.th32ProcessID != std::process::id() {
                more = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
            more.then(|| OpenProcess(PROCESS_SYNCHRONIZE, false, entry.th32ParentProcessID).ok()).flatten()
        })
    };
    // SAFETY: the handle is the one opened above.
    move || parent.is_none_or(|parent| unsafe { WaitForSingleObject(parent, 0) } != WAIT_OBJECT_0)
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
    if automater_std::rand::fill_bytes(&mut raw).is_err() {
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

/// `(url, token)` from each endpoint file in probe order (ordered by
/// `<root>/voice/receiver.json`), skipping unreadable ones and repeated URLs.
pub(crate) fn endpoints(root: &Path) -> Vec<(String, String)> {
    let pref = crate::speak::ReceiverPreference::parse(&crate::speak::read_receiver_preference(root))
        .unwrap_or_default();
    let mut found: Vec<(String, String)> = Vec::new();
    for file in pref.endpoint_files() {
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
    fn receiver_preference_reorders_endpoints_for_all_four_modes_and_falls_back() {
        use crate::speak::{receiver_path, write_receiver_preference};
        let scratch = Scratch::new("hook-receiver");
        let root = scratch.0.join(".automater");
        let (lite_url, _) = fake_app(202, r#"{"ok":true}"#);
        let (desktop_url, _) = fake_app(202, r#"{"ok":true}"#);
        let (mini_url, _) = fake_app(202, r#"{"ok":true}"#);
        let (legacy_url, _) = fake_app(202, r#"{"ok":true}"#);
        write_endpoint(&root, "voice/endpoints/lite.json", &lite_url, "lite-tok");
        write_endpoint(&root, "voice/endpoints/desktop.json", &desktop_url, "desktop-tok");
        write_endpoint(&root, "voice/endpoints/mini.json", &mini_url, "mini-tok");
        write_endpoint(&root, "tts.json", &legacy_url, "legacy-tok");

        let urls = || endpoints(&root).into_iter().map(|(url, _)| url).collect::<Vec<_>>();
        let stop = hook(json!({ "hook_event_name": "Stop" }));
        let env = env_of(&[]);

        // Missing receiver.json -> auto: lite, desktop, mini, legacy
        assert_eq!(urls(), vec![lite_url.clone(), desktop_url.clone(), mini_url.clone(), legacy_url.clone()]);
        assert_eq!(announce(&stop, &root, &env, 0), Some(lite_url.clone()));

        // "mini" -> mini, lite, desktop, legacy
        write_receiver_preference(&root, "mini").expect("mini");
        assert_eq!(urls(), vec![mini_url.clone(), lite_url.clone(), desktop_url.clone(), legacy_url.clone()]);
        assert_eq!(announce(&stop, &root, &env, 0), Some(mini_url.clone()));

        // "lite" -> lite, mini, desktop, legacy
        write_receiver_preference(&root, "lite").expect("lite");
        assert_eq!(urls(), vec![lite_url.clone(), mini_url.clone(), desktop_url.clone(), legacy_url.clone()]);
        assert_eq!(announce(&stop, &root, &env, 0), Some(lite_url.clone()));

        // "desktop" -> desktop, lite, mini, legacy
        write_receiver_preference(&root, "desktop").expect("desktop");
        assert_eq!(urls(), vec![desktop_url.clone(), lite_url.clone(), mini_url.clone(), legacy_url.clone()]);
        assert_eq!(announce(&stop, &root, &env, 0), Some(desktop_url.clone()));

        // "auto" -> lite, desktop, mini, legacy
        write_receiver_preference(&root, "auto").expect("auto");
        assert_eq!(urls(), vec![lite_url.clone(), desktop_url.clone(), mini_url.clone(), legacy_url.clone()]);

        // Corrupt receiver.json -> falls back cleanly to auto
        fs::write(receiver_path(&root), "{ corrupt").expect("corrupt");
        assert_eq!(urls(), vec![lite_url, desktop_url, mini_url, legacy_url]);
    }

    fn asks(mode: &str, helper: bool) -> Value {
        let mut hook = json!({
            "hook_event_name": "PermissionRequest", "permission_mode": mode, "tool_name": "Bash", "tool_input": { "command": "ls" }
        });
        if helper {
            hook["agent_id"] = "a69c".into();
        }
        hook
    }

    #[test]
    fn a_question_waits_for_mini_only_where_somebody_sits() {
        let held = |entry: &str, hook: &Value| hold(hook, false, &env_of(&[("CLAUDE_CODE_ENTRYPOINT", entry)]));
        for entry in ["cli", "claude-desktop", "claude-vscode"] {
            assert_eq!(held(entry, &asks("default", false)), Some(OPEN_HOLD), "{entry}");
        }
        // In a terminal Claude hides a helper's question while a hook runs.
        assert_eq!(held("cli", &asks("default", true)), Some(SHORT_HOLD));
        assert_eq!(held("claude-desktop", &asks("default", true)), Some(OPEN_HOLD));
        // Codex hides every question.
        assert_eq!(hold(&asks("default", false), true, &env_of(&[])), Some(SHORT_HOLD));

        // Nobody can answer here, so waiting would only hold the run up.
        for entry in ["sdk-cli", "sdk-ts", "sdk-py", "mcp", "something-new", ""] {
            assert_eq!(held(entry, &asks("default", false)), None, "{entry}");
        }
        assert_eq!(hold(&asks("default", false), false, &env_of(&[])), None);
        assert_eq!(held("cli", &asks("dontAsk", false)), None);
        assert_eq!(hold(&asks("dontAsk", false), true, &env_of(&[])), None);

        // The hook ends by itself before the AI would call it failed.
        assert!(SHORT_HOLD > 0 && SHORT_HOLD < crate::hooks_installer::CODEX_TIMEOUT);
        assert!(OPEN_HOLD > SHORT_HOLD && OPEN_HOLD < crate::hooks_installer::CLAUDE_TIMEOUT);
    }

    #[test]
    fn the_ai_gets_the_decision_in_the_shape_it_reads() {
        let said = |hook: &Value, codex: bool, answer: Value| {
            decision(hook, codex, &answer).map(|output| {
                assert_eq!(output["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
                output["hookSpecificOutput"]["decision"].clone()
            })
        };
        let command = asks("default", false);
        for codex in [false, true] {
            assert_eq!(said(&command, codex, json!({ "allow": true })), Some(json!({ "behavior": "allow" })));
            assert_eq!(said(&command, codex, json!({ "deny": "No." })), Some(json!({ "behavior": "deny", "message": "No." })));
            // Only a plain yes allows.
            for other in [json!({}), json!({ "allow": false }), json!({ "allow": "true" }), json!({ "answers": {} }), json!(true), Value::Null] {
                assert_eq!(said(&command, codex, other.clone()), None, "{other}");
            }
        }

        // Claude wants a plan and a question back with the answer.
        let mut plan = asks("plan", false);
        plan["tool_name"] = "ExitPlanMode".into();
        plan["tool_input"] = json!({ "plan": "1.", "planFilePath": "/p.md" });
        assert_eq!(
            said(&plan, false, json!({ "allow": true })),
            Some(json!({ "behavior": "allow", "updatedInput": { "plan": "1.", "planFilePath": "/p.md" } }))
        );
        assert_eq!(said(&plan, false, json!({ "deny": "Shorter." })), Some(json!({ "behavior": "deny", "message": "Shorter." })));
        let mut question = asks("default", false);
        question["tool_name"] = "AskUserQuestion".into();
        question["tool_input"] = json!({ "questions": [{ "question": "Which?" }] });
        assert_eq!(
            said(&question, false, json!({ "answers": { "Which?": "teal" } })),
            Some(json!({ "behavior": "allow", "updatedInput": { "questions": [{ "question": "Which?" }], "answers": { "Which?": "teal" } } }))
        );
        assert_eq!(said(&question, false, json!({ "allow": true })), None, "a yes is no answer to it");
    }

    #[test]
    fn the_wait_ends_with_the_answer_the_time_mini_or_the_ai() {
        let mini = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let addr = mini.local_addr().expect("addr");
        let connect = || {
            let hook = TcpStream::connect(addr).expect("connect");
            (hook, mini.accept().expect("accept").0)
        };
        let long = Duration::from_secs(60);
        let started = Instant::now();

        let (mut hook, mut at_mini) = connect();
        at_mini.write_all(b"{\"allow\":true}\n").expect("answer");
        assert_eq!(wait(&mut hook, long, &|| true), Some(json!({ "allow": true })));

        let (mut hook, at_mini) = connect();
        assert_eq!(wait(&mut hook, Duration::from_millis(100), &|| true), None, "time is up");
        assert_eq!(wait(&mut hook, long, &|| false), None, "the AI is gone");
        drop(at_mini);
        assert_eq!(wait(&mut hook, long, &|| true), None, "Mini hung up");
        assert!(started.elapsed() < Duration::from_secs(20));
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
