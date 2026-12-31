// SPDX-License-Identifier: MPL-2.0
//! Official Automater Mini ↔ Automater Core integration:
//! 1. Registers `<shared_dir>/app-wake/mini.json` so Core can discover and wake
//!    Official Mini without ever absorbing a community OSS build.
//! 2. Supervises a sibling packaged `automater-core` binary (at most 3 spawns
//!    per 10 minutes, yielding cleanly to any already-running Core).
//! 3. Projects Mini's section into Core's single OS tray icon via
//!    `automater_wingsuit_core::tray_projector`, hiding Mini's own Tauri tray
//!    icon while Core's icon is drawn and restoring it seamlessly as fallback.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use automater_json::json;
use automater_wingsuit_core::tray_projector::{
    self, ClientTrayProjection, ProjectedMenuItem, ProjectorCallbacks, TrayProjectorHandle,
};
use tauri::{AppHandle, Emitter, Manager};

const APP_WAKE_DIR: &str = "app-wake";
const MINI_WAKE_FILE: &str = "mini.json";
const DISABLE_SUPERVISOR_ENV: &str = "AUTOMATER_MINI_DISABLE_CORE_SUPERVISOR";
const CORE_RESPAWN_WINDOW: Duration = Duration::from_secs(10 * 60);
const CORE_MAX_RESPAWNS: usize = 3;
const CORE_MIN_GAP: Duration = Duration::from_secs(5);
const CORE_POLL_INTERVAL: Duration = Duration::from_secs(4);
const CORE_CLEAN_QUIT_FILE: &str = "core-clean-quit.flag";

pub struct OfficialCoreBridge {
    stop: Arc<AtomicBool>,
    projector: TrayProjectorHandle,
}

impl OfficialCoreBridge {
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.projector.stop();
    }
}

/// Start wake registration, Core supervision, and Core tray projection for
/// Official Automater Mini. Community OSS builds never compile or invoke this.
pub fn start(app: &AppHandle, app_data_dir: &Path) -> OfficialCoreBridge {
    let shared = crate::paths::resolve_shared_state_paths(
        app_data_dir,
        crate::paths::Os::current(),
        crate::paths::process_env,
    );
    let shared_dir = shared.write_dir;
    let automater_home = crate::paths::resolve_automater_home(
        app_data_dir,
        crate::paths::Os::current(),
        crate::paths::process_env,
    );

    if let Err(error) = write_mini_wake_registration(&shared_dir) {
        eprintln!("[mini] official wake registration failed: {error}");
    }

    let stop = Arc::new(AtomicBool::new(false));
    if !supervisor_disabled() {
        let sup_stop = Arc::clone(&stop);
        let sup_shared = shared_dir.clone();
        let sup_home = automater_home.clone();
        let resource_dir = app.path().resource_dir().ok();
        let _ = std::thread::Builder::new()
            .name("mini-core-supervisor".to_string())
            .spawn(move || supervise_core(&sup_shared, &sup_home, resource_dir.as_deref(), &sup_stop));
    }

    let app_for_proj = app.clone();
    let app_for_action = app.clone();
    let app_for_vis = app.clone();
    let projector = tray_projector::start(
        shared_dir,
        ProjectorCallbacks {
            client_app: "mini".to_string(),
            build_projection: Arc::new(move || build_mini_projection(&app_for_proj)),
            on_action: Arc::new(move |action| dispatch_core_action(&app_for_action, &action)),
            on_linked_drawn: Arc::new(move |core_draws_tray| {
                // Hide Mini's own tray icon while Core owns and draws the single
                // Automater tray icon; restore it if Core disappears or stops drawing.
                crate::tray::set_visible(&app_for_vis, !core_draws_tray);
            }),
        },
    );

    OfficialCoreBridge { stop, projector }
}

