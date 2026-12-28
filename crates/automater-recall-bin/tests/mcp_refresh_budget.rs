// SPDX-License-Identifier: MIT
//! `automater_status` refresh must stay inside its published time budget.
//! An unbounded refresh holds the stdio thread, so closing stdin cannot reap
//! the process until every transcript has been parsed.
//!
//! A budgeted refresh must not wait on `wal_checkpoint(TRUNCATE)`. While any
//! other connection holds a read snapshot on `meta`, truncation used to sit
//! in SQLite's 5s busy handler and hold the checkpoint lock, so a concurrent
//! `BEGIN IMMEDIATE` from `automater_status(refresh=true)` stalled with it
//! (reproduced at 4,937ms). Truncation is zero-wait, and a budgeted call caps
//! its own busy timeout at the request budget. The status round-trip has to
//! finish inside an external deadline even with that reader held open and a
//! full `index` running beside it.

use automater_json::{json, Value};
use automater_local_index::{IndexConfig, IndexEnv, LocalIndex, MetaReadSnapshot};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// External wall clock for a 50ms budgeted status refresh. The old TRUNCATE
/// stall was 5.009s; this deadline fails before that busy timeout can elapse.
const STATUS_WITH_READER_DEADLINE: Duration = Duration::from_millis(1500);

const ISOLATED_ENV: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "CODEX_SESSIONS_DIR",
    "GEMINI_HOME",
    "GEMINI_DIR",
    "GROK_HOME",
    "GROK_DIR",
    "GROK_BOT_HOME",
    "GROK_BOT_DIR",
    "AUTOMATER_RECALL_HOME",
    "AUTOMATER_RECALL_DIR",
    "AUTOMATER_SHARED_STATE_DIR",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "APPDATA",
    "LOCALAPPDATA",
    "HOME",
    "USERPROFILE",
];

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "automater-recall-budget-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Kills and reaps the MCP child on drop, including when an assertion fails
/// or the status read is still blocked in a checkpoint.
struct McpChild {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl McpChild {
    fn spawn(home: &Path, data: &Path, decoy: &Path) -> (Self, BufReader<ChildStdout>) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_automater-recall"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        isolate_recall_env(&mut command, home, data, decoy);
        command
            .env("AUTOMATER_RECALL_REFRESH_BUDGET_MS", "50")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn automater-recall");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let stderr = thread::spawn(move || drain_stderr(stderr));
        (
            Self {
                child,
                stdin,
                stderr: Some(stderr),
            },
            BufReader::new(stdout),
        )
    }

    fn close_stdin_and_wait(&mut self) -> ExitStatus {
        drop(self.stdin.take());
        self.child.wait().expect("reap automater-recall")
    }
}

impl Drop for McpChild {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.stderr.take() {
            let _ = handle.join();
        }
    }
}

fn drain_stderr(mut stderr: ChildStderr) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = stderr.read_to_end(&mut buf);
    buf
}

/// Point every provider and data root at `decoy`, then clear those variables
/// and put home / recall / XDG / AppData on the fixture. Deleting the clears
/// makes the child index `decoy` and the source assertion fails.
fn isolate_recall_env(command: &mut Command, home: &Path, data: &Path, decoy: &Path) {
    for key in ISOLATED_ENV {
        command.env(key, decoy);
    }
    for key in ISOLATED_ENV {
        command.env_remove(key);
    }
    let private = data.with_file_name(format!(
        "{}-private",
        data.file_name().and_then(|n| n.to_str()).unwrap_or("data")
    ));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("AUTOMATER_RECALL_HOME", home)
        .env("AUTOMATER_RECALL_DIR", data)
        .env("XDG_DATA_HOME", private.join("xdg-data"))
        .env("XDG_CONFIG_HOME", private.join("xdg-config"))
        .env("XDG_STATE_HOME", private.join("xdg-state"))
        .env("APPDATA", private.join("AppData").join("Roaming"))
        .env("LOCALAPPDATA", private.join("AppData").join("Local"));
}

fn write_heavy_session(home: &Path, index: usize) {
    let path = home.join(format!(".claude/projects/heavy/session-{index}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = "budget-soak-word ".repeat(24_000);
    let user = json!({
        "type": "user",
        "cwd": "/work/heavy",
        "timestamp": "2026-12-06T10:00:00Z",
        "message": {"role": "user", "content": format!("fixture-seed-{index} {body}")}
    });
    let assistant = json!({
        "type": "assistant",
        "timestamp": "2026-12-06T10:01:00Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": body}]}
    });
    fs::write(path, format!("{user}\n{assistant}\n")).unwrap();
}

