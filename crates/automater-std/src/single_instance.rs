//! Cross-platform single-instance lock and `(args, cwd)` IPC forwarding
//! replacing `tauri-plugin-single-instance`.
//!
//! - **Unix**: `flock(LOCK_EX | LOCK_NB)` on `<dir>/<id>.lock` (`0o600`) inside a
//!   verified private runtime directory (`$XDG_RUNTIME_DIR/automater-si` or
//!   `/tmp/automater-si-<uid>`), paired with a `0o600` `UnixListener` socket.
//! - **Windows**: Named kernel mutex `Local\AutomaterSI_<id>` (`CreateMutexW`) paired
//!   with an authenticated loopback `TcpListener` (`127.0.0.1:0` + 32-byte CSPRNG hex token).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_IPC_PAYLOAD_BYTES: usize = 64 * 1024;
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(windows)]
const WINDOWS_IPC_ACK: u8 = 0x06;

pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    SecondaryForwarded,
}

pub struct SingleInstanceGuard {
    stop: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
    #[cfg(unix)]
    sock_path: PathBuf,
    #[cfg(unix)]
    lock_file: std::fs::File,
    #[cfg(windows)]
    endpoint_path: PathBuf,
    #[cfg(windows)]
    endpoint_token: String,
    #[cfg(windows)]
    local_port: u16,
    #[cfg(windows)]
    mutex_handle: SendHandle,
}

#[cfg(windows)]
struct SendHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for SendHandle {}
#[cfg(windows)]
unsafe impl Sync for SendHandle {}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);

        #[cfg(unix)]
        {
            // Wake `UnixListener::accept()` before joining, then unlink the socket
            // while we still hold the exclusive `flock` so a successor Primary's
            // socket can never be unlinked.
            let _ = std::os::unix::net::UnixStream::connect(&self.sock_path);
            if let Some(handle) = self.listener_thread.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&self.sock_path);
            use std::os::unix::io::AsRawFd;
            unsafe {
                let _ = libc::flock(self.lock_file.as_raw_fd(), libc::LOCK_UN);
            }
        }

        #[cfg(windows)]
        {
            // Verify our token still matches the endpoint file before unlinking so
            // we never remove a successor Primary's endpoint file.
            if let Ok(raw) = std::fs::read_to_string(&self.endpoint_path) {
                if let Some((_, file_token)) = raw.trim().split_once(':') {
                    if ct_eq(file_token.as_bytes(), self.endpoint_token.as_bytes()) {
                        let _ = std::fs::remove_file(&self.endpoint_path);
                    }
                }
            }
            let _ = std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], self.local_port)),
                Duration::from_millis(100),
            );
            if let Some(handle) = self.listener_thread.take() {
                let _ = handle.join();
            }
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.mutex_handle.0);
            }
        }

        #[cfg(not(any(unix, windows)))]
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
    }
}

fn sanitize_identifier(identifier: &str) -> String {
    let mut sanitized: String = identifier
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push_str("default");
    }
    // Keep socket / mutex filenames comfortably below Unix `sun_path` limits (~104 bytes).
    if sanitized.len() > 48 {
        let digest = crate::sha256::sha256_hex(identifier.as_bytes());
        sanitized.truncate(31);
        sanitized.push('_');
        sanitized.push_str(&digest[..16]);
    }
    sanitized
}

/// Acquire the primary single-instance lock for `identifier` or forward the current
/// process `(args, cwd)` to the running primary instance.
pub fn acquire_or_forward<F>(
    identifier: &str,
    callback: F,
) -> Result<SingleInstanceOutcome, String>
where
    F: Fn(Vec<String>, String) + Send + Sync + 'static,
{
    let args: Vec<String> = std::env::args().collect();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    #[cfg(unix)]
    {
        let dir = resolve_unix_runtime_dir(identifier)?;
        acquire_or_forward_unix(&dir, identifier, args, cwd, callback)
    }

    #[cfg(windows)]
    {
        let dir = resolve_windows_runtime_dir()?;
        acquire_or_forward_windows(&dir, identifier, false, args, cwd, callback)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (identifier, args, cwd, callback);
        Err("single_instance is unsupported on this platform".to_string())
    }
}

