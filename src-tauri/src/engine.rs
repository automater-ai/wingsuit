// SPDX-License-Identifier: MPL-2.0
//! The speech engine supervisor. Mini runs its own bundled `automater-voice`
//! worker, started with `--serve`, and drives it over line-delimited JSON:
//! one request per line on stdin, one reply per line on stdout echoing the
//! request `id` (`{"id","ok":true,"result"}` or `{"id","ok":false,"error"}`).
//!
//! One supervisor thread owns the worker. Requests queue on a channel and go
//! out one at a time, in order; the next is written only after the last one's
//! reply. A worker that dies mid-request is restarted once and the request
//! sent again; a second death (or a reply that never comes) fails it with
//! `engine_failed`. After `idle_stop` without a request the worker is
//! stopped unless it is kept up ([`Engine::keep_up`], while Mini's hotkey is
//! armed), and [`Engine::stop`] stops it at once; the next request starts it
//! again. Each worker process gets a number ([`Engine::worker`]), so a caller
//! can tell a restarted worker from the one it loaded models into.

use serde_json::{json, Value};
use std::{
    ffi::OsString,
    io::{BufRead, BufReader, ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Development and tests: the worker binary to run instead of the bundled one.
pub const WORKER_ENV: &str = "AUTOMATER_MINI_VOICE_WORKER";
/// A warm Parakeet holds hundreds of MB; give it back after five quiet
/// minutes, unless Mini's hotkey is armed.
pub const IDLE_STOP: Duration = Duration::from_secs(5 * 60);
/// Longer than any honest reply (a cold `auto` warm benchmarks every provider).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a stopping worker gets to leave on its own after stdin closes.
const STOP_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EngineError {
    /// No worker binary was found (`engine_missing`).
    Missing,
    /// The worker died twice, never answered, or would not start (`engine_failed`).
    Failed,
    /// The worker answered `ok: false` with this message.
    Refused(String),
}

impl EngineError {
    /// The code the window turns into words. The worker's memory check
    /// refuses with `voice-engine: insufficient-memory: ...` (`memory_low`);
    /// every other refusal is `engine_failed`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Missing => "engine_missing",
            Self::Refused(message) if message.contains("insufficient-memory") => "memory_low",
            Self::Failed | Self::Refused(_) => "engine_failed",
        }
    }
}

pub type Reply = Result<Value, EngineError>;

/// How to start the worker.
#[derive(Clone, Debug)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

impl WorkerCommand {
    pub fn serve(program: PathBuf) -> Self {
        Self { program, args: vec!["--serve".into()], env: Vec::new() }
    }
}

pub fn worker_file_name() -> &'static str {
    if cfg!(windows) {
        "automater-voice.exe"
    } else {
        "automater-voice"
    }
}