fn write_decoy_session(decoy: &Path) {
    let path = decoy.join("projects/decoy/session-decoy.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let user = json!({
        "type": "user",
        "cwd": "/work/decoy",
        "timestamp": "2026-12-06T09:00:00Z",
        "message": {"role": "user", "content": "decoy-only-token"}
    });
    let assistant = json!({
        "type": "assistant",
        "timestamp": "2026-12-06T09:01:00Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "decoy-only-token"}]}
    });
    fs::write(path, format!("{user}\n{assistant}\n")).unwrap();
}

fn normalize(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

fn assert_indexed_sources_match_fixture(db: &Path, home: &Path, decoy: &Path) {
    let index = LocalIndex::open_with(
        db,
        None,
        IndexEnv::for_test_home(home),
        IndexConfig::default(),
    )
    .expect("reopen recall index");
    let paths = index.indexed_source_paths().expect("indexed paths");
    assert!(
        !paths.is_empty(),
        "refresh indexed no transcripts from the seeded fixture"
    );
    let seeded = format!("{}/.claude/projects/heavy/", normalize(home));
    let decoy_prefix = format!("{}/", normalize(decoy));
    for path in &paths {
        let path = path.replace('\\', "/");
        assert!(
            path.starts_with(&seeded),
            "indexed source {path} is outside the seeded fixture directory {seeded}"
        );
        assert!(
            !path.starts_with(&decoy_prefix),
            "indexed source {path} came from the decoy provider root"
        );
    }
}

fn initialize(stdin: &mut ChildStdin, reader: &mut impl BufRead) -> Value {
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut response = String::new();
    reader.read_line(&mut response).unwrap();
    let init: Value = automater_json::from_str(&response).expect("initialize json");
    assert_eq!(init["result"]["serverInfo"]["name"], "automater-recall");
    init
}

#[test]
fn status_refresh_stays_on_budget_so_stdin_close_can_finish() {
    let scratch = Scratch::new("status");
    let home = scratch.path.join("home");
    let data = scratch.path.join("data");
    let decoy = scratch.path.join("decoy");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data).unwrap();
    write_decoy_session(&decoy);
    for index in 0..24 {
        write_heavy_session(&home, index);
    }

    let (mut mcp, mut reader) = McpChild::spawn(&home, &data, &decoy);
    let stdin = mcp.stdin.as_mut().expect("stdin");
    initialize(stdin, &mut reader);

    let started = Instant::now();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "automater_status", "arguments": {"refresh": true}}
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    // Close while the refresh is in flight. The server must finish the
    // budgeted pass and then observe EOF, not scan the whole corpus first.
    let status = mcp.close_stdin_and_wait();
    let mut response = String::new();
    reader.read_line(&mut response).unwrap();
    let body: Value = automater_json::from_str(&response).expect("status response");
    let elapsed = started.elapsed();
    assert!(status.success(), "server exited {status}");
    assert!(
        elapsed < Duration::from_secs(3),
        "status refresh blocked shutdown for {elapsed:?}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        text.contains("incomplete:"),
        "a 50 ms refresh of this corpus must stop early, got:\n{text}"
    );
    assert_indexed_sources_match_fixture(&data.join("index.db"), &home, &decoy);
}