/// Acquire the single-instance lock or exit `0` if forwarded to an already-running primary.
/// If an unexpected lock/IPC setup error occurs, logs to `stderr` and returns `None` so
/// the application still boots gracefully.
pub fn ensure_single_instance<F>(identifier: &str, callback: F) -> Option<SingleInstanceGuard>
where
    F: Fn(Vec<String>, String) + Send + Sync + 'static,
{
    match acquire_or_forward(identifier, callback) {
        Ok(SingleInstanceOutcome::Primary(guard)) => Some(guard),
        Ok(SingleInstanceOutcome::SecondaryForwarded) => std::process::exit(0),
        Err(err) => {
            eprintln!("single-instance coordination failed for {identifier:?}: {err}");
            None
        }
    }
}

/// Deterministic directory-scoped variant of [`acquire_or_forward`] for testing and
/// custom runtime directories without exiting the process.
pub fn acquire_or_forward_in_dir<F>(
    dir: &Path,
    identifier: &str,
    args: Vec<String>,
    cwd: String,
    callback: F,
) -> Result<SingleInstanceOutcome, String>
where
    F: Fn(Vec<String>, String) + Send + Sync + 'static,
{
    #[cfg(unix)]
    {
        ensure_private_unix_dir(dir)?;
        acquire_or_forward_unix(dir, identifier, args, cwd, callback)
    }

    #[cfg(windows)]
    {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("failed creating {}: {e}", dir.display()))?;
        acquire_or_forward_windows(dir, identifier, true, args, cwd, callback)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (dir, identifier, args, cwd, callback);
        Err("single_instance is unsupported on this platform".to_string())
    }
}

trait SetReadTimeout {
    fn set_read_timeout(&self, dur: Option<Duration>) -> std::io::Result<()>;
}

#[cfg(unix)]
impl SetReadTimeout for std::os::unix::net::UnixStream {
    fn set_read_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        std::os::unix::net::UnixStream::set_read_timeout(self, dur)
    }
}

impl SetReadTimeout for std::net::TcpStream {
    fn set_read_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        std::net::TcpStream::set_read_timeout(self, dur)
    }
}

fn read_bounded_json<S: Read + SetReadTimeout>(
    reader: &mut S,
) -> Result<automater_json::Value, String> {
    read_bounded_json_with_timeout(reader, IPC_IO_TIMEOUT)
}

fn read_bounded_json_with_timeout<S: Read + SetReadTimeout>(
    reader: &mut S,
    timeout: Duration,
) -> Result<automater_json::Value, String> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("IPC read deadline exceeded".to_string());
        }
        let _ = reader.set_read_timeout(Some(remaining));
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_IPC_PAYLOAD_BYTES {
                    return Err("IPC payload exceeded 64 KiB limit".to_string());
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("IPC read error: {e}")),
        }
    }
    automater_json::from_slice(&buf).map_err(|e| format!("invalid IPC JSON: {e}"))
}

fn extract_args_and_cwd(val: &automater_json::Value) -> Option<(Vec<String>, String)> {
    let obj = val.as_object()?;
    let arr = obj.get("args")?.as_array()?;
    let mut args = Vec::with_capacity(arr.len());
    for item in arr {
        args.push(item.as_str()?.to_string());
    }
    let cwd = obj
        .get("cwd")
        .and_then(automater_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    Some((args, cwd))
}

// ---------------------------------------------------------------------------
// Unix implementation (`flock` + `UnixListener`)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn verify_owned_dir(path: &Path, expected_uid: u32, tighten_perms: bool) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed stating {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "{} is not a real directory (symlink or non-dir rejected)",
            path.display()
        ));
    }
    if meta.uid() != expected_uid {
        return Err(format!(
            "{} is owned by uid {}, expected {}",
            path.display(),
            meta.uid(),
            expected_uid
        ));
    }
    if (meta.mode() & 0o077) != 0 {
        if tighten_perms {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("failed tightening permissions on {}: {e}", path.display()))?;
            let recheck = std::fs::symlink_metadata(path)
                .map_err(|e| format!("failed restating {}: {e}", path.display()))?;
            if (recheck.mode() & 0o077) != 0 {
                return Err(format!("{} has unsafe group/other permissions", path.display()));
            }
        } else {
            return Err(format!("{} has unsafe group/other permissions", path.display()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn ensure_private_unix_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;

    let uid = unsafe { libc::geteuid() };
    if !dir.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("failed creating {}: {e}", dir.display()))?;
    }
    verify_owned_dir(dir, uid, true)
}