/// The worker binary, in order: the [`WORKER_ENV`] override, beside Mini's
/// own executable, then the Tauri resource directory. `None` is `engine_missing`.
pub fn locate_worker(
    env_override: Option<OsString>,
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Option<PathBuf> {
    env_override
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain(exe_dir.map(|dir| dir.join(worker_file_name())))
        .chain(resource_dir.map(|dir| dir.join(worker_file_name())))
        .find(|path| path.is_file())
}

pub struct EngineConfig {
    /// Looked up at every start, so a worker that appears later is found.
    pub locate: Box<dyn Fn() -> Option<WorkerCommand> + Send>,
    pub idle_stop: Duration,
    pub reply_timeout: Duration,
}

enum Job {
    Request { request: Value, reply: mpsc::Sender<Reply> },
    /// Stop the worker once the request in hand is answered.
    Stop,
}

/// The handle the host keeps; cheap to share, safe from any thread.
pub struct Engine {
    jobs: mpsc::Sender<Job>,
    /// The number of the worker process up now (from 1 in this run); 0 when none.
    worker: Arc<AtomicU64>,
    keep_up: Arc<AtomicBool>,
}

impl Engine {
    pub fn start(config: EngineConfig) -> Self {
        let (jobs, queue) = mpsc::channel();
        let (worker, keep_up) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let supervisor = Supervisor {
            config,
            worker: None,
            next_id: 0,
            spawned: 0,
            process: Arc::clone(&worker),
            keep_up: Arc::clone(&keep_up),
        };
        // If the thread cannot start, `queue` is dropped and every request fails.
        if let Err(error) = thread::Builder::new()
            .name("mini-engine".into())
            .spawn(move || supervisor.run(queue))
        {
            eprintln!("[mini] engine: supervisor thread failed to start: {error}");
        }
        Self { jobs, worker, keep_up }
    }

    /// Queues `request` (an object with `action` and its fields; the engine
    /// adds the `id`) and returns where its reply will arrive.
    pub fn submit(&self, request: Value) -> mpsc::Receiver<Reply> {
        let (reply, receiver) = mpsc::channel();
        if let Err(mpsc::SendError(Job::Request { reply, .. })) = self.jobs.send(Job::Request { request, reply }) {
            let _ = reply.send(Err(EngineError::Failed));
        }
        receiver
    }

    /// Queues `request` and waits for its reply.
    pub fn request(&self, request: Value) -> Reply {
        self.submit(request).recv().unwrap_or(Err(EngineError::Failed))
    }

    /// The worker process up right now, by its number in this run of Mini.
    pub fn worker(&self) -> Option<u64> {
        Some(self.worker.load(Ordering::SeqCst)).filter(|number| *number != 0)
    }

    /// While on, an idle worker is never stopped.
    pub fn keep_up(&self, on: bool) {
        self.keep_up.store(on, Ordering::SeqCst);
    }

    /// Stops the worker once the request in hand is answered; the next
    /// request starts it again.
    pub fn stop(&self) {
        let _ = self.jobs.send(Job::Stop);
    }

    /// A worker process is up right now.
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.worker().is_some()
    }
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    /// Stdout lines from the reader thread; disconnected once the worker is gone.
    lines: mpsc::Receiver<String>,
}

enum Outcome {
    Reply(Value),
    Died,
    TimedOut,
}

struct Supervisor {
    config: EngineConfig,
    worker: Option<Worker>,
    next_id: u64,
    /// How many worker processes this engine has started.
    spawned: u64,
    /// [`Engine::worker`]'s number.
    process: Arc<AtomicU64>,
    keep_up: Arc<AtomicBool>,
}

