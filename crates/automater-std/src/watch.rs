//! Cross-platform directory watcher replacing `notify`.
//!
//! - Linux: `inotify` + `poll` + wake-pipe shutdown
//! - Windows: `ReadDirectoryChangesW` + `CancelIoEx` shutdown
//! - macOS: `kqueue` (`EVFILT_VNODE`) directory tree watcher

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecursiveMode {
    Recursive,
    NonRecursive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventKind {
    Create,
    Modify,
    Remove,
    Rescan,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WatchEvent {
    pub kind: EventKind,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn is_overflow(&self) -> bool {
        let lower = self.0.to_ascii_lowercase();
        lower.contains("overflow") || lower.contains("enum_dir") || lower.contains("notify_enum_dir")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self(e.to_string())
    }
}

pub trait EventHandler: Send + 'static {
    fn handle_event(&mut self, event: Result<WatchEvent, Error>);
}

impl<F: FnMut(Result<WatchEvent, Error>) + Send + 'static> EventHandler for F {
    fn handle_event(&mut self, event: Result<WatchEvent, Error>) {
        self(event);
    }
}

pub struct Watcher {
    inner: platform::PlatformWatcher,
}

impl Watcher {
    pub fn new<H: EventHandler>(handler: H) -> Result<Self, Error> {
        Ok(Self {
            inner: platform::PlatformWatcher::new(Box::new(handler))?,
        })
    }

    pub fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<(), Error> {
        self.inner.watch(path, mode)
    }

    pub fn unwatch(&mut self, path: &Path) -> Result<(), Error> {
        self.inner.unwatch(path)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Error, EventHandler, EventKind, RecursiveMode, WatchEvent};
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    struct State {
        // Multiple paths (e.g. hard links) can share one kernel watch.
        wd_to_paths: BTreeMap<i32, BTreeSet<PathBuf>>,
        path_to_wd: BTreeMap<PathBuf, i32>,
        explicit: BTreeMap<PathBuf, RecursiveMode>,
    }

    pub(super) struct PlatformWatcher {
        ino_fd: i32,
        wake_write_fd: i32,
        state: Arc<Mutex<State>>,
        handle: Option<JoinHandle<()>>,
    }

    impl PlatformWatcher {
        pub(super) fn new(mut handler: Box<dyn EventHandler>) -> Result<Self, Error> {
            let ino_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if ino_fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut pipe_fds = [0i32; 2];
            if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } < 0 {
                unsafe { libc::close(ino_fd) };
                return Err(std::io::Error::last_os_error().into());
            }
            let state = Arc::new(Mutex::new(State {
                wd_to_paths: BTreeMap::new(),
                path_to_wd: BTreeMap::new(),
                explicit: BTreeMap::new(),
            }));
            let state_bg = Arc::clone(&state);
            let wake_read_fd = pipe_fds[0];
            let handle = thread::Builder::new()
                .name("automater-watch-inotify".into())
                .spawn(move || {
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        let mut fds = [
                            libc::pollfd {
                                fd: ino_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: wake_read_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];
                        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                        if rc < 0 {
                            let err = std::io::Error::last_os_error();
                            if err.raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            break;
                        }
                        if (fds[1].revents & libc::POLLIN) != 0 {
                            break;
                        }
                        if (fds[0].revents & libc::POLLIN) != 0 {
                            loop {
                                let n = unsafe {
                                    libc::read(ino_fd, buf.as_mut_ptr().cast(), buf.len())
                                };
                                if n <= 0 {
                                    break;
                                }
                                let mut off = 0usize;
                                let total = n as usize;
                                while off + std::mem::size_of::<libc::inotify_event>() <= total {
                                    let ev: libc::inotify_event = unsafe {
                                        std::ptr::read_unaligned(buf.as_ptr().add(off).cast())
                                    };
                                    let name_start = off + std::mem::size_of::<libc::inotify_event>();
                                    let name_end = (name_start + ev.len as usize).min(total);
                                    let raw_name = &buf[name_start..name_end];
                                    let nul = raw_name
                                        .iter()
                                        .position(|&b| b == 0)
                                        .unwrap_or(raw_name.len());
                                    let name = std::ffi::OsStr::from_bytes(&raw_name[..nul]);

                                    if (ev.mask & libc::IN_Q_OVERFLOW) != 0 {
                                        handler.handle_event(Ok(WatchEvent {
                                            kind: EventKind::Rescan,
                                            paths: Vec::new(),
                                        }));
                                    } else {
                                        let action_mask = libc::IN_CREATE
                                            | libc::IN_MOVED_TO
                                            | libc::IN_DELETE
                                            | libc::IN_DELETE_SELF
                                            | libc::IN_MOVED_FROM
                                            | libc::IN_MODIFY
                                            | libc::IN_CLOSE_WRITE
                                            | libc::IN_ATTRIB;
                                        if (ev.mask & action_mask) != 0 {
                                            let paths: Vec<_> = state_bg
                                                .lock()
                                                .unwrap()
                                                .wd_to_paths
                                                .get(&ev.wd)
                                                .into_iter()
                                                .flatten()
                                                .map(|dir| if name.is_empty() { dir.clone() } else { dir.join(name) })
                                                .collect();
                                            if !paths.is_empty() {
                                                let kind = if (ev.mask & (libc::IN_CREATE | libc::IN_MOVED_TO)) != 0 {
                                                    EventKind::Create
                                                } else if (ev.mask & (libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_MOVED_FROM)) != 0 {
                                                    EventKind::Remove
                                                } else {
                                                    EventKind::Modify
                                                };
                                                handler.handle_event(Ok(WatchEvent {
                                                    kind,
                                                    paths,
                                                }));
                                            }
                                        }
                                        if (ev.mask & libc::IN_IGNORED) != 0 {
                                            let mut g = state_bg.lock().unwrap();
                                            for p in g.wd_to_paths.remove(&ev.wd).into_iter().flatten() {
                                                if g.path_to_wd.get(&p) == Some(&ev.wd) {
                                                    g.path_to_wd.remove(&p);
                                                }
                                            }
                                        }
                                    }
                                    off = name_end;
                                }
                            }
                        }
                    }
                    unsafe {
                        libc::close(wake_read_fd);
                        libc::close(ino_fd);
                    }
                })
                .map_err(|e| Error(e.to_string()))?;

