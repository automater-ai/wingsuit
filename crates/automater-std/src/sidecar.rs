//! First-party sidecar and child process streamer replacing `tauri-plugin-shell`'s
//! Rust sidecar API.
//!
//! Resolves Tauri `externalBin` sidecars beside `current_exe()`, spawns piped
//! subprocesses (`CREATE_NO_WINDOW` on Windows), streams line-oriented `Stdout` and
//! `Stderr` chunks over `tokio::sync::mpsc`, and emits `SidecarEvent::Terminated`
//! after both output streams reach EOF.

use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const READER_DRAIN_GRACE: Duration = Duration::from_millis(250);
const READER_DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

struct ReaderSync {
    done_count: Mutex<u8>,
    cvar: Condvar,
    out_done: AtomicBool,
    err_done: AtomicBool,
    out_in_pipe_read: AtomicBool,
    err_in_pipe_read: AtomicBool,
    progress_seq: AtomicU64,
}

impl ReaderSync {
    fn new() -> Self {
        Self {
            done_count: Mutex::new(0),
            cvar: Condvar::new(),
            out_done: AtomicBool::new(false),
            err_done: AtomicBool::new(false),
            out_in_pipe_read: AtomicBool::new(false),
            err_in_pipe_read: AtomicBool::new(false),
            progress_seq: AtomicU64::new(0),
        }
    }

    /// Snapshot whether every unfinished reader thread is currently blocked inside an OS
    /// pipe `read` (as opposed to blocked in `mpsc::Sender::blocking_send` due to consumer
    /// backpressure), along with the current `progress_seq`.
    fn idle_pipe_snapshot(&self) -> Option<u64> {
        let seq_before = self.progress_seq.load(Ordering::Acquire);
        let out_idle =
            self.out_done.load(Ordering::Acquire) || self.out_in_pipe_read.load(Ordering::Acquire);
        let err_idle =
            self.err_done.load(Ordering::Acquire) || self.err_in_pipe_read.load(Ordering::Acquire);
        let seq_after = self.progress_seq.load(Ordering::Acquire);
        if seq_before == seq_after && out_idle && err_idle {
            Some(seq_after)
        } else {
            None
        }
    }
}

fn kill_and_reap_child(shared_child: &Mutex<Child>) {
    let mut guard = shared_child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = guard.kill();
    let _ = guard.wait();
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminatedPayload {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SidecarEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Error(String),
    Terminated(TerminatedPayload),
}

/// Compile-time Rust target triple used by Tauri `externalBin` sidecar naming.
pub const fn current_target_triple() -> &'static str {
    if cfg!(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_arch = "aarch64", target_os = "windows", target_env = "msvc")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(all(target_arch = "x86", target_os = "windows", target_env = "msvc")) {
        "i686-pc-windows-msvc"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows", target_env = "gnu")) {
        "x86_64-pc-windows-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "musl")) {
        "x86_64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux", target_env = "gnu")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux", target_env = "musl")) {
        "aarch64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "arm", target_os = "linux")) {
        "armv7-unknown-linux-gnueabihf"
    } else if cfg!(all(target_arch = "x86", target_os = "linux")) {
        "i686-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "android")) {
        "aarch64-linux-android"
    } else if cfg!(all(target_arch = "aarch64", target_os = "ios")) {
        "aarch64-apple-ios"
    } else if cfg!(all(target_arch = "x86_64", target_os = "freebsd")) {
        "x86_64-unknown-freebsd"
    } else {
        "unknown"
    }
}

fn resolve_sidecar_path_from_dir(
    exe_dir: &Path,
    name: &str,
    target_triple: &str,
    exe_ext: &str,
) -> Result<PathBuf, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("sidecar name must not be empty".to_string());
    }
    let stripped = trimmed
        .strip_prefix("binaries/")
        .or_else(|| trimmed.strip_prefix("binaries\\"))
        .unwrap_or(trimmed);
    let base = if !exe_ext.is_empty() {
        stripped.strip_suffix(exe_ext).unwrap_or(stripped)
    } else {
        stripped
    };

    if base.is_empty()
        || base.contains("..")
        || base.contains('/')
        || base.contains('\\')
        || base.contains('\0')
    {
        return Err(format!("invalid sidecar binary name {name:?}"));
    }

    let candidates = [
        exe_dir.join(format!("{base}{exe_ext}")),
        exe_dir.join(format!("{base}-{target_triple}{exe_ext}")),
        exe_dir
            .join("binaries")
            .join(format!("{base}-{target_triple}{exe_ext}")),
        exe_dir.join("binaries").join(format!("{base}{exe_ext}")),
    ];

    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }

    let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    Err(format!(
        "sidecar {name:?} not found (searched: {})",
        searched.join(", ")
    ))
}