#[test]
fn status_refresh_does_not_stall_while_a_reader_holds_meta() {
    let scratch = Scratch::new("snapshot");
    let home = scratch.path.join("home");
    let data = scratch.path.join("data");
    let decoy = scratch.path.join("decoy");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data).unwrap();
    write_decoy_session(&decoy);
    for index in 0..24 {
        write_heavy_session(&home, index);
    }
    let db = data.join("index.db");
    drop(
        LocalIndex::open_with(
            &db,
            None,
            IndexEnv::for_test_home(&home),
            IndexConfig::default(),
        )
        .expect("create index"),
    );
    // Held across the whole status call. TRUNCATE would block here until the
    // 5s busy timeout; PASSIVE must not.
    let snapshot = MetaReadSnapshot::open(&db).expect("hold meta snapshot");

    let (mut mcp, mut reader) = McpChild::spawn(&home, &data, &decoy);
    let stdin = mcp.stdin.as_mut().expect("stdin");
    initialize(stdin, &mut reader);

    let (tx, rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut response = String::new();
        let read = reader.read_line(&mut response);
        let _ = tx.send((read, response));
    });

    let started = Instant::now();
    writeln!(
        mcp.stdin.as_mut().expect("stdin"),
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "automater_status", "arguments": {"refresh": true}}
        })
    )
    .unwrap();
    mcp.stdin.as_mut().expect("stdin").flush().unwrap();

    let received = rx.recv_timeout(STATUS_WITH_READER_DEADLINE);
    let elapsed = started.elapsed();
    if received.is_err() {
        drop(snapshot);
        drop(mcp);
        let _ = reader_thread.join();
        panic!(
            "automater_status(refresh=true) exceeded the {STATUS_WITH_READER_DEADLINE:?} external deadline \
             after {elapsed:?} while a second connection held a read snapshot on meta \
             (TRUNCATE checkpoint stalls for SQLite's 5000ms busy timeout)"
        );
    }
    let (read, response) = received.expect("status frame");
    read.expect("read status frame");
    assert!(
        elapsed < STATUS_WITH_READER_DEADLINE,
        "status refresh took {elapsed:?} with a meta reader held; budgeted refresh must not wait on wal_checkpoint(TRUNCATE)"
    );
    eprintln!("MCP_STATUS_REFRESH_WITH_READER_MS {}", elapsed.as_millis());
    let body: Value = automater_json::from_str(&response).expect("status response");
    assert!(
        body.get("error").is_none(),
        "status returned an error under the reader: {body}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        text.contains("sessions:") && text.contains("mode: standalone"),
        "status refresh did not finish, got:\n{text}"
    );
    assert!(
        text.contains("incomplete:"),
        "a 50 ms refresh of this corpus must stop early, got:\n{text}"
    );

    drop(snapshot);
    drop(mcp);
    reader_thread.join().expect("status reader");
    assert_indexed_sources_match_fixture(&db, &home, &decoy);
}

/// Kills and reaps the full-index child on drop, including when the status
/// read is still blocked in a checkpoint.
struct IndexChild {
    child: Child,
    stdout: Option<thread::JoinHandle<String>>,
    stderr: Option<thread::JoinHandle<Vec<u8>>>,
}

impl IndexChild {
    fn spawn(home: &Path, data: &Path, decoy: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_automater-recall"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        isolate_recall_env(&mut command, home, data, decoy);
        command
            .arg("index")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn automater-recall index");
        let stdout = child.stdout.take().expect("index stdout");
        let stderr = child.stderr.take().expect("index stderr");
        let stdout = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut out = String::new();
            let _ = reader.read_to_string(&mut out);
            out
        });
        let stderr = thread::spawn(move || drain_stderr(stderr));
        Self {
            child,
            stdout: Some(stdout),
            stderr: Some(stderr),
        }
    }

    fn try_wait(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("poll index child")
    }

    fn output(mut self) -> (ExitStatus, String) {
        let status = self.child.wait().expect("reap index child");
        let stdout = self
            .stdout
            .take()
            .expect("index stdout thread")
            .join()
            .expect("index stdout");
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
        (status, stdout)
    }
}

impl Drop for IndexChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.stdout.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr.take() {
            let _ = handle.join();
        }
    }
}