            Ok(Self {
                ino_fd,
                wake_write_fd: pipe_fds[1],
                state,
                handle: Some(handle),
            })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<(), Error> {
            self.add_watch(path)?;
            {
                let mut g = self.state.lock().unwrap();
                let upgraded = match (g.explicit.get(path).copied(), mode) {
                    (Some(RecursiveMode::Recursive), _) | (_, RecursiveMode::Recursive) => {
                        RecursiveMode::Recursive
                    }
                    _ => RecursiveMode::NonRecursive,
                };
                g.explicit.insert(path.to_path_buf(), upgraded);
            }
            if mode == RecursiveMode::Recursive && path.is_dir() {
                for entry in crate::walk::WalkDir::new(path) {
                    if let Ok(ent) = entry {
                        if ent.file_type().is_dir() {
                            let _ = self.add_watch(ent.path());
                        }
                    }
                }
            }
            Ok(())
        }

        fn add_watch(&self, path: &Path) -> Result<(), Error> {
            let cpath = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| Error("path contains NUL byte".into()))?;
            let mask = libc::IN_CREATE
                | libc::IN_DELETE
                | libc::IN_DELETE_SELF
                | libc::IN_MODIFY
                | libc::IN_CLOSE_WRITE
                | libc::IN_MOVED_FROM
                | libc::IN_MOVED_TO
                | libc::IN_ATTRIB;
            let mut g = self.state.lock().unwrap();
            let wd = unsafe { libc::inotify_add_watch(self.ino_fd, cpath.as_ptr(), mask) };
            if wd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let pb = path.to_path_buf();
            if let Some(old_wd) = g.path_to_wd.insert(pb.clone(), wd) {
                if old_wd != wd {
                    self.release_path(&mut g, old_wd, path);
                }
            }
            g.wd_to_paths.entry(wd).or_default().insert(pb);
            Ok(())
        }

        fn release_path(&self, state: &mut State, wd: i32, path: &Path) {
            if let Some(paths) = state.wd_to_paths.get_mut(&wd) {
                paths.remove(path);
                if paths.is_empty() {
                    state.wd_to_paths.remove(&wd);
                    // The kernel may already have removed a deleted inode's watch.
                    unsafe { libc::inotify_rm_watch(self.ino_fd, wd) };
                }
            }
        }