impl Supervisor {
    fn run(mut self, queue: mpsc::Receiver<Job>) {
        loop {
            let job = if self.worker.is_some() {
                match queue.recv_timeout(self.config.idle_stop) {
                    Ok(job) => job,
                    Err(RecvTimeoutError::Timeout) => {
                        if !self.keep_up.load(Ordering::SeqCst) {
                            self.stop();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match queue.recv() {
                    Ok(job) => job,
                    Err(_) => break,
                }
            };
            match job {
                Job::Request { request, reply } => {
                    let answer = self.exchange(request);
                    let _ = reply.send(answer);
                }
                Job::Stop => self.stop(),
            }
        }
        self.stop();
    }

    fn exchange(&mut self, mut request: Value) -> Reply {
        if !request.is_object() {
            return Err(EngineError::Refused("a request is a JSON object".into()));
        }
        // Only a missing or stopped Core permits standalone execution. An
        // accepted request never falls through to a second local attempt.
        if let Some(core) = automater_wingsuit_core::session::speech_link().map_err(EngineError::Refused)? {
            if self.worker.is_some() { self.stop(); }
            let body = automater_json::from_slice(&serde_json::to_vec(&request).map_err(|_| EngineError::Failed)?)
                .map_err(|_| EngineError::Failed)?;
            let result = core.speech(body).map_err(EngineError::Refused)?;
            return serde_json::from_slice(&automater_json::to_vec(&result).map_err(|_| EngineError::Failed)?)
                .map_err(|_| EngineError::Failed);
        }
        for attempt in 0..2 {
            if self.worker.is_none() {
                self.spawn()?;
            }
            self.next_id += 1;
            let id = format!("mini-{}", self.next_id);
            request["id"] = json!(id);
            match self.send_and_wait(&request, &id) {
                Outcome::Reply(reply) => return parse_reply(reply),
                Outcome::Died => {
                    eprintln!("[mini] engine: worker died (attempt {})", attempt + 1);
                    self.kill();
                }
                Outcome::TimedOut => {
                    eprintln!("[mini] engine: no reply in {:?}; stopping the worker", self.config.reply_timeout);
                    self.kill();
                    return Err(EngineError::Failed);
                }
            }
        }
        Err(EngineError::Failed)
    }

    fn send_and_wait(&mut self, request: &Value, id: &str) -> Outcome {
        let Some(worker) = self.worker.as_mut() else {
            return Outcome::Died;
        };
        let line = format!("{request}\n");
        if worker.stdin.write_all(line.as_bytes()).and_then(|()| worker.stdin.flush()).is_err() {
            return Outcome::Died;
        }
        let deadline = Instant::now() + self.config.reply_timeout;
        loop {
            match worker.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    let reply = serde_json::from_str::<Value>(&line).ok();
                    if let Some(reply) = reply.filter(|reply| reply["id"].as_str() == Some(id)) {
                        return Outcome::Reply(reply);
                    }
                    // Not a reply to this request (nothing else is in flight): skip it.
                }
                Err(RecvTimeoutError::Timeout) => return Outcome::TimedOut,
                Err(RecvTimeoutError::Disconnected) => return Outcome::Died,
            }
        }
    }

    fn spawn(&mut self) -> Result<(), EngineError> {
        let command = (self.config.locate)().ok_or(EngineError::Missing)?;
        let mut builder = Command::new(&command.program);
        builder
            .args(&command.args)
            .envs(command.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            // A console child of a GUI app would open a console window.
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            builder.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = builder.spawn().map_err(|error| {
            eprintln!("[mini] engine: cannot start {}: {error}", command.program.display());
            if error.kind() == ErrorKind::NotFound {
                EngineError::Missing
            } else {
                EngineError::Failed
            }
        })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(EngineError::Failed);
        };
        let (sender, lines) = mpsc::channel();
        let reader = thread::Builder::new().name("mini-engine-out".into()).spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        if reader.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(EngineError::Failed);
        }
        self.worker = Some(Worker { child, stdin, lines });
        self.spawned += 1;
        self.process.store(self.spawned, Ordering::SeqCst);
        Ok(())
    }

    /// Closes stdin (the worker's serve loop ends there), then kills a straggler.
    fn stop(&mut self) {
        if let Some(Worker { mut child, stdin, .. }) = self.worker.take() {
            drop(stdin);
            let deadline = Instant::now() + STOP_GRACE;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.process.store(0, Ordering::SeqCst);
    }

    fn kill(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            let _ = worker.child.kill();
            let _ = worker.child.wait();
        }
        self.process.store(0, Ordering::SeqCst);
    }
}