/// Resolve a bundled Tauri sidecar executable path relative to `std::env::current_exe()`.
pub fn resolve_sidecar_path(name: &str) -> Result<PathBuf, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("failed to resolve current_exe: {e}"))?;
    let exe_dir = current_exe.parent().ok_or_else(|| {
        format!(
            "current executable {} has no parent directory",
            current_exe.display()
        )
    })?;
    let ext = if cfg!(windows) { ".exe" } else { "" };
    resolve_sidecar_path_from_dir(exe_dir, name, current_target_triple(), ext)
}

#[derive(Clone, Debug)]
enum EnvMutation {
    Clear,
    Set(OsString, OsString),
    Remove(OsString),
}

#[derive(Clone, Debug)]
pub struct SidecarCommand {
    program: PathBuf,
    args: Vec<OsString>,
    env_ops: Vec<EnvMutation>,
    current_dir: Option<PathBuf>,
}

impl SidecarCommand {
    pub fn sidecar(name: &str) -> Result<Self, String> {
        Ok(Self::new(resolve_sidecar_path(name)?))
    }

    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env_ops: Vec::new(),
            current_dir: None,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, key: impl Into<OsString>, val: impl Into<OsString>) -> Self {
        self.env_ops.push(EnvMutation::Set(key.into(), val.into()));
        self
    }

    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        for (k, v) in vars {
            self.env_ops.push(EnvMutation::Set(k.into(), v.into()));
        }
        self
    }

    pub fn env_clear(mut self) -> Self {
        self.env_ops.push(EnvMutation::Clear);
        self
    }

    pub fn env_remove(mut self, key: impl AsRef<OsStr>) -> Self {
        self.env_ops
            .push(EnvMutation::Remove(key.as_ref().to_os_string()));
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    pub fn spawn(self) -> Result<(tokio::sync::mpsc::Receiver<SidecarEvent>, SidecarChild), String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for op in &self.env_ops {
            match op {
                EnvMutation::Clear => {
                    cmd.env_clear();
                }
                EnvMutation::Set(k, v) => {
                    cmd.env(k, v);
                }
                EnvMutation::Remove(k) => {
                    cmd.env_remove(k);
                }
            }
        }

        if let Some(ref dir) = self.current_dir {
            cmd.current_dir(dir);
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed spawning {}: {e}", self.program.display()))?;

        let pid = child.id();
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err("failed capturing child stdout pipe".to_string());
        };
        let Some(stderr) = child.stderr.take() else {
            drop(stdin);
            drop(stdout);
            let _ = child.kill();
            let _ = child.wait();
            return Err("failed capturing child stderr pipe".to_string());
        };

        let shared_child = Arc::new(Mutex::new(child));
        let (tx, rx) = tokio::sync::mpsc::channel::<SidecarEvent>(256);
        let reader_sync = Arc::new(ReaderSync::new());

        struct ReaderDoneGuard {
            sync: Arc<ReaderSync>,
            is_stderr: bool,
        }
        impl Drop for ReaderDoneGuard {
            fn drop(&mut self) {
                if self.is_stderr {
                    self.sync.err_in_pipe_read.store(false, Ordering::Release);
                    self.sync.err_done.store(true, Ordering::Release);
                } else {
                    self.sync.out_in_pipe_read.store(false, Ordering::Release);
                    self.sync.out_done.store(true, Ordering::Release);
                }
                self.sync.progress_seq.fetch_add(1, Ordering::Release);
                let mut done = self
                    .sync
                    .done_count
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *done = done.saturating_add(1);
                self.sync.cvar.notify_all();
            }
        }

        let tx_out = tx.clone();
        let out_sync = Arc::clone(&reader_sync);
        if let Err(e) = std::thread::Builder::new()
            .name(format!("automater-sidecar-out-{pid}"))
            .spawn(move || {
                let _done_guard = ReaderDoneGuard {
                    sync: Arc::clone(&out_sync),
                    is_stderr: false,
                };
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    out_sync.progress_seq.fetch_add(1, Ordering::Release);
                    out_sync.out_in_pipe_read.store(true, Ordering::Release);
                    let read_res = reader.read_until(b'\n', &mut line);
                    out_sync.out_in_pipe_read.store(false, Ordering::Release);
                    out_sync.progress_seq.fetch_add(1, Ordering::Release);
                    match read_res {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx_out.blocking_send(SidecarEvent::Stdout(line)).is_err() {
                                break;
                            }
                            out_sync.progress_seq.fetch_add(1, Ordering::Release);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let _ = tx_out.blocking_send(SidecarEvent::Error(e.to_string()));
                            break;
                        }
                    }
                }
            })
        {
            drop(stdin);
            drop(stderr);
            kill_and_reap_child(&shared_child);
            return Err(format!("failed spawning sidecar stdout thread: {e}"));
        }

        let tx_err = tx.clone();
        let err_sync = Arc::clone(&reader_sync);
        if let Err(e) = std::thread::Builder::new()
            .name(format!("automater-sidecar-err-{pid}"))
            .spawn(move || {
                let _done_guard = ReaderDoneGuard {
                    sync: Arc::clone(&err_sync),
                    is_stderr: true,
                };
                let mut reader = BufReader::new(stderr);
                loop {
                    let mut line = Vec::new();
                    err_sync.progress_seq.fetch_add(1, Ordering::Release);
                    err_sync.err_in_pipe_read.store(true, Ordering::Release);
                    let read_res = reader.read_until(b'\n', &mut line);
                    err_sync.err_in_pipe_read.store(false, Ordering::Release);
                    err_sync.progress_seq.fetch_add(1, Ordering::Release);
                    match read_res {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx_err.blocking_send(SidecarEvent::Stderr(line)).is_err() {
                                break;
                            }
                            err_sync.progress_seq.fetch_add(1, Ordering::Release);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let _ = tx_err.blocking_send(SidecarEvent::Error(e.to_string()));
                            break;
                        }
                    }
                }
            })
        {
            drop(stdin);
            kill_and_reap_child(&shared_child);
            return Err(format!("failed spawning sidecar stderr thread: {e}"));
        }

        let reaper_child = Arc::clone(&shared_child);
        if let Err(e) = std::thread::Builder::new()
            .name(format!("automater-sidecar-wait-{pid}"))
            .spawn(move || {
                // Reap the direct child first (polling `try_wait()` with short backoff rather
                // than holding the mutex across a blocking `wait()`, so `SidecarChild::kill()`
                // never deadlocks). Waiting on the child first ensures a detached grandchild
                // that inherited stdout/stderr cannot hang `Terminated` delivery indefinitely.
                let mut sleep_ms = 1u64;
                let status_res = loop {
                    let poll = {
                        let mut guard = reaper_child
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.try_wait()
                    };
                    match poll {
                        Ok(Some(status)) => break Ok(status),
                        Ok(None) => {
                            std::thread::sleep(Duration::from_millis(sleep_ms));
                            sleep_ms = match sleep_ms {
                                1 => 2,
                                2 => 5,
                                _ => 10,
                            };
                        }
                        Err(e) => break Err(e),
                    }
                };

                // Wait for both stdout/stderr readers to reach EOF while decoupling OS pipe
                // inactivity from bounded mpsc channel backpressure. Only break early for a
                // lingering grandchild pipe when BOTH:
                //   (a) every unfinished reader is currently blocked inside OS pipe `read`
                //       (NOT blocked in `blocking_send`), AND
                //   (b) `progress_seq` has not changed for `READER_DRAIN_GRACE`.
                let mut idle_state: Option<(Instant, u64)> = None;
                let mut done = reader_sync
                    .done_count
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                while *done < 2 {
                    match reader_sync.idle_pipe_snapshot() {
                        Some(seq) => match idle_state {
                            Some((since, prev_seq)) if prev_seq == seq => {
                                if since.elapsed() >= READER_DRAIN_GRACE {
                                    break;
                                }
                            }
                            _ => {
                                idle_state = Some((Instant::now(), seq));
                            }
                        },
                        None => {
                            idle_state = None;
                        }
                    }

                    let wait_for = match idle_state {
                        Some((since, _)) => READER_DRAIN_GRACE
                            .saturating_sub(since.elapsed())
                            .min(READER_DRAIN_POLL_INTERVAL),
                        None => READER_DRAIN_POLL_INTERVAL,
                    };
                    if wait_for.is_zero() {
                        continue;
                    }
                    let (guard, _) = reader_sync
                        .cvar
                        .wait_timeout(done, wait_for)
                        .unwrap_or_else(|e| e.into_inner());
                    done = guard;
                }
                drop(done);

                match status_res {
                    Ok(status) => {
                        let code = status.code();
                        #[cfg(unix)]
                        let signal = {
                            use std::os::unix::process::ExitStatusExt;
                            status.signal()
                        };
                        #[cfg(not(unix))]
                        let signal = None;

                        let _ = tx.blocking_send(SidecarEvent::Terminated(TerminatedPayload {
                            code,
                            signal,
                        }));
                    }
                    Err(e) => {
                        let _ = tx.blocking_send(SidecarEvent::Error(e.to_string()));
                        let _ = tx.blocking_send(SidecarEvent::Terminated(TerminatedPayload {
                            code: None,
                            signal: None,
                        }));
                    }
                }
            })
        {
            drop(stdin);
            kill_and_reap_child(&shared_child);
            return Err(format!("failed spawning sidecar wait thread: {e}"));
        }

        Ok((
            rx,
            SidecarChild {
                pid,
                stdin,
                child: shared_child,
            },
        ))
    }
}