        #[cfg(test)]
        pub(super) fn watch_count(&self) -> usize {
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", self.ino_fd))
                .expect("read this watcher's inotify fdinfo")
                .lines()
                .filter(|line| line.starts_with("inotify wd:"))
                .count()
        }

        pub(super) fn unwatch(&mut self, path: &Path) -> Result<(), Error> {
            let mut g = self.state.lock().unwrap();
            let prev_mode = g.explicit.remove(path);
            let candidates: Vec<PathBuf> = g
                .path_to_wd
                .keys()
                .filter(|p| {
                    let targeted = p.as_path() == path
                        || (prev_mode == Some(RecursiveMode::Recursive) && p.starts_with(path));
                    targeted && !super::is_covered_by_explicit(p, &g.explicit)
                })
                .cloned()
                .collect();
            for p in candidates {
                if let Some(wd) = g.path_to_wd.remove(&p) {
                    self.release_path(&mut g, wd, &p);
                }
            }
            Ok(())
        }
    }

    impl Drop for PlatformWatcher {
        fn drop(&mut self) {
            let b = [1u8; 1];
            unsafe {
                libc::write(self.wake_write_fd, b.as_ptr().cast(), 1);
                libc::close(self.wake_write_fd);
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{Error, EventHandler, EventKind, RecursiveMode, WatchEvent};
    use std::collections::BTreeMap;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
        FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE,
    };
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    struct WatchEntry {
        stop_event: isize,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    pub(super) struct PlatformWatcher {
        handler: Arc<Mutex<Box<dyn EventHandler>>>,
        watches: BTreeMap<PathBuf, WatchEntry>,
    }

    impl PlatformWatcher {
        pub(super) fn new(handler: Box<dyn EventHandler>) -> Result<Self, Error> {
            Ok(Self {
                handler: Arc::new(Mutex::new(handler)),
                watches: BTreeMap::new(),
            })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<(), Error> {
            // Stop and join any pre-existing watch thread for this path before replacing it.
            if self.watches.contains_key(path) {
                self.unwatch(path)?;
            }
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error().into());
            }
            let stop_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if stop_event.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                return Err(err.into());
            }
            let io_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if io_event.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe {
                    CloseHandle(stop_event);
                    CloseHandle(handle);
                }
                return Err(err.into());
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let handler = Arc::clone(&self.handler);
            let root = path.to_path_buf();
            let raw_h = handle as isize;
            let raw_stop = stop_event as isize;
            let raw_io = io_event as isize;
            let recursive = i32::from(mode == RecursiveMode::Recursive);

            let th = match thread::Builder::new()
                .name("automater-watch-win32".into())
                .spawn(move || {
                    let h = raw_h as HANDLE;
                    let stop_ev = raw_stop as HANDLE;
                    let io_ev = raw_io as HANDLE;
                    let mut buf = vec![0u8; 32 * 1024];
                    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_DIR_NAME
                        | FILE_NOTIFY_CHANGE_LAST_WRITE;
                    while !stop_bg.load(Ordering::Relaxed) {
                        unsafe { ResetEvent(io_ev) };
                        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
                        ov.hEvent = io_ev;
                        let ok = unsafe {
                            ReadDirectoryChangesW(
                                h,
                                buf.as_mut_ptr().cast(),
                                buf.len() as u32,
                                recursive,
                                filter,
                                std::ptr::null_mut(),
                                &mut ov,
                                None,
                            )
                        };
                        if ok == 0 {
                            let err = unsafe { GetLastError() };
                            if err != ERROR_IO_PENDING {
                                if !stop_bg.load(Ordering::Relaxed) {
                                    handler.lock().unwrap().handle_event(Ok(WatchEvent {
                                        kind: EventKind::Rescan,
                                        paths: vec![root.clone()],
                                    }));
                                }
                                break;
                            }
                        }
                        let wait_handles = [stop_ev, io_ev];
                        let waited = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE) };
                        if waited == WAIT_OBJECT_0 || stop_bg.load(Ordering::Relaxed) {
                            let mut drained = 0u32;
                            unsafe {
                                CancelIoEx(h, &ov);
                                GetOverlappedResult(h, &ov, &mut drained, 1);
                            }
                            break;
                        }
                        if waited != WAIT_OBJECT_0 + 1 {
                            break;
                        }
                        let mut bytes_ret = 0u32;
                        let done = unsafe { GetOverlappedResult(h, &ov, &mut bytes_ret, 0) };
                        if done == 0 {
                            if !stop_bg.load(Ordering::Relaxed) {
                                handler.lock().unwrap().handle_event(Ok(WatchEvent {
                                    kind: EventKind::Rescan,
                                    paths: vec![root.clone()],
                                }));
                            }
                            break;
                        }
                        if bytes_ret == 0 {
                            handler.lock().unwrap().handle_event(Ok(WatchEvent {
                                kind: EventKind::Rescan,
                                paths: vec![root.clone()],
                            }));
                            continue;
                        }
                        let valid_len = (bytes_ret as usize).min(buf.len());
                        use std::os::windows::ffi::OsStringExt;
                        for (action, words) in super::parse_win32_notify_records(&buf[..valid_len]) {
                            let rel = std::ffi::OsString::from_wide(&words);
                            let full = root.join(rel);
                            let kind = match action {
                                FILE_ACTION_ADDED | FILE_ACTION_RENAMED_NEW_NAME => EventKind::Create,
                                FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME => EventKind::Remove,
                                FILE_ACTION_MODIFIED => EventKind::Modify,
                                _ => EventKind::Other,
                            };
                            handler.lock().unwrap().handle_event(Ok(WatchEvent {
                                kind,
                                paths: vec![full],
                            }));
                        }
                    }
                    unsafe {
                        CloseHandle(io_ev);
                        CloseHandle(stop_ev);
                        CloseHandle(h);
                    }
                }) {
                    Ok(th) => th,
                    Err(e) => {
                        unsafe {
                            CloseHandle(io_event);
                            CloseHandle(stop_event);
                            CloseHandle(handle);
                        }
                        return Err(Error(e.to_string()));
                    }
                };

            self.watches.insert(
                path.to_path_buf(),
                WatchEntry {
                    stop_event: raw_stop,
                    stop,
                    thread: Some(th),
                },
            );
            Ok(())
        }

        pub(super) fn unwatch(&mut self, path: &Path) -> Result<(), Error> {
            if let Some(mut entry) = self.watches.remove(path) {
                entry.stop.store(true, Ordering::SeqCst);
                unsafe { SetEvent(entry.stop_event as HANDLE) };
                if let Some(th) = entry.thread.take() {
                    let _ = th.join();
                }
            }
            Ok(())
        }
    }

    impl Drop for PlatformWatcher {
        fn drop(&mut self) {
            let paths: Vec<PathBuf> = self.watches.keys().cloned().collect();
            for p in paths {
                let _ = self.unwatch(&p);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Error, EventHandler, EventKind, RecursiveMode, WatchEvent};
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    pub(super) struct PlatformWatcher {
        kq: i32,
        fd_to_path: Arc<Mutex<BTreeMap<i32, PathBuf>>>,
        explicit: BTreeMap<PathBuf, RecursiveMode>,
        handle: Option<JoinHandle<()>>,
    }

    impl PlatformWatcher {
        pub(super) fn new(mut handler: Box<dyn EventHandler>) -> Result<Self, Error> {
            let kq = unsafe { libc::kqueue() };
            if kq < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let fd_to_path = Arc::new(Mutex::new(BTreeMap::new()));
            let map_bg = Arc::clone(&fd_to_path);
            let handle = thread::Builder::new()
                .name("automater-watch-kqueue".into())
                .spawn(move || {
                    let mut events: [libc::kevent; 16] = unsafe { std::mem::zeroed() };
                    loop {
                        let n = unsafe {
                            libc::kevent(
                                kq,
                                std::ptr::null(),
                                0,
                                events.as_mut_ptr(),
                                events.len() as i32,
                                std::ptr::null(),
                            )
                        };
                        if n <= 0 {
                            break;
                        }
                        for ev in &events[..n as usize] {
                            let fd = ev.ident as i32;
                            if let Some(p) = map_bg.lock().unwrap().get(&fd).cloned() {
                                let kind = if (ev.fflags & libc::NOTE_DELETE) != 0 {
                                    EventKind::Remove
                                } else {
                                    EventKind::Modify
                                };
                                handler.handle_event(Ok(WatchEvent {
                                    kind,
                                    paths: vec![p],
                                }));
                            }
                        }
                    }
                })
                .map_err(|e| Error(e.to_string()))?;

            Ok(Self {
                kq,
                fd_to_path,
                explicit: BTreeMap::new(),
                handle: Some(handle),
            })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<(), Error> {
            self.add_fd(path)?;
            let upgraded = match (self.explicit.get(path).copied(), mode) {
                (Some(RecursiveMode::Recursive), _) | (_, RecursiveMode::Recursive) => {
                    RecursiveMode::Recursive
                }
                _ => RecursiveMode::NonRecursive,
            };
            self.explicit.insert(path.to_path_buf(), upgraded);
            if mode == RecursiveMode::Recursive && path.is_dir() {
                for entry in crate::walk::WalkDir::new(path) {
                    if let Ok(ent) = entry {
                        if ent.file_type().is_dir() {
                            let _ = self.add_fd(ent.path());
                        }
                    }
                }
            }
            Ok(())
        }

        fn add_fd(&self, path: &Path) -> Result<(), Error> {
            if self.fd_to_path.lock().unwrap().values().any(|p| p == path) {
                return Ok(());
            }
            let cpath = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| Error("NUL in path".into()))?;
            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_EVTONLY) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let kev = libc::kevent {
                ident: fd as usize,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_ATTRIB,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            let rc = unsafe { libc::kevent(self.kq, &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            if rc < 0 {
                unsafe { libc::close(fd) };
                return Err(std::io::Error::last_os_error().into());
            }
            self.fd_to_path.lock().unwrap().insert(fd, path.to_path_buf());
            Ok(())
        }

        pub(super) fn unwatch(&mut self, path: &Path) -> Result<(), Error> {
            let prev_mode = self.explicit.remove(path);
            let mut g = self.fd_to_path.lock().unwrap();
            let fds: Vec<i32> = g
                .iter()
                .filter_map(|(&fd, p)| {
                    let targeted = p.as_path() == path
                        || (prev_mode == Some(RecursiveMode::Recursive) && p.starts_with(path));
                    if targeted && !super::is_covered_by_explicit(p, &self.explicit) {
                        Some(fd)
                    } else {
                        None
                    }
                })
                .collect();
            for fd in fds {
                g.remove(&fd);
                unsafe { libc::close(fd) };
            }
            Ok(())
        }
    }

    impl Drop for PlatformWatcher {
        fn drop(&mut self) {
            let mut g = self.fd_to_path.lock().unwrap();
            for (&fd, _) in g.iter() {
                unsafe { libc::close(fd) };
            }
            g.clear();
            drop(g);
            unsafe { libc::close(self.kq) };
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod platform {
    use super::{Error, EventHandler, RecursiveMode};
    use std::path::Path;
    pub(super) struct PlatformWatcher;
    impl PlatformWatcher {
        pub(super) fn new(_: Box<dyn EventHandler>) -> Result<Self, Error> {
            Err(Error("filesystem watcher unsupported on this target".into()))
        }
        pub(super) fn watch(&mut self, _: &Path, _: RecursiveMode) -> Result<(), Error> {
            Err(Error("unsupported".into()))
        }
        pub(super) fn unwatch(&mut self, _: &Path) -> Result<(), Error> {
            Ok(())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn is_covered_by_explicit(
    path: &Path,
    explicit: &std::collections::BTreeMap<PathBuf, RecursiveMode>,
) -> bool {
    if explicit.contains_key(path) {
        return true;
    }
    explicit.iter().any(|(root, mode)| {
        *mode == RecursiveMode::Recursive && (path == root || path.starts_with(root))
    })
}

#[cfg(any(windows, test))]
fn parse_win32_notify_records(buf: &[u8]) -> Vec<(u32, Vec<u16>)> {
    // Win32 FILE_NOTIFY_INFORMATION layout:
    //   0..4:  NextEntryOffset (u32)
    //   4..8:  Action (u32)
    //   8..12: FileNameLength in bytes (u32)
    //   12..:  FileName UTF-16LE code units (struct padded to 16 bytes)
    const HEADER_SIZE: usize = 16;
    const FILE_NAME_OFFSET: usize = 12;

    let mut out = Vec::new();
    let valid_len = buf.len();
    let mut off = 0usize;
    while off + HEADER_SIZE <= valid_len {
        let next_entry_offset =
            u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        let action = u32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap());
        let name_bytes =
            u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap()) as usize;
        let name_off = off + FILE_NAME_OFFSET;
        let Some(name_end) = name_off.checked_add(name_bytes) else {
            break;
        };
        if name_bytes % 2 != 0 || name_end > valid_len {
            break;
        }
        let name_len = name_bytes / 2;
        let words: Vec<u16> = (0..name_len)
            .map(|i| {
                let p = name_off + i * 2;
                u16::from_le_bytes([buf[p], buf[p + 1]])
            })
            .collect();
        out.push((action, words));
        if next_entry_offset == 0 {
            break;
        }
        let Some(next_off) = off.checked_add(next_entry_offset as usize) else {
            break;
        };
        if next_off <= off || next_off > valid_len {
            break;
        }
        off = next_off;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn watches_directory_create_and_modify_on_host() {
        let dir = std::env::temp_dir().join(format!("automater-watch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |ev: Result<WatchEvent, Error>| {
            if let Ok(e) = ev {
                let _ = tx.send(e);
            }
        })
        .unwrap();
        w.watch(&dir, RecursiveMode::NonRecursive).unwrap();

        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();

        let ev = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(ev.paths.iter().any(|p| p.ends_with("note.txt")));

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn win32_notify_parser_rejects_oob_and_odd_filename_lengths() {
        // Valid 1-record buffer ("a.txt"), followed by truncated record with huge FileNameLength.
        let mut buf = Vec::new();
        // Record 1: NextEntryOffset=24, Action=1, FileNameLength=10 ("a.txt"), padded to 24B
        buf.extend_from_slice(&24u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&10u32.to_le_bytes());
        for ch in "a.txt".encode_utf16() {
            buf.extend_from_slice(&ch.to_le_bytes());
        }
        buf.extend_from_slice(&[0u8; 2]); // pad 22 -> 24
        // Record 2: FileNameLength=9999 (OOB)
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(&9999u32.to_le_bytes());
        buf.extend_from_slice(&[0u8; 4]);

        let parsed = parse_win32_notify_records(&buf);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, 1);
        assert_eq!(String::from_utf16(&parsed[0].1).unwrap(), "a.txt");

        // Odd FileNameLength must be ignored cleanly
        let mut odd = Vec::new();
        odd.extend_from_slice(&0u32.to_le_bytes());
        odd.extend_from_slice(&2u32.to_le_bytes());
        odd.extend_from_slice(&3u32.to_le_bytes());
        odd.extend_from_slice(&[0u8; 4]);
        assert!(parse_win32_notify_records(&odd).is_empty());
    }

    #[test]
    fn explicit_coverage_helper_preserves_overlapping_child_and_parent_watches() {
        let mut explicit = std::collections::BTreeMap::new();
        let root = PathBuf::from("/tmp/root");
        let keep = root.join("keep");
        let drop_dir = root.join("drop");

        // Parent recursive + explicit child NonRecursive -> removing parent preserves `keep`
        explicit.insert(root.clone(), RecursiveMode::Recursive);
        explicit.insert(keep.clone(), RecursiveMode::NonRecursive);
        explicit.remove(&root);
        assert!(!is_covered_by_explicit(&root, &explicit));
        assert!(!is_covered_by_explicit(&drop_dir, &explicit));
        assert!(is_covered_by_explicit(&keep, &explicit));

        // Parent recursive + explicit child -> removing child preserves child via recursive parent
        explicit.clear();
        explicit.insert(root.clone(), RecursiveMode::Recursive);
        explicit.insert(keep.clone(), RecursiveMode::NonRecursive);
        explicit.remove(&keep);
        assert!(is_covered_by_explicit(&keep, &explicit));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watch_unwatch_recursive_stops_child_events_and_preserves_explicit_child() {
        let root = std::env::temp_dir().join(format!("automater-watch-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let nested = root.join("nested");
        let kept = root.join("kept");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&kept).unwrap();

        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |ev: Result<WatchEvent, Error>| {
            if let Ok(e) = ev {
                let _ = tx.send(e);
            }
        })
        .unwrap();

        // Upgrade NonRecursive -> Recursive, then unwatch(&root): nested must stop emitting!
        w.watch(&root, RecursiveMode::NonRecursive).unwrap();
        w.watch(&root, RecursiveMode::Recursive).unwrap();
        w.watch(&kept, RecursiveMode::NonRecursive).unwrap();
        w.unwatch(&root).unwrap();
        while rx.try_recv().is_ok() {}

        std::fs::write(nested.join("after_unwatch.txt"), b"x").unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "descendant dir without explicit watch must stop emitting after recursive unwatch"
        );

        // Explicitly watched child directory MUST still emit after parent was unwatched!
        std::fs::write(kept.join("still_watched.txt"), b"y").unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(ev.paths.iter().any(|p| p.ends_with("still_watched.txt")));

        drop(w);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watch_recreated_directory_after_delete_emits_events() {
        let dir = std::env::temp_dir().join(format!("automater-watch-recreate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |ev: Result<WatchEvent, Error>| {
            if let Ok(e) = ev {
                let _ = tx.send(e);
            }
        })
        .unwrap();
        w.watch(&dir, RecursiveMode::NonRecursive).unwrap();

        // Delete the watched directory so kernel emits IN_DELETE_SELF + IN_IGNORED.
        std::fs::remove_dir_all(&dir).unwrap();
        let _ = rx.recv_timeout(Duration::from_secs(1));
        while rx.try_recv().is_ok() {}

        // Recreate directory with same path (new inode) and re-watch.
        std::fs::create_dir_all(&dir).unwrap();
        w.watch(&dir, RecursiveMode::NonRecursive).unwrap();
        std::fs::write(dir.join("after_recreate.txt"), b"ok").unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut seen = false;
        while std::time::Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) {
                if ev.paths.iter().any(|p| p.ends_with("after_recreate.txt")) {
                    seen = true;
                    break;
                }
            }
        }
        assert!(seen, "re-watched recreated directory must emit file events");

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rebinding_a_replaced_path_does_not_leak_inotify_watches() {
        let dir = std::env::temp_dir().join(format!(
            "automater-watch-rebind-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("target.txt");
        let retired = dir.join("target-retired.txt");
        std::fs::write(&file, b"first").unwrap();

        let (tx, rx) = mpsc::channel();
        let mut w = Watcher::new(move |ev: Result<WatchEvent, Error>| {
            if let Ok(e) = ev {
                let _ = tx.send(e);
            }
        })
        .unwrap();
        w.watch(&file, RecursiveMode::NonRecursive).unwrap();
        assert_eq!(w.inner.watch_count(), 1, "first bind installs one watch");

        // Same inode rebind must keep the single descriptor (do not rm_watch it).
        w.watch(&file, RecursiveMode::NonRecursive).unwrap();
        assert_eq!(
            w.inner.watch_count(),
            1,
            "same-inode rebind must not drop the live watch"
        );

        // Replace the path with a new inode while the old inode stays alive.
        std::fs::rename(&file, &retired).unwrap();
        std::fs::write(&file, b"second").unwrap();
        w.watch(&file, RecursiveMode::NonRecursive).unwrap();
        assert_eq!(
            w.inner.watch_count(),
            1,
            "rebinding a replaced path must inotify_rm_watch the previous descriptor"
        );

        while rx.try_recv().is_ok() {}
        std::fs::write(&retired, b"stale").unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "retired inode must not stay watched after rebind"
        );
        std::fs::write(&file, b"fresh").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut seen = false;
        while std::time::Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) {
                if ev.paths.iter().any(|p| p.ends_with("target.txt")) {
                    seen = true;
                    break;
                }
            }
        }
        assert!(seen, "rebound path must still emit events");

        // Replacing one of two names for the same inode must preserve the other.
        let alias = dir.join("alias.txt");
        std::fs::hard_link(&file, &alias).unwrap();
        w.watch(&alias, RecursiveMode::NonRecursive).unwrap();
        assert_eq!(w.inner.watch_count(), 1);
        std::fs::rename(&retired, &file).unwrap();
        w.watch(&file, RecursiveMode::NonRecursive).unwrap();
        assert_eq!(w.inner.watch_count(), 2);
        w.unwatch(&file).unwrap();
        assert_eq!(w.inner.watch_count(), 1);
        while rx.try_recv().is_ok() {}
        std::fs::write(&alias, b"still live").unwrap();
        // Earlier attribute events from linking/renaming may still be in flight.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let event = rx.recv_timeout(remaining).expect("the alias must remain live");
            if event.paths == std::slice::from_ref(&alias) {
                break;
            }
        }
        w.unwatch(&alias).unwrap();
        assert_eq!(w.inner.watch_count(), 0);

        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