fn parse_reply(reply: Value) -> Reply {
    if reply["ok"].as_bool() == Some(true) {
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(EngineError::Refused(reply["error"].as_str().unwrap_or("no error message").to_string()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use std::fs;

    pub(crate) const FAKE_WORKER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_voice_worker.py");

    /// The fake worker under `python3 -I`, with `env` set for it.
    pub(crate) fn fake_engine(env: &[(&str, &str)], idle_stop: Duration, reply_timeout: Duration) -> Engine {
        let command = WorkerCommand {
            program: PathBuf::from("python3"),
            args: vec!["-I".into(), FAKE_WORKER.into(), "--serve".into()],
            env: env.iter().map(|(key, value)| (key.into(), value.into())).collect(),
        };
        Engine::start(EngineConfig {
            locate: Box::new(move || Some(command.clone())),
            idle_stop,
            reply_timeout,
        })
    }

    fn engine() -> Engine {
        fake_engine(&[], IDLE_STOP, REPLY_TIMEOUT)
    }

    fn logged(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("log line"))
            .collect()
    }

    #[test]
    fn a_request_gets_its_reply_and_a_refusal_keeps_its_message() {
        let engine = engine();
        assert!(!engine.is_running(), "the worker starts with the first request");
        let reply = engine
            .request(json!({ "action": "runtime-check", "modelDir": "/models/parakeet-tdt-0.6b-v3" }))
            .expect("runtime-check");
        assert_eq!(reply["model"], "parakeet-tdt-0.6b-v3");
        assert_eq!(reply["modelFiles"], "checked");
        assert!(engine.is_running());
        assert_eq!(
            engine.request(json!({ "action": "nope" })),
            Err(EngineError::Refused("Unsupported action: nope".into()))
        );
        assert_eq!(EngineError::Refused(String::new()).code(), "engine_failed");
    }

    #[test]
    fn a_refusal_for_memory_is_memory_low_and_any_other_is_engine_failed() {
        let engine = fake_engine(&[("FAKE_VOICE_LOW_MEMORY", "warm")], IDLE_STOP, REPLY_TIMEOUT);
        let refused = engine.request(json!({ "action": "warm", "modelDir": "/models/parakeet-tdt-0.6b-v3" }));
        let Err(error @ EngineError::Refused(_)) = refused else { panic!("not refused: {refused:?}") };
        assert_eq!(error.code(), "memory_low");
        assert!(engine.request(json!({ "action": "transcribe", "modelDir": "/m", "pcm16": "" })).is_ok());
        for message in ["Kokoro generation failed", "DirectML failed to load", "insufficient memory"] {
            assert_eq!(EngineError::Refused(message.into()).code(), "engine_failed", "{message}");
        }
    }

    #[test]
    fn requests_go_out_one_at_a_time_in_queue_order() {
        let scratch = Scratch::new("engine-order");
        let log = scratch.0.join("requests.jsonl");
        let engine = fake_engine(&[("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))], IDLE_STOP, REPLY_TIMEOUT);
        let pending: Vec<_> = [("a", 300), ("b", 0), ("c", 50), ("d", 0)]
            .into_iter()
            .map(|(tag, ms)| engine.submit(json!({ "action": "sleep", "ms": ms, "tag": tag })))
            .collect();
        let tags: Vec<String> = pending
            .into_iter()
            .map(|reply| reply.recv().expect("reply").expect("ok")["tag"].as_str().expect("tag").to_string())
            .collect();
        assert_eq!(tags, ["a", "b", "c", "d"]);
        let entries = logged(&log);
        assert_eq!(entries.len(), 4);
        assert!(
            entries.iter().all(|entry| entry["waiting"] == false),
            "a request was written before the previous reply: {entries:?}"
        );
    }

    #[test]
    fn a_dead_worker_is_restarted_once_and_the_request_sent_again() {
        let scratch = Scratch::new("engine-restart");
        let marker = scratch.0.join("crashed-once");
        let engine = engine();
        let first = engine.request(json!({ "action": "pid" })).expect("pid")["pid"].clone();
        let reply = engine
            .request(json!({ "action": "crash-once", "marker": marker.to_str().expect("utf-8") }))
            .expect("answered by the restarted worker");
        assert_eq!(reply["restarted"], true);
        assert!(marker.exists(), "the first worker died on it");
        let second = engine.request(json!({ "action": "pid" })).expect("pid")["pid"].clone();
        assert_ne!(first, second, "a new worker process answers");
    }

    #[test]
    fn a_second_death_fails_the_request_and_the_next_request_starts_fresh() {
        let engine = engine();
        let failed = engine.request(json!({ "action": "crash" }));
        assert_eq!(failed, Err(EngineError::Failed));
        assert_eq!(EngineError::Failed.code(), "engine_failed");
        assert!(!engine.is_running());
        assert!(engine.request(json!({ "action": "runtime-check" })).is_ok());
    }

    #[test]
    fn a_hung_worker_fails_the_request_and_is_stopped() {
        let engine = fake_engine(&[], IDLE_STOP, Duration::from_millis(300));
        let started = Instant::now();
        assert_eq!(engine.request(json!({ "action": "sleep", "ms": 5000 })), Err(EngineError::Failed));
        assert!(started.elapsed() < Duration::from_secs(3), "not resent after a timeout");
        assert!(!engine.is_running());
    }

    #[test]
    fn the_worker_stops_after_the_idle_period_and_restarts_on_demand() {
        let engine = fake_engine(&[], Duration::from_millis(300), REPLY_TIMEOUT);
        let pid = engine.request(json!({ "action": "pid" })).expect("pid")["pid"].as_u64().expect("pid");
        assert!(engine.is_running());
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.is_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!engine.is_running(), "idle worker still up");
        #[cfg(target_os = "linux")]
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "process {pid} still exists");
        let again = engine.request(json!({ "action": "pid" })).expect("pid")["pid"].as_u64().expect("pid");
        assert_ne!(again, pid);
    }

    #[test]
    fn a_kept_up_worker_never_idles_out_and_stop_ends_it_at_once() {
        let engine = fake_engine(&[], Duration::from_millis(200), REPLY_TIMEOUT);
        engine.keep_up(true);
        assert!(engine.request(json!({ "action": "pid" })).is_ok());
        let first = engine.worker().expect("a worker");
        thread::sleep(Duration::from_millis(700));
        assert_eq!(engine.worker(), Some(first), "kept up through three idle periods");

        engine.stop();
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.is_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!engine.is_running(), "stopped at once");
        assert!(engine.request(json!({ "action": "pid" })).is_ok());
        let second = engine.worker().expect("a new worker");
        assert!(second > first, "a new process gets a new number");

        engine.keep_up(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.is_running() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(engine.worker(), None, "no longer kept up: the idle stop is back");
    }

    #[test]
    fn no_worker_binary_is_engine_missing() {
        let engine = Engine::start(EngineConfig {
            locate: Box::new(|| None),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        });
        let missing = engine.request(json!({ "action": "runtime-check" }));
        assert_eq!(missing, Err(EngineError::Missing));
        assert_eq!(EngineError::Missing.code(), "engine_missing");

        let scratch = Scratch::new("engine-gone");
        let gone = WorkerCommand::serve(scratch.0.join(worker_file_name()));
        let engine = Engine::start(EngineConfig {
            locate: Box::new(move || Some(gone.clone())),
            idle_stop: IDLE_STOP,
            reply_timeout: REPLY_TIMEOUT,
        });
        assert_eq!(engine.request(json!({ "action": "runtime-check" })), Err(EngineError::Missing));
    }

    #[test]
    fn the_worker_is_looked_up_in_order() {
        let scratch = Scratch::new("engine-locate");
        let (dev, exe, resources) = (scratch.0.join("dev"), scratch.0.join("exe"), scratch.0.join("resources"));
        for dir in [&dev, &exe, &resources] {
            fs::create_dir_all(dir).expect("dir");
        }
        let dev_worker = dev.join("my-worker");
        let find = |env: Option<&Path>| {
            locate_worker(env.map(|path| path.as_os_str().to_owned()), Some(&exe), Some(&resources))
        };
        assert_eq!(find(None), None);
        fs::write(resources.join(worker_file_name()), b"").expect("resource worker");
        assert_eq!(find(None), Some(resources.join(worker_file_name())));
        fs::write(exe.join(worker_file_name()), b"").expect("exe worker");
        assert_eq!(find(None), Some(exe.join(worker_file_name())));
        assert_eq!(find(Some(&dev_worker)), Some(exe.join(worker_file_name())), "a missing override is skipped");
        fs::write(&dev_worker, b"").expect("dev worker");
        assert_eq!(find(Some(&dev_worker)), Some(dev_worker.clone()));
        assert_eq!(locate_worker(Some(OsString::new()), Some(&exe), None), Some(exe.join(worker_file_name())));
    }
}