#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
const MAX_UNIX_SOCK_PATH_BYTES: usize = 103;

#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
fn unix_sock_path_fits(dir: &Path, sanitized_id: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    dir.join(format!("{sanitized_id}.sock"))
        .as_os_str()
        .as_bytes()
        .len()
        <= MAX_UNIX_SOCK_PATH_BYTES
}

#[cfg(unix)]
fn resolve_unix_runtime_dir(identifier: &str) -> Result<PathBuf, String> {
    let uid = unsafe { libc::geteuid() };

    // On macOS, always use the stable per-user `/tmp/automater-si-<uid>` directory
    // (independent of per-shell `$TMPDIR` / `XDG_RUNTIME_DIR`) so launches from Finder,
    // LaunchAgent, and terminal shells all share the exact same single-instance lock.
    #[cfg(not(target_os = "macos"))]
    {
        let sanitized_id = sanitize_identifier(identifier);
        if let Some(xdg_os) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            let xdg_path = PathBuf::from(xdg_os);
            if xdg_path.is_absolute() && verify_owned_dir(&xdg_path, uid, false).is_ok() {
                let sub = xdg_path.join("automater-si");
                if unix_sock_path_fits(&sub, &sanitized_id) && ensure_private_unix_dir(&sub).is_ok()
                {
                    return Ok(sub);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    let _ = identifier;

    let fallback = PathBuf::from(format!("/tmp/automater-si-{uid}"));
    ensure_private_unix_dir(&fallback)?;
    Ok(fallback)
}

#[cfg(target_os = "linux")]
fn peer_uid_matches_self(stream: &std::os::unix::net::UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: libc::uid_t::MAX,
        gid: libc::gid_t::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
        return false;
    }
    cred.uid == unsafe { libc::geteuid() }
}

#[cfg(target_os = "macos")]
fn peer_uid_matches_self(stream: &std::os::unix::net::UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut euid: libc::uid_t = libc::uid_t::MAX;
    let mut egid: libc::gid_t = libc::gid_t::MAX;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    if rc != 0 {
        return false;
    }
    euid == unsafe { libc::geteuid() }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn peer_uid_matches_self(_stream: &std::os::unix::net::UnixStream) -> bool {
    true
}

#[cfg(unix)]
fn acquire_or_forward_unix<F>(
    dir: &Path,
    identifier: &str,
    args: Vec<String>,
    cwd: String,
    callback: F,
) -> Result<SingleInstanceOutcome, String>
where
    F: Fn(Vec<String>, String) + Send + Sync + 'static,
{
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    let id = sanitize_identifier(identifier);
    let lock_path = dir.join(format!("{id}.lock"));
    let sock_path = dir.join(format!("{id}.sock"));

    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|e| format!("failed opening lock file {}: {e}", lock_path.display()))?;

    let lock_rc = loop {
        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break Err(err);
    };

    match lock_rc {
        Ok(()) => {
            let _ = std::fs::remove_file(&sock_path);
            let listener = UnixListener::bind(&sock_path)
                .map_err(|e| format!("failed binding {}: {e}", sock_path.display()))?;
            std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("failed setting 0600 on {}: {e}", sock_path.display()))?;

            let stop = Arc::new(AtomicBool::new(false));
            let stop_worker = Arc::clone(&stop);
            let cb = Arc::new(callback);

            let listener_thread = std::thread::Builder::new()
                .name("automater-single-instance".into())
                .spawn(move || {
                    for incoming in listener.incoming() {
                        if stop_worker.load(Ordering::SeqCst) {
                            break;
                        }
                        match incoming {
                            Ok(mut stream) => {
                                if !peer_uid_matches_self(&stream) {
                                    continue;
                                }
                                if let Ok(val) = read_bounded_json(&mut stream) {
                                    if let Some((fwd_args, fwd_cwd)) = extract_args_and_cwd(&val) {
                                        cb(fwd_args, fwd_cwd);
                                    }
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => {
                                if stop_worker.load(Ordering::SeqCst) {
                                    break;
                                }
                            }
                        }
                    }
                })
                .map_err(|e| format!("failed spawning single-instance listener thread: {e}"))?;

            Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
                stop,
                listener_thread: Some(listener_thread),
                sock_path,
                lock_file,
            }))
        }
        Err(err)
            if matches!(
                err.raw_os_error(),
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
            ) =>
        {
            drop(lock_file);
            let payload = automater_json::to_vec(&automater_json::json!({
                "args": args,
                "cwd": cwd,
            }))
            .map_err(|e| format!("failed serializing IPC payload: {e}"))?;

            let mut last_err = None;
            for attempt in 0..8 {
                match UnixStream::connect(&sock_path) {
                    Ok(mut stream) => {
                        let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                        stream
                            .write_all(&payload)
                            .and_then(|_| stream.flush())
                            .map_err(|e| format!("failed sending IPC payload: {e}"))?;
                        let _ = stream.shutdown(std::net::Shutdown::Write);
                        return Ok(SingleInstanceOutcome::SecondaryForwarded);
                    }
                    Err(e) => {
                        last_err = Some(e);
                        if attempt < 7 {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            }
            Err(format!(
                "failed connecting to primary instance socket {}: {}",
                sock_path.display(),
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "unknown error".into())
            ))
        }
        Err(err) => Err(format!("flock failed on {}: {err}", lock_path.display())),
    }
}

// ---------------------------------------------------------------------------
// Windows implementation (`CreateMutexW` + authenticated loopback TCP)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn resolve_windows_runtime_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|p| PathBuf::from(p).join("Temp"))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("automater-si");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating {}: {e}", dir.display()))?;
    Ok(dir)
}

#[cfg(any(windows, test))]
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    core::hint::black_box(diff) == 0
}

