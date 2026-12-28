// SPDX-License-Identifier: MPL-2.0
//! `automater-mini hook` the way Claude Code runs it: the real binary, a hook
//! document on stdin, a temp config dir (never the real home) and a listener
//! on a system-picked loopback port.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("automater-mini-hook-cli-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("voice/endpoints")).expect("scratch");
    dir
}

fn hook(config_dir: &PathBuf, document: &[u8]) -> (Output, Duration) {
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_automater-mini"))
        .arg("hook")
        .env("AUTOMATER_VOICE_CONFIG_DIR", config_dir)
        .env_remove("AUTOMATER_TTS_DISABLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child.stdin.take().expect("stdin").write_all(document).expect("write");
    let output = child.wait_with_output().expect("wait");
    (output, started.elapsed())
}

#[test]
fn the_hook_mode_posts_the_line_prints_nothing_and_exits_0() {
    let dir = scratch("speak");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    fs::write(dir.join("voice/endpoints/mini.json"), format!(r#"{{"version":1,"app":"mini","url":"{url}","token":"t0ken"}}"#))
        .expect("endpoint");
    let app = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        while !String::from_utf8_lossy(&raw).contains("complete\"") {
            let read = stream.read(&mut chunk).expect("read");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
        }
        let body = r#"{"ok":true,"accepted":true}"#;
        let reply = format!("HTTP/1.1 202 Accepted\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        stream.write_all(reply.as_bytes()).expect("reply");
        String::from_utf8_lossy(&raw).into_owned()
    });

    let (output, _) = hook(&dir, br#"{"hook_event_name":"SubagentStop","session_id":"s-9"}"#);
    let request = app.join().expect("app");
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty() && output.stderr.is_empty(), "quiet: {output:?}");
    assert!(request.starts_with("POST /speak HTTP/1.1\r\n"));
    assert!(request.contains("Authorization: Bearer t0ken\r\n"));
    assert!(request.contains(r#""text":"Subagent complete""#));

    // Nothing to say, nothing listening, or not a hook document: still 0, at once.
    for document in [&br#"{"hook_event_name":"Stop","stop_hook_active":true}"#[..], b"", b"{ torn"] {
        let (output, took) = hook(&dir, document);
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
    let (output, _) = hook(&dir, br#"{"hook_event_name":"Stop"}"#);
    assert_eq!(output.status.code(), Some(0), "the endpoint is gone: refused, still 0");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_hook_mode_honors_receiver_json_preference() {
    let dir = scratch("receiver-pref");
    let lite_listener = TcpListener::bind("127.0.0.1:0").expect("bind lite");
    let mini_listener = TcpListener::bind("127.0.0.1:0").expect("bind mini");
    let lite_url = format!("http://{}", lite_listener.local_addr().expect("lite addr"));
    let mini_url = format!("http://{}", mini_listener.local_addr().expect("mini addr"));
    fs::write(
        dir.join("voice/endpoints/lite.json"),
        format!(r#"{{"version":1,"app":"lite","url":"{lite_url}","token":"lite-tok"}}"#),
    )
    .expect("lite endpoint");
    fs::write(
        dir.join("voice/endpoints/mini.json"),
        format!(r#"{{"version":1,"app":"mini","url":"{mini_url}","token":"mini-tok"}}"#),
    )
    .expect("mini endpoint");
    fs::write(dir.join("voice/receiver.json"), r#"{"version":1,"preferred":"mini"}"#)
        .expect("receiver");

    let mini_app = thread::spawn(move || {
        let (mut stream, _) = mini_listener.accept().expect("accept mini");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        while !String::from_utf8_lossy(&raw).contains("complete\"") {
            let read = stream.read(&mut chunk).expect("read");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
        }
        let body = r#"{"ok":true,"accepted":true}"#;
        let reply = format!("HTTP/1.1 202 Accepted\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        stream.write_all(reply.as_bytes()).expect("reply");
        String::from_utf8_lossy(&raw).into_owned()
    });

    let (output, _) = hook(&dir, br#"{"hook_event_name":"SubagentStop"}"#);
    let request = mini_app.join().expect("mini app");
    assert_eq!(output.status.code(), Some(0));
    assert!(request.contains("Authorization: Bearer mini-tok\r\n"));
    let _ = lite_listener;
    let _ = fs::remove_dir_all(&dir);
}

/// A stand-in Mini that takes questions, and the hook program asking it.
struct Mini {
    dir: PathBuf,
    listener: TcpListener,
}

impl Mini {
    fn new(label: &str) -> Self {
        let dir = scratch(label);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let mini = Self { dir, listener };
        mini.endpoint(std::process::id());
        mini
    }

    fn endpoint(&self, pid: u32) {
        let address = self.listener.local_addr().expect("address");
        fs::create_dir_all(self.dir.join("mini")).expect("dir");
        fs::write(self.dir.join("mini/answers.json"), format!(r#"{{"version":1,"address":"{address}","token":"t0ken","pid":{pid}}}"#))
            .expect("endpoint");
    }

    fn hook(&self, args: &[&str], entrypoint: &str, document: &str) -> Child {
        let mut child = Command::new(env!("CARGO_BIN_EXE_automater-mini"))
            .args(args)
            .env("AUTOMATER_VOICE_CONFIG_DIR", &self.dir)
            .env("CLAUDE_CODE_ENTRYPOINT", entrypoint)
            .env("CLAUDE_PROJECT_DIR", "/work/shop")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        child.stdin.take().expect("stdin").write_all(document.as_bytes()).expect("write");
        child
    }

    /// The hook's connection.
    fn call(&self) -> BufReader<TcpStream> {
        self.listener.set_nonblocking(true).expect("nonblocking");
        let until = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if Instant::now() < until => thread::sleep(Duration::from_millis(10)),
                Err(error) => panic!("the hook did not call: {error}"),
            }
        };
        stream.set_nonblocking(false).expect("blocking");
        stream.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
        BufReader::new(stream)
    }

    /// The hook's connection and what it asks, once Mini showed that it
    /// knows the token.
    fn question(&self) -> (BufReader<TcpStream>, serde_json::Value) {
        let mut hook = self.call();
        let mut line = || {
            let mut line = String::new();
            hook.read_line(&mut line).expect("line");
            serde_json::from_str::<serde_json::Value>(&line).expect("json")
        };
        let first = line();
        let nonce = first["nonce"].as_str().expect("nonce");
        assert_eq!((nonce.len(), first.as_object().map(|first| first.len())), (64, Some(1)), "nothing else yet");
        let proof = automater_std::hex::encode(automater_std::crypto::hmac_sha256(b"t0ken", nonce.as_bytes()));
        hook.get_mut().write_all(format!("{{\"proof\":\"{proof}\"}}\n").as_bytes()).expect("proof");
        let mut question = String::new();
        hook.read_line(&mut question).expect("question");
        (hook, serde_json::from_str(&question).expect("json"))
    }

    fn was_called(&self) -> bool {
        self.listener.set_nonblocking(true).expect("nonblocking");
        self.listener.accept().is_ok()
    }
}

impl Drop for Mini {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const ASKS: &str = r#"{"hook_event_name":"PermissionRequest","permission_mode":"default","session_id":"s-9","cwd":"/work/shop/src","tool_name":"Bash","tool_input":{"command":"ls"}}"#;

#[test]
fn a_question_goes_to_mini_and_the_answer_is_printed() {
    let mini = Mini::new("answer");
    for (args, agent, hold, answer, decision) in [
        (&["hook"][..], "claude", serde_json::json!(0), r#"{"allow":true}"#, r#"{"behavior":"allow"}"#),
        (&["hook"][..], "claude", serde_json::json!(0), r#"{"deny":"Not now."}"#, r#"{"behavior":"deny","message":"Not now."}"#),
        (&["hook", "codex"][..], "codex", serde_json::json!(30), r#"{"allow":true}"#, r#"{"behavior":"allow"}"#),
    ] {
        let child = mini.hook(args, "cli", ASKS);
        let (mut hook, question) = mini.question();
        assert_eq!((&question["token"], &question["agent"], &question["hold"]), (&"t0ken".into(), &agent.into(), &hold));
        assert_eq!(question["project"], if agent == "claude" { "/work/shop".into() } else { serde_json::Value::Null });
        assert_eq!(question["document"], serde_json::from_str::<serde_json::Value>(ASKS).expect("json"));
        hook.get_mut().write_all(format!("{answer}\n").as_bytes()).expect("answer");
        let mut done = String::new();
        hook.read_line(&mut done).expect("printed");
        assert_eq!(done, "{\"printed\":true}\n");
        let output = child.wait_with_output().expect("wait");
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let printed: serde_json::Value = serde_json::from_slice(&output.stdout).expect("one JSON document");
        assert_eq!(printed["hookSpecificOutput"]["hookEventName"], "PermissionRequest");
        assert_eq!(printed["hookSpecificOutput"]["decision"], serde_json::from_str::<serde_json::Value>(decision).expect("json"));
    }
}

#[test]
fn without_an_answer_nothing_is_printed_so_the_ai_asks_itself() {
    let mini = Mini::new("no-answer");
    let silent = |child: Child| {
        let output = child.wait_with_output().expect("wait");
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stdout.is_empty() && output.stderr.is_empty(), "{output:?}");
    };
    // Mini hangs up: another project, or the person answered in the AI's app.
    let child = mini.hook(&["hook"], "cli", ASKS);
    drop(mini.question());
    silent(child);

    // A run nobody sits at is not held up.
    silent(mini.hook(&["hook"], "sdk-cli", ASKS));
    silent(mini.hook(&["hook"], "cli", &ASKS.replace("\"default\"", "\"dontAsk\"")));
    // Codex runs only its question through Mini.
    silent(mini.hook(&["hook", "codex"], "cli", r#"{"hook_event_name":"Stop"}"#));
    assert!(!mini.was_called());

    // Mini crashed (its file is still there), then: Mini never ran.
    mini.endpoint(u32::MAX - 7);
    if cfg!(any(windows, target_os = "linux")) {
        silent(mini.hook(&["hook"], "cli", ASKS));
        assert!(!mini.was_called());
    }
    fs::remove_file(mini.dir.join("mini/answers.json")).expect("remove");
    let started = Instant::now();
    silent(mini.hook(&["hook"], "cli", ASKS));
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// After a crash Mini's file is still there, and its port may be anybody's.
#[test]
fn a_program_that_got_minis_port_learns_nothing_and_decides_nothing() {
    let mini = Mini::new("stranger");
    let wrong = "0".repeat(64);
    for said in ["", "{\"allow\":true}\n", "{\"proof\":\"t0ken\"}\n", &format!("{{\"proof\":\"{wrong}\"}}\n"), "HTTP/1.1 400 Bad Request\r\n\r\n"] {
        let child = mini.hook(&["hook"], "cli", ASKS);
        let mut stranger = mini.call();
        let mut heard = String::new();
        stranger.read_line(&mut heard).expect("line");
        stranger.get_mut().write_all(format!("{said}{{\"allow\":true}}\n").as_bytes()).expect("said");
        let _ = stranger.read_to_string(&mut heard);
        drop(stranger);
        let output = child.wait_with_output().expect("wait");
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stdout.is_empty() && output.stderr.is_empty(), "{said}: {output:?}");
        for secret in ["t0ken", "tool_input", "/work/shop"] {
            assert!(!heard.contains(secret), "{said}: {heard}");
        }
    }
}

/// Claude does not always take its hooks along when it is killed.
#[cfg(unix)]
#[test]
fn the_hook_ends_when_the_ai_that_started_it_is_gone() {
    let mini = Mini::new("orphan");
    let mut ai = Command::new("sh")
        .args(["-c", r#"printf %s "$1" | "$0" hook; true"#, env!("CARGO_BIN_EXE_automater-mini"), ASKS])
        .env("AUTOMATER_VOICE_CONFIG_DIR", &mini.dir)
        .env("CLAUDE_CODE_ENTRYPOINT", "cli")
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn");
    let (mut hook, _) = mini.question();
    ai.kill().expect("kill");
    ai.wait().expect("wait");
    let mut line = String::new();
    assert_eq!(hook.read_line(&mut line).expect("the hook ends by itself"), 0);
}