fn supervisor_disabled() -> bool {
    std::env::var(DISABLE_SUPERVISOR_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn build_mini_projection(app: &AppHandle) -> ClientTrayProjection {
    let host = app.state::<crate::state::MiniHost>();
    let wingsuit_active = host.wingsuit_is_active();
    let status = if wingsuit_active { "active" } else { "idle" };
    let status_text = if wingsuit_active {
        "Wingsuit active"
    } else {
        "Voice & Wingsuit ready"
    };
    ClientTrayProjection {
        status: status.to_string(),
        title: "Automater Mini".to_string(),
        tooltip: format!("Automater Mini · {status_text}"),
        status_text: Some(status_text.to_string()),
        menu_items: vec![
            ProjectedMenuItem::action("show", "Show Automater Mini", "show_mini_window", true),
            ProjectedMenuItem::action(
                "wingsuit",
                "Wingsuit (Ctrl+Alt+W)",
                "open_mini_wingsuit",
                true,
            ),
            ProjectedMenuItem::action(
                "pad",
                "Catch Pad (Ctrl+Alt+N)",
                "open_mini_catch_pad",
                true,
            ),
            ProjectedMenuItem::action("settings", "Mini Settings…", "open_mini_settings", true),
            ProjectedMenuItem::action("quit", "Quit Automater Mini", "quit_mini", true),
        ],
    }
}

fn dispatch_core_action(app: &AppHandle, action: &str) {
    match action {
        "show_mini_window" => crate::tray::show_window(app),
        "open_mini_wingsuit" => {
            let h = app.clone();
            let _ = std::thread::Builder::new()
                .name("mini-core-wingsuit".into())
                .spawn(move || {
                    crate::bar::summon_compact(&h, true);
                    let _ = h.emit("mini://wingsuit-summon", ());
                });
        }
        "open_mini_catch_pad" => {
            let h = app.clone();
            let _ = std::thread::Builder::new()
                .name("mini-core-pad".into())
                .spawn(move || {
                    crate::bar::summon_compact(&h, true);
                    let _ = h.emit("mini://ui-action", "open-pad");
                });
        }
        "open_mini_settings" => {
            let h = app.clone();
            let _ = std::thread::Builder::new()
                .name("mini-core-settings".into())
                .spawn(move || {
                    crate::bar::summon_compact(&h, true);
                    let _ = h.emit("mini://ui-action", "open-controls");
                });
        }
        "quit_mini" => app.exit(0),
        _ => {}
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

/// Write `<shared_dir>/app-wake/mini.json` atomically so Core discovers Official
/// Mini and can wake it from the tray or Hub.
pub fn write_mini_wake_registration(shared_dir: &Path) -> Result<(), String> {
    let executable = resolve_wake_executable()?;
    let wake_dir = shared_dir.join(APP_WAKE_DIR);
    fs::create_dir_all(&wake_dir).map_err(|e| format!("create app-wake dir: {e}"))?;

    let mut payload = json!({
        "schemaVersion": 1,
        "appId": "mini",
        "label": "Automater Mini",
        "executable": executable,
        "arguments": [],
        "deepLinks": {
            "show_mini_window": []
        },
        "registeredAt": now_rfc3339(),
    });
    #[cfg(target_os = "linux")]
    if is_appimage(&executable) {
        if let Ok(pin) = sha256_file_hex(&executable) {
            payload["appImageSha256"] = json!(pin);
        }
    }

    let bytes = automater_json::to_vec_pretty(&payload).map_err(|e| format!("encode wake: {e}"))?;
    let target = wake_dir.join(MINI_WAKE_FILE);
    let tmp = wake_dir.join(format!(".{MINI_WAKE_FILE}.{}.tmp", std::process::id()));
    fs::write(&tmp, &bytes).map_err(|e| format!("write wake tmp: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| format!("rename wake file: {e}"))?;
    Ok(())
}

fn resolve_wake_executable() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
        if let Ok(canon) = fs::canonicalize(PathBuf::from(appimage)) {
            if canon.is_file() {
                return Ok(canon);
            }
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    fs::canonicalize(&exe).map_err(|e| format!("canonicalize current_exe: {e}"))
}

#[cfg(target_os = "linux")]
fn is_appimage(path: &Path) -> bool {
    use std::io::Read as _;
    let mut header = [0u8; 11];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && header[..4] == *b"\x7fELF"
        && header[8..] == *b"AI\x02"
}

#[cfg(target_os = "linux")]
fn sha256_file_hex(path: &Path) -> Result<String, String> {
    use automater_std::sha256::Sha256;
    use std::io::Read as _;
    let mut file = fs::File::open(path).map_err(|e| format!("open appimage: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("hash appimage: {e}")),
        }
    }
    Ok(automater_std::hex::encode(hasher.finalize()))
}

fn core_exe_name() -> &'static str {
    if cfg!(windows) {
        "automater-core.exe"
    } else {
        "automater-core"
    }
}

fn resolve_bundled_core(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join(core_exe_name()));
            #[cfg(target_os = "macos")]
            if let Some(contents) = parent.parent() {
                candidates.push(
                    contents
                        .join("Library")
                        .join("LoginItems")
                        .join("Automater Core.app")
                        .join("Contents")
                        .join("MacOS")
                        .join("automater-core"),
                );
            }
        }
    }
    if let Some(res) = resource_dir {
        candidates.push(res.join(core_exe_name()));
        candidates.push(res.join("binaries").join(core_exe_name()));
    }
    candidates
        .into_iter()
        .filter_map(|p| fs::canonicalize(p).ok())
        .find(|p| p.is_file())
}

fn supervise_core(
    shared_dir: &Path,
    automater_home: &Path,
    resource_dir: Option<&Path>,
    stop: &AtomicBool,
) {
    let clean_quit_flag = automater_home.join("core").join(CORE_CLEAN_QUIT_FILE);
    let mut spawns: VecDeque<Instant> = VecDeque::new();
    let mut last_spawn: Option<Instant> = None;

    while !stop.load(Ordering::SeqCst) {
        if tray_projector::read_live_descriptor(shared_dir, now_ms()).is_none()
            && !clean_quit_flag.is_file()
        {
            let now = Instant::now();
            while spawns
                .front()
                .is_some_and(|t| now.saturating_duration_since(*t) > CORE_RESPAWN_WINDOW)
            {
                spawns.pop_front();
            }
            let gap_ok = last_spawn
                .is_none_or(|prev| now.saturating_duration_since(prev) >= CORE_MIN_GAP);
            if gap_ok && spawns.len() < CORE_MAX_RESPAWNS {
                if let Some(core_exe) = resolve_bundled_core(resource_dir) {
                    if spawn_core_detached(&core_exe).is_ok() {
                        spawns.push_back(now);
                        last_spawn = Some(now);
                    }
                }
            }
        }
        sleep_interruptible(CORE_POLL_INTERVAL, stop);
    }
}

fn spawn_core_detached(core_exe: &Path) -> Result<(), String> {
    let mut cmd = Command::new(core_exe);
    // No arguments: Core opens no window of its own, and its command line
    // (`automater-core-bin/src/cli.rs`) exits with 2 on any flag it does not know.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("spawn {}: {e}", core_exe.display()))
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
    let mut remaining = duration;
    let step = Duration::from_millis(150);
    while !remaining.is_zero() && !stop.load(Ordering::SeqCst) {
        let nap = remaining.min(step);
        std::thread::sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
}