#[cfg(any(windows, test))]
fn windows_endpoint_filename(sanitized_id: &str, session_id: u32) -> String {
    format!("{sanitized_id}.s{session_id}.endpoint")
}

#[cfg(windows)]
fn current_windows_session_id() -> u32 {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    let mut session_id: u32 = 0;
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
    if ok != 0 {
        session_id
    } else {
        0
    }
}

#[cfg(windows)]
fn acquire_or_forward_windows<F>(
    dir: &Path,
    identifier: &str,
    scope_mutex_to_dir: bool,
    args: Vec<String>,
    cwd: String,
    callback: F,
) -> Result<SingleInstanceOutcome, String>
where
    F: Fn(Vec<String>, String) + Send + Sync + 'static,
{
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let id = sanitize_identifier(identifier);
    let mutex_name = if scope_mutex_to_dir {
        let dir_hash = crate::sha256::sha256_hex(dir.to_string_lossy().as_bytes());
        format!("Local\\AutomaterSI_{}_{}", &dir_hash[..12], id)
    } else {
        format!("Local\\AutomaterSI_{id}")
    };
    let wide_name: Vec<u16> = mutex_name.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide_name.as_ptr()) };
    if handle.is_null() {
        return Err(format!(
            "CreateMutexW({mutex_name}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let last_err = unsafe { GetLastError() };
    let session_id = current_windows_session_id();
    let endpoint_path = dir.join(windows_endpoint_filename(&id, session_id));

    if last_err != ERROR_ALREADY_EXISTS {
        // Unlink any stale endpoint left by a previous crashed Primary immediately
        // after acquiring the per-session `Local\` mutex.
        let _ = std::fs::remove_file(&endpoint_path);

        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(e) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(format!("failed binding loopback listener: {e}"));
            }
        };
        let local_port = match listener.local_addr() {
            Ok(a) => a.port(),
            Err(e) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(format!("failed reading local listener port: {e}"));
            }
        };

        let token_bytes = match crate::rand::random_array::<32>() {
            Ok(b) => b,
            Err(e) => {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(format!("CSPRNG failure: {e}"));
            }
        };
        let token = crate::hex::encode(token_bytes);
        let endpoint_contents = format!("{local_port}:{token}");
        let tmp_endpoint = dir.join(format!(
            ".{id}.s{session_id}.{}.endpoint.tmp",
            std::process::id()
        ));
        if let Err(e) = std::fs::write(&tmp_endpoint, endpoint_contents.as_bytes())
            .and_then(|_| std::fs::rename(&tmp_endpoint, &endpoint_path))
        {
            let _ = std::fs::remove_file(&tmp_endpoint);
            unsafe {
                CloseHandle(handle);
            }
            return Err(format!(
                "failed writing endpoint file {}: {e}",
                endpoint_path.display()
            ));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let expected_token = token.clone();
        let cb = Arc::new(callback);

        let listener_thread = match std::thread::Builder::new()
            .name("automater-single-instance".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_worker.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(mut stream) = incoming {
                        if let Ok(val) = read_bounded_json(&mut stream) {
                            let tok_ok = val
                                .get("token")
                                .and_then(automater_json::Value::as_str)
                                .map(|t| ct_eq(t.as_bytes(), expected_token.as_bytes()))
                                .unwrap_or(false);
                            if tok_ok {
                                if let Some((fwd_args, fwd_cwd)) = extract_args_and_cwd(&val) {
                                    cb(fwd_args, fwd_cwd);
                                    let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                                    let _ = stream.write_all(&[WINDOWS_IPC_ACK]);
                                    let _ = stream.flush();
                                }
                            }
                        }
                    }
                }
            }) {
            Ok(t) => t,
            Err(e) => {
                let _ = std::fs::remove_file(&endpoint_path);
                unsafe {
                    CloseHandle(handle);
                }
                return Err(format!("failed spawning single-instance thread: {e}"));
            }
        };

        Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
            stop,
            listener_thread: Some(listener_thread),
            endpoint_path,
            endpoint_token: token,
            local_port,
            mutex_handle: SendHandle(handle),
        }))
    } else {
        unsafe {
            CloseHandle(handle);
        }
        let mut last_io_err = String::from("endpoint file not ready");
        for attempt in 0..10 {
            if let Ok(raw) = std::fs::read_to_string(&endpoint_path) {
                if let Some((port_str, token)) = raw.trim().split_once(':') {
                    if let Ok(port) = port_str.parse::<u16>() {
                        if !token.is_empty() {
                            let addr = SocketAddr::from(([127, 0, 0, 1], port));
                            match TcpStream::connect_timeout(&addr, IPC_IO_TIMEOUT) {
                                Ok(mut stream) => {
                                    let _ = stream.set_write_timeout(Some(IPC_IO_TIMEOUT));
                                    let payload = automater_json::to_vec(&automater_json::json!({
                                        "token": token,
                                        "args": args,
                                        "cwd": cwd,
                                    }))
                                    .map_err(|e| format!("failed serializing IPC JSON: {e}"))?;
                                    if let Err(e) = stream
                                        .write_all(&payload)
                                        .and_then(|_| stream.flush())
                                    {
                                        last_io_err = format!("failed sending IPC JSON: {e}");
                                    } else {
                                        let _ = stream.shutdown(std::net::Shutdown::Write);
                                        let _ = stream.set_read_timeout(Some(IPC_IO_TIMEOUT));
                                        let mut ack = [0u8; 1];
                                        match stream.read_exact(&mut ack) {
                                            Ok(()) if ack[0] == WINDOWS_IPC_ACK => {
                                                return Ok(SingleInstanceOutcome::SecondaryForwarded);
                                            }
                                            Ok(_) => {
                                                last_io_err =
                                                    "unexpected IPC ack from primary".to_string();
                                            }
                                            Err(e) => {
                                                last_io_err = format!(
                                                    "failed reading primary IPC ack: {e}"
                                                );
                                            }
                                        }
                                    }
                                }
                                Err(e) => last_io_err = e.to_string(),
                            }
                        }
                    }
                }
            }
            if attempt < 9 {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        Err(format!(
            "failed forwarding to primary single-instance endpoint {}: {last_io_err}",
            endpoint_path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn identifier_sanitization_replaces_special_chars_and_bounds_length() {
        assert_eq!(
            sanitize_identifier("com.example.app"),
            "com_example_app"
        );
        assert_eq!(sanitize_identifier(""), "default");
        let long = "a".repeat(200);
        let s = sanitize_identifier(&long);
        assert_eq!(s.len(), 48);
    }

    #[test]
    fn primary_and_secondary_forward_args_and_cwd_and_release_on_drop() {
        // Keep test directory and identifier short so explicit-dir socket paths
        // stay comfortably below macOS's 103-byte `sun_path` limit.
        #[cfg(unix)]
        let base = PathBuf::from("/tmp");
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let dir = base.join(format!("si-{:08x}", crate::rand::random_u32().unwrap()));

        let (tx, rx) = mpsc::channel::<(Vec<String>, String)>();
        let tx1 = tx.clone();

        let outcome1 = acquire_or_forward_in_dir(
            &dir,
            "ex.app",
            vec!["app".into()],
            "/work/primary".into(),
            move |args, cwd| {
                let _ = tx1.send((args, cwd));
            },
        )
        .unwrap();

        let guard = match outcome1 {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::SecondaryForwarded => panic!("expected Primary"),
        };

        // Secondary instance #1 forwards deep link & cwd
        let outcome2 = acquire_or_forward_in_dir(
            &dir,
            "ex.app",
            vec![
                "/usr/bin/example-app".into(),
                "example-app://auth/callback?code=xyz".into(),
            ],
            "/work/secondary".into(),
            |_, _| panic!("secondary callback must not run"),
        )
        .unwrap();
        assert!(matches!(outcome2, SingleInstanceOutcome::SecondaryForwarded));

        let (recv_args, recv_cwd) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            recv_args,
            vec![
                "/usr/bin/example-app".to_string(),
                "example-app://auth/callback?code=xyz".to_string()
            ]
        );
        assert_eq!(recv_cwd, "/work/secondary");

        // Drop primary guard and verify a new Primary can immediately take over
        drop(guard);

        let outcome3 = acquire_or_forward_in_dir(
            &dir,
            "ex.app",
            vec!["app2".into()],
            "/work/new-primary".into(),
            move |args, cwd| {
                let _ = tx.send((args, cwd));
            },
        )
        .unwrap();
        let guard3 = match outcome3 {
            SingleInstanceOutcome::Primary(g) => g,
            SingleInstanceOutcome::SecondaryForwarded => {
                panic!("expected new Primary after dropping previous guard")
            }
        };
        drop(guard3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_bounded_json_enforces_wall_clock_deadline_against_trickle() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let client_thread = std::thread::spawn(move || {
            if let Ok(mut sock) = std::net::TcpStream::connect(addr) {
                for _ in 0..20 {
                    if sock.write_all(b" ").is_err() {
                        break;
                    }
                    let _ = sock.flush();
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        });

        let (mut server_stream, _) = listener.accept().unwrap();
        let started = Instant::now();
        let err = read_bounded_json_with_timeout(&mut server_stream, Duration::from_millis(120))
            .unwrap_err();
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(500),
            "slow-loris read must fail near wall-clock deadline, took {elapsed:?} (err: {err})"
        );
        drop(server_stream);
        let _ = client_thread.join();
    }

    #[test]
    fn windows_endpoint_filename_includes_session_id() {
        assert_eq!(
            windows_endpoint_filename("com_example_app", 2),
            "com_example_app.s2.endpoint"
        );
    }

    #[test]
    fn ct_eq_compares_auth_tokens_in_constant_time() {
        let token_a = [0x5au8; 32];
        let token_b = [0x5au8; 32];
        assert!(ct_eq(&token_a, &token_b));
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(&token_a, &token_a[..31]));
        assert!(!ct_eq(&token_a[..31], &token_a));

        for idx in 0..32 {
            for bit in 0..8 {
                let mut mutated = token_a;
                mutated[idx] ^= 1u8 << bit;
                assert!(!ct_eq(&token_a, &mutated));
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unix_peer_credentials_accept_same_uid_socket_pair() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(peer_uid_matches_self(&a));
    }

    #[cfg(unix)]
    #[test]
    fn unix_sock_path_length_enforces_sun_path_limit() {
        let id = sanitize_identifier("com.example.app");
        let short_dir = Path::new("/var/folders/ab/0123456789abcdef/T/automater-si");
        assert!(unix_sock_path_fits(short_dir, &id));

        let too_long_dir = PathBuf::from(format!("/{}", "a".repeat(90)));
        assert!(!unix_sock_path_fits(&too_long_dir, &id));
    }
}