/// Codex contention case: a read snapshot on `meta`, an unbudgeted `index`
/// (the path that checkpoints with TRUNCATE), and `automater_status(refresh=true)`
/// with a 50ms budget on the same database. The status round-trip and the
/// index child both have to finish well under the old 5s busy timeout.
#[test]
fn full_index_truncate_does_not_stall_budgeted_status_refresh() {
    let scratch = Scratch::new("contention");
    let home = scratch.path.join("home");
    let data = scratch.path.join("data");
    let decoy = scratch.path.join("decoy");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&data).unwrap();
    write_decoy_session(&decoy);

    let db = data.join("index.db");
    let (mut mcp, mut reader) = McpChild::spawn(&home, &data, &decoy);
    let stdin = mcp.stdin.as_mut().expect("stdin");
    initialize(stdin, &mut reader);
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "automater_status", "arguments": {"refresh": true}}
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut primed = String::new();
    reader.read_line(&mut primed).unwrap();
    let primed: Value = automater_json::from_str(&primed).expect("prime status");
    assert!(
        primed.get("error").is_none() && primed["result"].get("isError").is_none(),
        "prime status failed: {primed}"
    );

    let observer = LocalIndex::open_with(
        &db,
        None,
        IndexEnv::for_test_home(&home),
        IndexConfig::default(),
    )
    .expect("observer");
    let before = observer
        .status()
        .expect("observer status")
        .last_refreshed_at
        .expect("prime refresh wrote last_refreshed_at");
    // Held for the whole overlap. A blocking TRUNCATE sits on this snapshot
    // after the index commits and stalls the status call's BEGIN IMMEDIATE.
    let snapshot = MetaReadSnapshot::open(&db).expect("hold meta snapshot");
    let mut index = IndexChild::spawn(&home, &data, &decoy);

    let commit_deadline = Instant::now() + Duration::from_secs(2);
    let mut committed = false;
    while Instant::now() < commit_deadline {
        if index.try_wait().is_some() {
            let refreshed = observer
                .status()
                .expect("observer status")
                .last_refreshed_at;
            committed = refreshed.as_deref() != Some(before.as_str());
            break;
        }
        let refreshed = observer
            .status()
            .expect("observer status")
            .last_refreshed_at;
        if refreshed.as_deref() != Some(before.as_str()) {
            committed = true;
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    if !committed {
        drop(snapshot);
        drop(index);
        drop(mcp);
        panic!("full index did not commit last_refreshed_at within 2s");
    }
    // The checkpoint runs after the commit. Give a blocking TRUNCATE time to
    // take the writer lock before the status call asks for BEGIN IMMEDIATE.
    thread::sleep(Duration::from_millis(75));
    let index_still_running = index.try_wait().is_none();

    let (tx, rx) = mpsc::channel();
    let reader_thread = thread::spawn(move || {
        let mut response = String::new();
        let read = reader.read_line(&mut response);
        let _ = tx.send((read, response));
    });

    let started = Instant::now();
    writeln!(
        mcp.stdin.as_mut().expect("stdin"),
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "automater_status", "arguments": {"refresh": true}}
        })
    )
    .unwrap();
    mcp.stdin.as_mut().expect("stdin").flush().unwrap();
    drop(mcp.stdin.take());

    let received = rx.recv_timeout(STATUS_WITH_READER_DEADLINE);
    let elapsed = started.elapsed();
    if received.is_err() {
        drop(snapshot);
        drop(index);
        drop(mcp);
        let _ = reader_thread.join();
        panic!(
            "automater_status(refresh=true) exceeded {STATUS_WITH_READER_DEADLINE:?} after {elapsed:?} \
             while a reader held meta and a full index was concurrent \
             (index_still_running_at_status={index_still_running}; TRUNCATE used to stall BEGIN IMMEDIATE for 5000ms)"
        );
    }
    let (read, response) = received.expect("status frame");
    read.expect("read status frame");
    assert!(
        elapsed < STATUS_WITH_READER_DEADLINE,
        "budgeted status took {elapsed:?} beside a full index; write-lock waits must stay inside the 50ms budget"
    );

    let index_wait = Instant::now();
    let (index_status, index_out) = index.output();
    let index_elapsed = index_wait.elapsed();
    assert!(
        index_elapsed < STATUS_WITH_READER_DEADLINE,
        "full index was still running {index_elapsed:?} after the status call returned"
    );
    assert!(
        index_status.success(),
        "index exited {index_status}: {index_out}"
    );
    assert!(
        index_out.contains("indexed=0"),
        "unchanged corpus must not be reindexed, got:\n{index_out}"
    );
    eprintln!(
        "MCP_STATUS_REFRESH_BESIDE_FULL_INDEX_MS {} index_still_running_at_status={index_still_running}",
        elapsed.as_millis()
    );

    let body: Value = automater_json::from_str(&response).expect("status response");
    assert!(
        body.get("error").is_none() && body["result"].get("isError").is_none(),
        "status returned an error beside the full index: {body}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        text.contains("sessions:") && text.contains("mode: standalone"),
        "status refresh did not finish, got:\n{text}"
    );

    let mcp_status = mcp.close_stdin_and_wait();
    assert!(mcp_status.success(), "server exited {mcp_status}");
    drop(snapshot);
    reader_thread.join().expect("status reader");
}