pub struct SidecarChild {
    pid: u32,
    stdin: Option<ChildStdin>,
    child: Arc<Mutex<Child>>,
}

impl SidecarChild {
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "sidecar stdin is closed".to_string())?;
        stdin
            .write_all(bytes)
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("failed writing to sidecar stdin: {e}"))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn kill(mut self) -> Result<(), String> {
        drop(self.stdin.take());
        let mut guard = self
            .child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(Some(_)) = guard.try_wait() {
            return Ok(());
        }
        match guard.kill() {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Ok(()),
            #[cfg(windows)]
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                // On Windows, `TerminateProcess` can return `ERROR_ACCESS_DENIED`
                // when the child exits racing with `kill()`.
                if matches!(guard.try_wait(), Ok(Some(_))) {
                    Ok(())
                } else {
                    Err(format!("failed killing sidecar (pid {}): {e}", self.pid))
                }
            }
            Err(e) => Err(format!("failed killing sidecar (pid {}): {e}", self.pid)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_sidecar_path_checks_all_four_candidates() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sidecar-resolve-{}-{}",
            std::process::id(),
            crate::rand::random_u64().unwrap()
        ));
        let bin_dir = dir.join("binaries");
        std::fs::create_dir_all(&bin_dir).unwrap();

        // 4th priority: binaries/<base><ext>
        let c4 = bin_dir.join("automater-runner.exe");
        std::fs::write(&c4, b"4").unwrap();
        assert_eq!(
            resolve_sidecar_path_from_dir(
                &dir,
                "binaries/automater-runner",
                "x86_64-pc-windows-msvc",
                ".exe"
            )
            .unwrap(),
            c4
        );

        // 3rd priority: binaries/<base>-<triple><ext>
        let c3 = bin_dir.join("automater-runner-x86_64-pc-windows-msvc.exe");
        std::fs::write(&c3, b"3").unwrap();
        assert_eq!(
            resolve_sidecar_path_from_dir(
                &dir,
                "binaries\\automater-runner",
                "x86_64-pc-windows-msvc",
                ".exe"
            )
            .unwrap(),
            c3
        );

        // 2nd priority: <base>-<triple><ext>
        let c2 = dir.join("automater-runner-x86_64-pc-windows-msvc.exe");
        std::fs::write(&c2, b"2").unwrap();
        assert_eq!(
            resolve_sidecar_path_from_dir(
                &dir,
                "automater-runner",
                "x86_64-pc-windows-msvc",
                ".exe"
            )
            .unwrap(),
            c2
        );

        // 1st priority: <base><ext>
        let c1 = dir.join("automater-runner.exe");
        std::fs::write(&c1, b"1").unwrap();
        assert_eq!(
            resolve_sidecar_path_from_dir(
                &dir,
                "binaries/automater-runner",
                "x86_64-pc-windows-msvc",
                ".exe"
            )
            .unwrap(),
            c1
        );

        assert!(resolve_sidecar_path_from_dir(&dir, "../evil", "x86_64-unknown-linux-gnu", "").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_streams_stdin_stdout_stderr_and_exit_status() {
        let (mut rx, mut child) = SidecarCommand::new("sh")
            .args([
                "-c",
                "read line; printf 'out:%s:%s\\n' \"$line\" \"$SIDECAR_TEST_VAR\"; printf 'err:warn\\n' >&2; exit 7",
            ])
            .env("SIDECAR_TEST_VAR", "ok")
            .spawn()
            .unwrap();

        assert!(child.pid() > 0);
        child.write(b"ping\n").unwrap();

        let mut stdout_lines = Vec::new();
        let mut stderr_lines = Vec::new();
        let mut term = None;

        while let Some(ev) = rx.recv().await {
            match ev {
                SidecarEvent::Stdout(b) => stdout_lines.push(b),
                SidecarEvent::Stderr(b) => stderr_lines.push(b),
                SidecarEvent::Error(e) => panic!("unexpected sidecar error: {e}"),
                SidecarEvent::Terminated(payload) => {
                    term = Some(payload);
                    break;
                }
            }
        }

        assert_eq!(stdout_lines, vec![b"out:ping:ok\n".to_vec()]);
        assert_eq!(stderr_lines, vec![b"err:warn\n".to_vec()]);
        assert_eq!(
            term,
            Some(TerminatedPayload {
                code: Some(7),
                signal: None,
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_kill_terminates_running_child_and_emits_signal() {
        let (mut rx, child) = SidecarCommand::new("sh")
            .args(["-c", "printf 'ready\\n'; exec sleep 30"])
            .spawn()
            .unwrap();

        let first = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, SidecarEvent::Stdout(b"ready\n".to_vec()));

        child.kill().unwrap();

        let term = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx.recv().await {
                if let SidecarEvent::Terminated(p) = ev {
                    return p;
                }
            }
            panic!("missing Terminated event");
        })
        .await
        .unwrap();

        assert_eq!(term.code, None);
        assert_eq!(term.signal, Some(libc::SIGKILL));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_emits_terminated_promptly_when_grandchild_inherits_stdio() {
        let (mut rx, _child) = SidecarCommand::new("sh")
            .args([
                "-c",
                "sleep 15 & printf 'gpid:%s\\n' \"$!\"; printf 'parent-done\\n'; exit 0",
            ])
            .spawn()
            .unwrap();

        let mut stdout_lines = Vec::new();
        let mut grandchild_pid: Option<i32> = None;
        let started = Instant::now();

        let term = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = rx.recv().await {
                match ev {
                    SidecarEvent::Stdout(bytes) => {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        if let Some(pid_str) = text.strip_prefix("gpid:") {
                            grandchild_pid = pid_str.trim().parse::<i32>().ok();
                        }
                        stdout_lines.push(text);
                    }
                    SidecarEvent::Terminated(payload) => return payload,
                    SidecarEvent::Stderr(_) => {}
                    SidecarEvent::Error(e) => panic!("unexpected sidecar error: {e}"),
                }
            }
            panic!("channel closed without Terminated event");
        })
        .await
        .expect("Terminated event must arrive promptly despite grandchild holding stdout open");

        if let Some(gpid) = grandchild_pid {
            unsafe {
                let _ = libc::kill(gpid, libc::SIGKILL);
            }
        }

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "Terminated took too long: {:?}",
            started.elapsed()
        );
        assert_eq!(
            term,
            TerminatedPayload {
                code: Some(0),
                signal: None,
            }
        );
        assert!(
            stdout_lines.iter().any(|l| l == "parent-done\n"),
            "expected parent output before Terminated, got {stdout_lines:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_drains_burst_larger_than_channel_under_consumer_backpressure() {
        let (mut rx, _child) = SidecarCommand::new("sh")
            .args([
                "-c",
                "i=1; while [ \"$i\" -le 1000 ]; do printf 'line-%d\\n' \"$i\"; i=$((i + 1)); done; exit 0",
            ])
            .spawn()
            .unwrap();

        // Wait longer than READER_DRAIN_GRACE (250ms) so the child exits and fills the
        // 256-slot channel before the consumer reads anything.
        tokio::time::sleep(Duration::from_millis(350)).await;

        let mut lines = Vec::new();
        let mut term = None;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out draining burst output")
        {
            match ev {
                SidecarEvent::Stdout(bytes) => {
                    lines.push(String::from_utf8(bytes).unwrap());
                }
                SidecarEvent::Stderr(bytes) => {
                    panic!("unexpected stderr: {:?}", String::from_utf8_lossy(&bytes));
                }
                SidecarEvent::Error(e) => panic!("unexpected sidecar error: {e}"),
                SidecarEvent::Terminated(payload) => {
                    term = Some(payload);
                    break;
                }
            }
        }

        assert_eq!(lines.len(), 1000);
        assert_eq!(lines.first().map(String::as_str), Some("line-1\n"));
        assert_eq!(lines.last().map(String::as_str), Some("line-1000\n"));
        assert_eq!(
            term,
            Some(TerminatedPayload {
                code: Some(0),
                signal: None,
            })
        );
    }
}
