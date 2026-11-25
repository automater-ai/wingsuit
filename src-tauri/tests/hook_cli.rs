// SPDX-License-Identifier: MPL-2.0
//! `automater-mini hook` the way Claude Code runs it: the real binary, a hook
//! document on stdin, a temp config dir (never the real home) and a listener
//! on a system-picked loopback port.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Command, Output, Stdio},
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
