// SPDX-License-Identifier: Apache-2.0
//! Native OS [`PlatformDriver`] implementations for Linux (X11 `x11rb` capture +
//! XTEST/xdotool input + `_NET_ACTIVE_WINDOW` / `/proc/<pid>/stat` identity),
//! Windows (Win32 GDI screen capture + `SendInput` mouse/keyboard/scroll +
//! `EnumChildWindows` + UIPI elevation check), and macOS (`screencapture` +
//! `open`, CoreGraphics input in `mac_input`, Accessibility in `mac_tree`).

use automater_std::err::{bail, Context, Result};
use automater_wingsuit_core::BoxFuture;
use automater_wingsuit_core::{
    ActionResult, ActionVerification, BossVerb, CaptureScope, Command, MouseButton,
    SemanticTree, TargetCapabilities, VerificationState, VerifiedCommand, WingsuitOwner,
    WingsuitSeatArbiter,
};
#[cfg(any(test, not(target_os = "macos")))]
use automater_wingsuit_core::{Rect, SemanticElement};
use std::{
    process::Command as ProcessCommand,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(any(windows, target_os = "linux"))]
use crate::held::{Held, Turn};
#[cfg(not(target_os = "linux"))]
use crate::picked_app;
#[cfg(target_os = "linux")]
use crate::platforms::is_all_black_rgba;
use crate::{
    driver::{PlatformDriver, RawFrame},
    picked_app::{OtherApps, PickedApp, Way},
    platforms::{HostOs, PermissionReadiness, ReadinessReport},
    privacy::ProcessIdentity,
};

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The commands every input layer really carries out. The driver refuses all others: a
/// no-op that returns `ok` is shown to the person as done.
fn is_platform_input(command: &Command) -> bool {
    matches!(
        command,
        Command::Move { .. }
            | Command::Click { .. }
            | Command::Drag { .. }
            | Command::Scroll { .. }
            | Command::Type { .. }
            | Command::Press { .. }
            | Command::HoldKey { .. }
            | Command::ReleaseKey { .. }
            | Command::HoldMouse { .. }
            | Command::ReleaseMouse
    )
}

/// How often Control was stopped. A step that is on its way ends early when that changes.
pub(crate) static STOPS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn go_on(stops: usize) -> Result<()> {
    if STOPS.load(SeqCst) != stops {
        bail!("Control was stopped before this step was finished.");
    }
    Ok(())
}

/// A key in xdotool's words.
#[cfg(target_os = "linux")]
type Key = String;
#[cfg(target_os = "windows")]
use win::{dispatch_input, keys_of, send_turns, Key};

#[cfg(any(windows, target_os = "linux"))]
static HELD: Mutex<Held<Key>> = Mutex::new(Held::nothing());

/// Carries out an input command that began after this many stops. A stop waits until the
/// step has ended, so nothing comes after it.
#[cfg(any(windows, target_os = "linux"))]
fn dispatch_platform_input(command: &Command, stops: usize, _: Option<&mut Way>) -> Result<String> {
    let keys = match command {
        Command::HoldKey { key } | Command::ReleaseKey { key } => keys_of(key)?,
        _ => Vec::new(),
    };
    let mut held = HELD.lock().unwrap_or_else(|crashed| crashed.into_inner());
    go_on(stops)?;
    let mut next = held.clone();
    let pointer = match command {
        Command::HoldMouse { .. } => pointer().ok().flatten(),
        _ => None,
    };
    send_turns(&next.turns(command, keys, pointer))?;
    *held = next;
    Ok(match command {
        Command::HoldKey { key } => format!("held {key}"),
        Command::ReleaseKey { key } => format!("released {key}"),
        Command::HoldMouse { button } => format!("held mouse {button:?}"),
        Command::ReleaseMouse => "released mouse".into(),
        other => dispatch_input(other, stops)?,
    })
}

/// Where the button went down that Control holds, and after how many stops: each stop lets go
/// of it. Locked while a step is on its way.
#[cfg(target_os = "macos")]
static DOWN_AT: Mutex<Option<((i32, i32), usize)>> = Mutex::new(None);

#[cfg(target_os = "macos")]
fn dispatch_platform_input(command: &Command, stops: usize, way: Option<&mut Way>) -> Result<String> {
    let mut down_at = DOWN_AT.lock().unwrap_or_else(|crashed| crashed.into_inner());
    go_on(stops)?;
    let place = match command {
        Command::HoldMouse { .. } => pointer().ok().flatten(),
        Command::ReleaseMouse | Command::Click { .. } | Command::Drag { .. } => None,
        _ => return crate::mac_input::dispatch(command, way),
    };
    let done = crate::mac_input::dispatch(command, way)?;
    *down_at = place.map(|place| (place, stops));
    Ok(done)
}

pub(crate) fn pointer() -> Result<Option<(i32, i32)>> {
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.context("cannot locate the Windows pointer")?;
        Ok(Some((point.x, point.y)))
    }
    #[cfg(target_os = "linux")]
    {
        use x11rb::{connection::Connection, protocol::xproto::ConnectionExt};
        let (conn, screen) = x11rb::connect(None)?;
        let pointer = conn.query_pointer(conn.setup().roots[screen].root)?.reply()?;
        if !pointer.same_screen {
            bail!("pointer is on another X11 screen");
        }
        Ok(Some((pointer.root_x.into(), pointer.root_y.into())))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Some(crate::mac_input::screen()?.pointer_pixel()))
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Ok(None)
}

/// Lets go of every key and button that Control holds down, and of no other: the person may
/// hold one too, and a right button that goes up can open a menu.
#[cfg(any(windows, target_os = "linux"))]
fn release_platform_inputs(_: usize) -> Result<()> {
    let mut held = HELD.lock().unwrap_or_else(|crashed| crashed.into_inner());
    let mut next = held.clone();
    send_turns(&next.release_all())?;
    *held = next;
    Ok(())
}

/// The button goes up where it went down: anywhere else that could choose an entry of a menu,
/// or drop something. A step that is on its way ends first, and that lets go of it at once.
#[cfg(target_os = "macos")]
fn release_platform_inputs(stops: usize) -> Result<()> {
    let mut down_at = DOWN_AT.try_lock().ok();
    let place = down_at.as_mut().and_then(|down_at| down_at.take());
    if let Some(((x, y), _)) = place.filter(|(_, since)| *since == stops) {
        let _ = crate::mac_input::dispatch(&Command::Move { x, y }, None);
    }
    crate::mac_input::release()
}

/// Parses field 22 (`starttime` in clock ticks since boot) from Linux `/proc/<pid>/stat`,
/// handling arbitrary spaces or parentheses inside the process `comm` field safely.
pub fn parse_linux_proc_starttime(stat_line: &str) -> Option<u64> {
    let close_paren = stat_line.rfind(')')?;
    let after = stat_line.get(close_paren + 1..)?.trim();
    // After `)` the fields start at field 3 (`state`), so field 22 is index 19 (0-based).
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Reads the live `(pid, start_time_ns)` identity for a Linux process from `/proc`.
pub fn read_linux_process_identity(pid: u32) -> Option<ProcessIdentity> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks = parse_linux_proc_starttime(&raw)?;
    Some(ProcessIdentity {
        pid,
        start_time_ns: ticks.saturating_mul(10_000_000),
    })
}

/// The program behind a process number, which the system gives to another one later.
pub fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    #[cfg(windows)]
    return win::read_process_identity_win(pid);
    #[cfg(target_os = "macos")]
    return mac_process_identity(pid);
    #[cfg(not(any(windows, target_os = "macos")))]
    read_linux_process_identity(pid)
}

/// Decodes a PNG byte buffer into tightly packed RGBA8 pixels.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let (w, h, rgba) = automater_image::png::decode_rgba8(png_bytes)
        .map_err(|e| automater_std::err::anyhow!("decoding png frame: {e}"))?;
    Ok((rgba, w, h))
}

/// xdotool's name for a key. `None`: it is not in this list, but xdotool may know it.
fn xdotool_key(name: &str) -> Option<&str> {
    Some(match name {
        "ctrl" | "control" => "ctrl",
        "alt" | "option" => "alt",
        "shift" => "shift",
        "cmd" | "super" | "win" | "meta" => "super",
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" | "bksp" => "BackSpace",
        "del" | "delete" => "Delete",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "Page_Up",
        "pagedown" | "pgdn" => "Page_Down",
        "plus" | "=" => "plus",
        "minus" | "-" => "minus",
        one if one.len() == 1 && one.as_bytes()[0].is_ascii_alphanumeric() => one,
        _ => return None,
    })
}

/// The number of an F key.
fn f_key(name: &str) -> Option<u32> {
    name.strip_prefix('f')?.parse().ok().filter(|number| (1..=35).contains(number))
}

/// Translates `wingsuit.v1` key chords (e.g. `ctrl+shift+t`, `cmd+l`, `enter`, `esc`)
/// into `xdotool key` syntax.
pub fn normalize_xdotool_chord(chord: &str) -> String {
    let key = |part: &str| {
        let name = part.trim().to_ascii_lowercase();
        match (xdotool_key(&name), f_key(&name)) {
            (Some(key), _) => key.to_string(),
            (None, Some(number)) => format!("F{number}"),
            (None, None) => name,
        }
    };
    chord.split('+').map(key).collect::<Vec<_>>().join("+")
}

/// Probes real OS readiness (display server, capture tools, accessibility / UIPI elevation).
pub fn probe_live_readiness() -> ReadinessReport {
    #[cfg(target_os = "linux")]
    {
        let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            && x11rb::connect(None).is_ok();
        let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has_grim = tool_exists("grim");
        let has_import = tool_exists("import");
        let has_xdotool = tool_exists("xdotool");
        let screen_capture = has_x11 || (has_wayland && has_grim) || (has_x11 && has_import);
        let accessibility = has_x11 || has_xdotool;
        let input_monitoring = has_x11 || has_xdotool;
        return ReadinessReport::evaluate(
            HostOs::Linux,
            PermissionReadiness {
                screen_capture,
                accessibility,
                microphone: true,
                input_monitoring,
                elevated_foreground_blocked: false,
            },
        );
    }
    #[cfg(target_os = "windows")]
    {
        let elevated_blocked = win::foreground_is_higher_elevation().unwrap_or(false);
        return ReadinessReport::evaluate(
            HostOs::Windows,
            PermissionReadiness {
                screen_capture: true,
                accessibility: true,
                microphone: true,
                input_monitoring: true,
                elevated_foreground_blocked: elevated_blocked,
            },
        );
    }
    #[cfg(target_os = "macos")]
    {
        let has_sc = tool_exists("screencapture");
        return ReadinessReport::evaluate(
            HostOs::Macos,
            PermissionReadiness {
                screen_capture: has_sc,
                accessibility: true,
                microphone: true,
                input_monitoring: true,
                elevated_foreground_blocked: false,
            },
        );
    }
    #[allow(unreachable_code)]
    ReadinessReport::evaluate(
        HostOs::current(),
        PermissionReadiness {
            screen_capture: false,
            accessibility: false,
            microphone: false,
            input_monitoring: false,
            elevated_foreground_blocked: false,
        },
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn tool_exists(name: &str) -> bool {
    ProcessCommand::new("which")
        .arg(name)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Real cross-OS host driver for local desktop capture, semantic window/element
/// inspection, and input dispatch (never executes mutating input in Guide or DryRun).
#[derive(Default)]
pub struct NativePlatformDriver {
    last_tree: Mutex<SemanticTree>,
    #[cfg(target_os = "linux")]
    wayland: Option<Arc<crate::Wayland>>,
    #[cfg(windows)]
    window: Option<Arc<win::BoundWindow>>,
    #[cfg(windows)]
    background: Option<Arc<crate::background::Background>>,
    app: Option<Arc<PickedApp>>,
    others: Option<Arc<OtherApps>>,
    host_name: Option<&'static str>,
    // Capture-only clients (e.g. live frame refresh) have no input authority.
    seat: Option<Arc<WingsuitSeatArbiter>>,
}

impl NativePlatformDriver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_seat(seat: Arc<WingsuitSeatArbiter>) -> Self {
        Self { seat: Some(seat), ..Self::default() }
    }

    /// The whole screen without this very program: no step ends up in one of its windows, and
    /// they are in no list. `CaptureScope::OtherApps` is the picture that goes with it.
    pub fn for_other_apps(seat: Arc<WingsuitSeatArbiter>) -> Self {
        Self { others: Some(Arc::default()), ..Self::for_seat(seat) }
    }

    #[cfg(target_os = "linux")]
    pub fn for_wayland(seat: Arc<WingsuitSeatArbiter>, wayland: Arc<crate::Wayland>) -> Self {
        Self { wayland: Some(wayland), ..Self::for_seat(seat) }
    }

    /// What this program calls itself when it is in the way. Without this: Mini.
    pub fn called(mut self, name: &'static str) -> Self {
        self.host_name = Some(name);
        self
    }

    fn host_error(&self, error: automater_std::err::Error) -> automater_std::err::Error {
        if let Some(name) = self.host_name {
            if error.to_string() == crate::MINI_IN_THE_WAY {
                return automater_std::err::Error::msg(crate::MINI_IN_THE_WAY.replacen("Mini", name, 1));
            }
        }
        error
    }

    /// Acts on the controls of one app and never sends mouse or keyboard input.
    #[cfg(windows)]
    pub fn for_background(seat: Arc<WingsuitSeatArbiter>, app: Arc<crate::BackgroundApp>) -> Self {
        let background = Arc::new(crate::background::Background::new(app));
        Self { background: Some(background), ..Self::for_seat(seat) }
    }

    /// Sees one app that the person picked and acts in it, with the real mouse and keyboard.
    pub fn for_app(seat: Arc<WingsuitSeatArbiter>, window: u64, process: ProcessIdentity) -> Self {
        Self { app: Some(Arc::new(PickedApp::new(window, process))), ..Self::for_seat(seat) }
    }

    /// Window-only Guide. The host supplies its own window capture primitive.
    /// Never let a private request fall through to the desktop or SendInput.
    #[cfg(windows)]
    pub fn for_window(
        hwnd: u64,
        pid: u32,
        capture_png: impl Fn() -> Result<Vec<u8>, String> + Send + Sync + 'static,
    ) -> Result<(Self, ProcessIdentity)> {
        let window = win::BoundWindow::bind(hwnd, pid, Box::new(capture_png))?;
        let identity = window.identity;
        Ok((Self { window: Some(Arc::new(window)), ..Self::default() }, identity))
    }

    fn require_owner(seat: Option<&WingsuitSeatArbiter>) -> Result<()> {
        if !seat.is_some_and(|s| s.current_owner(now_ms()).0 == WingsuitOwner::ThisApp) {
            bail!("Wingsuit control is on standby. Use the app that has control or take over in Mini.");
        }
        Ok(())
    }

    /// Sends a step from a thread of its own: an app can take seconds to come to the front.
    async fn input(&self, command: Command, stops: usize) -> Result<String> {
        let (seat, app, others) = (self.seat.clone(), self.app.clone(), self.others.clone());
        automater_std::runtime::spawn_blocking(move || {
            Self::send(seat.as_deref(), app.as_deref(), others.as_deref(), &command, stops)
        })
        .await
        .context("input dispatch join failed")?
        .map_err(|error| self.host_error(error))
    }

    fn send(
        seat: Option<&WingsuitSeatArbiter>,
        app: Option<&PickedApp>,
        others: Option<&OtherApps>,
        command: &Command,
        stops: usize,
    ) -> Result<String> {
        let types = matches!(command, Command::Type { .. } | Command::Press { .. } | Command::HoldKey { .. });
        let behind = if app.is_none() && types { PickedApp::behind() } else { None };
        // To let go is right wherever that is.
        let others = others.filter(|_| !types && !matches!(command, Command::ReleaseKey { .. } | Command::ReleaseMouse));
        let (command, mut way) = match (app.or(behind.as_ref()), others) {
            (Some(app), _) => Self::in_control(seat, || app.aim(command, stops))?,
            (None, Some(others)) => Self::in_control(seat, || others.aim(command, stops))?,
            (None, None) => {
                Self::require_owner(seat)?;
                return dispatch_platform_input(command, stops, None);
            }
        };
        let done = dispatch_platform_input(&command, stops, Some(&mut way))?;
        way.wait();
        if let Some(others) = others {
            others.moved(&way);
        }
        Ok(done)
    }

    /// Brings the picked app forward. Another one may take over before that or meanwhile.
    fn in_control<T>(seat: Option<&WingsuitSeatArbiter>, come_forward: impl FnOnce() -> Result<T>) -> Result<T> {
        Self::require_owner(seat)?;
        // Without this permission nobody can tell whether the app is in front.
        #[cfg(target_os = "macos")]
        crate::mac_input::allowed()?;
        let done = come_forward()?;
        Self::require_owner(seat)?;
        Ok(done)
    }

    fn resolve_element_center(&self, ref_id: u32) -> Option<(i32, i32)> {
        let tree = self.last_tree.lock().ok()?;
        tree.elements
            .iter()
            .find(|e| e.ref_id == ref_id)
            .map(|e| e.bounds.center())
    }
}

impl PlatformDriver for NativePlatformDriver {
    fn platform_name(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "windows"
        }
        #[cfg(target_os = "macos")]
        {
            "macos"
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            "linux"
        }
    }

    fn capabilities(&self) -> TargetCapabilities {
        #[cfg(windows)]
        if self.window.is_some() {
            return TargetCapabilities { screen_stream: true, accessibility_tree: true, ..Default::default() };
        }
        #[cfg(target_os = "linux")]
        if let Some(device) = &self.wayland {
            return TargetCapabilities {
                screen_stream: device.can_capture(),
                accessibility_tree: true, background_act: true, drive_act: true,
                ..Default::default()
            };
        }
        TargetCapabilities {
            screen_stream: true,
            accessibility_tree: true,
            background_act: true,
            drive_act: true,
            draw_overlay: true,
            ..Default::default()
        }
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        #[cfg(windows)]
        if self.window.is_some() {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        if self.wayland.is_some() { return Ok(Some(crate::wayland::HERE)); }
        self.others.as_ref().map_or_else(pointer, |others| others.pointer())
    }

    #[cfg(target_os = "linux")]
    fn reuse_frame(&self) -> bool {
        self.wayland.is_none()
    }

    fn capture_raw<'a>(&'a self, scope: &'a CaptureScope) -> BoxFuture<'a, Result<Option<RawFrame>>> {
        Box::pin(async move {
            #[cfg(target_os = "linux")]
            if let Some(device) = self.wayland.clone() {
                let control = match scope {
                    CaptureScope::OtherApps { display_index: 0 } => true,
                    CaptureScope::WholeDisplay { display_index: 0 } => false,
                    _ => return Ok(None),
                };
                let stops = STOPS.load(SeqCst);
                let seat = self.seat.clone();
                return automater_std::runtime::spawn_blocking(move || device.picture(control, || {
                    go_on(stops)?;
                    if control { Self::require_owner(seat.as_deref())?; }
                    Ok(())
                })).await.context("Wayland capture failed")?;
            }
            if matches!(scope, CaptureScope::AiFleetOnly) {
                return Ok(None);
            }
            #[cfg(windows)]
            if let Some(window) = self.window.clone() {
                let scope = scope.clone();
                return automater_std::runtime::spawn_blocking(move || window.capture(&scope))
                    .await
                    .context("window capture worker join failed")?;
            }
            if let Some(app) = self.app.clone() {
                return automater_std::runtime::spawn_blocking(move || app.picture())
                    .await
                    .context("app capture worker join failed")?;
            }
            // Background works from the list of controls.
            #[cfg(windows)]
            if self.background.is_some() && matches!(scope, CaptureScope::PrivateApp { .. }) {
                return Ok(None);
            }
            if matches!(scope, CaptureScope::PrivateApp { .. }) {
                bail!("Select an app window before requesting private capture.");
            }
            let scope = scope.clone();
            automater_std::runtime::spawn_blocking(move || capture_platform_frame(&scope))
                .await
                .context("screen capture worker join failed")?
        })
    }

    fn read_a11y_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            #[cfg(windows)]
            if let Some(window) = self.window.clone() {
                return automater_std::runtime::spawn_blocking(move || window.tree())
                    .await
                    .context("window accessibility worker join failed")?;
            }
            #[cfg(windows)]
            if let Some(background) = self.background.clone() {
                return automater_std::runtime::spawn_blocking(move || background.read())
                    .await
                    .context("background accessibility worker join failed");
            }
            #[cfg(target_os = "linux")]
            if let Some(wayland) = self.wayland.clone() {
                return automater_std::runtime::spawn_blocking(move || wayland.read()).await.context("Wayland reader failed")?;
            }
            let (app, others) = (self.app.clone(), self.others.is_some());
            let tree = automater_std::runtime::spawn_blocking(move || match app {
                Some(app) => app.read(),
                None => read_platform_tree(others),
            })
            .await
            .context("a11y tree worker join failed")??;
            if let Ok(mut slot) = self.last_tree.lock() {
                *slot = tree.clone();
            }
            Ok(tree)
        })
    }

    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            #[cfg(windows)]
            if self.window.is_some() {
                return self.read_a11y_tree().await;
            }
            #[cfg(windows)]
            if let Some(background) = &self.background {
                return Ok(background.shown());
            }
            #[cfg(target_os = "linux")]
            if self.wayland.is_some() {
                let places = places.to_vec();
                return automater_std::runtime::spawn_blocking(move || crate::Wayland::look(&places))
                    .await.context("Wayland inspection failed")?;
            }
            let (app, places) = (self.app.clone(), places.to_vec());
            #[cfg(windows)]
            let others = self.others.is_some();
            automater_std::runtime::spawn_blocking(move || match app {
                Some(app) => app.look(&places),
                // Under Mini, and behind it, only the list tells.
                #[cfg(windows)]
                None if others && (picked_app::mini_has(&places) || places.is_empty() && picked_app::mini_has_keyboard()) => {
                    read_platform_tree(true)
                }
                #[cfg(windows)]
                None => win::look(&places, None),
                #[cfg(target_os = "macos")]
                None => crate::mac_tree::look_now(None, &places),
                #[cfg(target_os = "linux")]
                None => crate::linux_tree::look(&places, None),
            })
            .await
            .context("a11y look worker join failed")?
        })
    }

    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        Box::pin(async move {
            let stops = STOPS.load(SeqCst);
            #[cfg(target_os = "linux")]
            if let Some(wayland) = self.wayland.clone() {
                let seat = self.seat.clone();
                let places = places.to_vec();
                return automater_std::runtime::spawn_blocking(move || wayland.reach(&places, || {
                    go_on(stops)?;
                    Self::require_owner(seat.as_deref())
                }))
                    .await.context("Wayland inspection failed")?.map(Some).map_err(|why| self.host_error(why));
            }
            // One window for Guide only, or Background: nothing has to come forward.
            #[cfg(windows)]
            if self.window.is_some() || self.background.is_some() {
                return Ok(None);
            }
            let (seat, picked, places) = (self.seat.clone(), self.app.clone(), places.to_vec());
            let others = self.others.clone().filter(|_| !places.is_empty());
            automater_std::runtime::spawn_blocking(move || {
                let behind = if picked.is_none() && places.is_empty() { PickedApp::behind() } else { None };
                let reach = || match (picked.as_deref().or(behind.as_ref()), &others) {
                    (Some(app), _) => app.reach(&places, stops).map(Some),
                    (None, Some(others)) => others.reach(&places, stops).map(Some),
                    (None, None) => Ok(None),
                };
                if picked.is_none() && behind.is_none() && others.is_none() {
                    return Ok(None);
                }
                Self::in_control(seat.as_deref(), reach)
            })
            .await
            .context("app reach worker join failed")?
            .map_err(|error| self.host_error(error))
        })
    }

    fn dispatch<'a>(&'a self, cmd: &'a VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
        let stops = STOPS.load(SeqCst);
        #[cfg(windows)]
        if self.window.is_some() && cmd.command.is_mutating() {
            bail!("App targeting supports Guide only.");
        }
        // Whatever the mode says: this driver never reaches the input layer below.
        #[cfg(windows)]
        if let Some(background) = self.background.clone() {
            if crate::background::step(&cmd.command).is_some() {
                Self::require_owner(self.seat.as_deref())?;
                let command = cmd.command.clone();
                return automater_std::runtime::spawn_blocking(move || background.run(&command))
                    .await
                    .context("background worker join failed");
            }
        }
        let started = Instant::now();
        #[cfg(target_os = "linux")]
        if let Some(wayland) = self.wayland.clone() {
            let named = matches!(cmd.command, Command::PressElement { .. } | Command::FocusElement { .. });
            // TypeElement can attest focus, but the portal cannot attest the typed text.
            if named || matches!(cmd.command, Command::TypeElement { .. }) || is_platform_input(&cmd.command) {
                let (seat, command) = (self.seat.clone(), cmd.command.clone());
                automater_std::runtime::spawn_blocking(move || {
                    wayland.dispatch(&command, || {
                        go_on(stops)?;
                        Self::require_owner(seat.as_deref())
                    })
                }).await.context("Wayland dispatch failed")?.map_err(|why| self.host_error(why))?;
                return Ok(ActionResult {
                    ok: true,
                    message: if named { "The app accepted the action." } else { "Sent through the Wayland portal." }.into(),
                    verification: ActionVerification {
                        state: if named { VerificationState::Verified } else { VerificationState::Unverified },
                        reason: if named { "atspi_action" } else { "wayland_portal_dispatched" }.into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                });
            }
        }
        match &cmd.command {
            Command::Open { target } => {
                Self::require_owner(self.seat.as_deref())?;
                #[cfg(windows)]
                if let Some(background) = &self.background {
                    background.opens();
                }
                launch_target_url_or_app(target)?;
                Ok(ActionResult {
                    ok: true,
                    message: format!("opened {target}"),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "os_open_spawned".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Command::Wait { ms } => {
                automater_std::runtime::sleep(std::time::Duration::from_millis((*ms).min(5_000))).await;
                Ok(ActionResult {
                    ok: true,
                    message: format!("waited {ms} ms"),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "wait_elapsed".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Command::Say { text } | Command::Done { summary: text } => Ok(ActionResult {
                ok: true,
                message: text.clone(),
                verification: ActionVerification {
                    state: VerificationState::Verified,
                    reason: "speech_or_summary".into(),
                },
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
            Command::Draw(_)
            | Command::Inspect { .. }
            | Command::Note { .. }
            | Command::Task { .. }
            | Command::Boss(BossVerb::ListAgents { .. }) => {
                Ok(ActionResult {
                    ok: true,
                    message: "handled by overlay/host".into(),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "non_input_command".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Command::PressElement { ref_id } => {
                let Some((x, y)) = self.resolve_element_center(*ref_id) else {
                    bail!("element #{ref_id} not found in current semantic tree");
                };
                let c = Command::Click {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                };
                self.input(c, stops).await?;
                Ok(ActionResult {
                    ok: true,
                    message: format!("pressed #{ref_id} at ({x},{y})"),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "element_click_dispatched".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Command::FocusElement { ref_id } => {
                let Some((x, y)) = self.resolve_element_center(*ref_id) else {
                    bail!("element #{ref_id} not found in current semantic tree");
                };
                self.input(Command::Click {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                }, stops).await?;
                Ok(ActionResult {
                    ok: true,
                    message: format!("focused #{ref_id} at ({x},{y})"),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "element_focus_dispatched".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            Command::TypeElement { ref_id, text } => {
                let Some((x, y)) = self.resolve_element_center(*ref_id) else {
                    bail!("element #{ref_id} not found in current semantic tree");
                };
                self.input(Command::Click {
                    x,
                    y,
                    button: MouseButton::Left,
                    count: 1,
                }, stops).await?;
                automater_std::runtime::sleep(std::time::Duration::from_millis(40)).await;
                self.input(Command::Type { text: text.clone() }, stops).await?;
                Ok(ActionResult {
                    ok: true,
                    message: format!("typed into #{ref_id}"),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "element_type_dispatched".into(),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
            other if !is_platform_input(other) => Ok(ActionResult {
                ok: false,
                message: "not possible on this computer yet".into(),
                verification: ActionVerification {
                    state: VerificationState::Unverified,
                    reason: "unsupported_command".into(),
                },
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
            other => {
                let msg = self.input(other.clone(), stops).await?;
                Ok(ActionResult {
                    ok: true,
                    message: msg,
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: format!("native_{}_input", self.platform_name()),
                    },
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
            }
        }
        })
    }

    fn release_all_held_inputs<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // Background holds nothing down, but the person may.
            #[cfg(windows)]
            if self.background.is_some() {
                return Ok(());
            }
            let stops = STOPS.fetch_add(1, SeqCst);
            #[cfg(target_os = "linux")]
            if let Some(wayland) = &self.wayland {
                wayland.stop();
                return Ok(());
            }
            automater_std::runtime::spawn_blocking(move || release_platform_inputs(stops))
                .await
                .context("release inputs join failed")?
        })
    }
}

fn launch_target_url_or_app(target: &str) -> Result<()> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        bail!("open target cannot be empty");
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        ProcessCommand::new("cmd")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/C", "start", "", trimmed])
            .spawn()
            .with_context(|| format!("spawning Windows start for {trimmed}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        let opened = ProcessCommand::new("open")
            .args(mac_open(trimmed))
            .output()
            .with_context(|| format!("spawning macOS open for {trimmed}"))?;
        if !opened.status.success() {
            bail!("macOS could not open {trimmed}: {}", String::from_utf8_lossy(&opened.stderr).trim());
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        ProcessCommand::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .with_context(|| format!("spawning xdg-open for {trimmed}"))?;
    }
    Ok(())
}

// ============================================================================
// Linux (X11 x11rb + XTEST + xdotool + grim/import fallback)
// ============================================================================
/// This program is black in every picture, so `OtherApps` needs nothing more here.
#[cfg(target_os = "linux")]
fn capture_platform_frame(_scope: &CaptureScope) -> Result<Option<RawFrame>> {
    let grim = std::env::var_os("WAYLAND_DISPLAY").is_some() && tool_exists("grim");
    // 1. Primary: pure-Rust X11 GetImage (fast, zero subprocesses), or ImageMagick (`import`).
    let shown = crate::linux_tree::picture(None, |sources| match linux_capture_x11(sources) {
        Ok(frame) if !is_all_black_rgba(&frame.rgba, frame.width, frame.height) => Ok(Some(frame)),
        _ if sources.is_none() && !grim && tool_exists("import") => linux_capture_tool("import", &["-window", "root", "png:-"]),
        _ => Ok(None),
    })?;
    // 2. Wayland (`grim`). Nobody can tell where its windows are and where they show a password,
    // so this picture stays uncertain.
    if shown.is_none() && grim {
        return linux_capture_tool("grim", &["-t", "png", "-"]);
    }
    Ok(shown)
}

/// The picture that another program takes.
#[cfg(target_os = "linux")]
fn linux_capture_tool(program: &str, args: &[&str]) -> Result<Option<RawFrame>> {
    let png_out = ProcessCommand::new(program).args(args).output().ok();

    if let Some(output) = png_out {
        if output.status.success() && !output.stdout.is_empty() {
            let (rgba, width, height) = decode_png_to_rgba(&output.stdout)?;
            let process = linux_active_window_pid().and_then(read_linux_process_identity);
            return Ok(Some(RawFrame {
                width,
                height,
                scale: 1.0,
                captured_ms: now_ms(),
                process,
                rgba,
                sensitive_rects: Vec::new(),
                password_detection_uncertain: true,
            }));
        }
    }
    Ok(None)
}

/// The screen as it is. Whoever takes it has to find out where it shows a password.
#[cfg(target_os = "linux")]
pub(crate) fn linux_capture_x11(sources: Option<&[crate::xwayland::Source]>) -> Result<RawFrame> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};

    let (conn, screen_num) = x11rb::connect(None).context("x11 connect failed")?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let width = screen.width_in_pixels;
    let height = screen.height_in_pixels;
    if width == 0 || height == 0 {
        bail!("x11 root screen has zero dimensions");
    }

    let (w, h) = (u32::from(width), u32::from(height));
    let image = conn.get_image(ImageFormat::Z_PIXMAP, root, 0, 0, width, height, !0u32)?.reply();
    // Rootless XWayland has no desktop pixmap. Keep the ordinary X11 path when it works.
    let rgba = match (image, sources) {
        (Err(x11rb::errors::ReplyError::X11Error(err)), Some(sources))
            if err.error_kind == x11rb::protocol::ErrorKind::Match =>
        {
            crate::xwayland::capture(&conn, w, h, sources)?
        }
        (reply, sources) => {
            let reply = reply.context("x11 get_image reply failed")?;
            let pixels = x11_pixels(&reply, w, h)?;
            match sources {
                Some(sources) if is_all_black_rgba(&pixels, w, h) => crate::xwayland::capture(&conn, w, h, sources)?,
                _ => pixels,
            }
        }
    };
    let process = linux_active_window_pid_on(&conn, root).and_then(read_linux_process_identity);
    Ok(RawFrame {
        width: w,
        height: h,
        scale: 1.0,
        captured_ms: now_ms(),
        process,
        rgba,
        sensitive_rects: Vec::new(),
        password_detection_uncertain: true,
    })
}

#[cfg(target_os = "linux")]
fn x11_pixels(reply: &x11rb::protocol::xproto::GetImageReply, w: u32, h: u32) -> Result<Vec<u8>> {
    let pixel_count = (w as usize) * (h as usize);
    let mut rgba = vec![0u8; pixel_count * 4];

    if reply.data.len() >= pixel_count * 4 {
        // Standard 32-bit BGRX/BGRA X11 pixmap.
        for (src, dst) in reply.data.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    } else if reply.data.len() >= pixel_count * 3 {
        // Packed 24-bit BGR pixmap.
        for (src, dst) in reply.data.chunks_exact(3).zip(rgba.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    } else {
        bail!(
            "unexpected x11 pixmap size: {} bytes for {}x{} (depth {})",
            reply.data.len(),
            w,
            h,
            reply.depth
        );
    }
    Ok(rgba)
}

#[cfg(target_os = "linux")]
fn linux_active_window_pid() -> Option<u32> {
    use x11rb::connection::Connection;
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    linux_active_window_pid_on(&conn, root)
}

#[cfg(target_os = "linux")]
fn linux_active_window_pid_on<C: x11rb::connection::Connection>(conn: &C, root: u32) -> Option<u32> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let active_atom = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok()?.reply().ok()?.atom;
    let pid_atom = conn.intern_atom(false, b"_NET_WM_PID").ok()?.reply().ok()?.atom;
    let active_prop = conn
        .get_property(false, root, active_atom, AtomEnum::WINDOW, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let win = active_prop.value32()?.next()?;
    if win == 0 {
        return None;
    }
    let pid_prop = conn
        .get_property(false, win, pid_atom, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    let pid = pid_prop.value32()?.next();
    pid
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_window_title<C: x11rb::connection::Connection>(
    conn: &C,
    win: u32,
    net_wm_name: u32,
    utf8_string: u32,
) -> Option<String> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    if let Ok(cookie) = conn.get_property(false, win, net_wm_name, utf8_string, 0, 256) {
        if let Ok(reply) = cookie.reply() {
            if !reply.value.is_empty() {
                if let Ok(s) = String::from_utf8(reply.value) {
                    let trimmed = s.trim_matches('\0').trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    if let Ok(cookie) = conn.get_property(false, win, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 256) {
        if let Ok(reply) = cookie.reply() {
            if !reply.value.is_empty() {
                let s = String::from_utf8_lossy(&reply.value);
                let trimmed = s.trim_matches('\0').trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

/// The list leaves this program out anyway.
#[cfg(target_os = "linux")]
fn read_platform_tree(_others: bool) -> Result<SemanticTree> {
    crate::linux_tree::read(None)
}

/// The windows on the screen, or only `own`, those of an app that the person picked. `front` is
/// the one that the order is about.
#[cfg(target_os = "linux")]
pub(crate) fn linux_windows(front: Option<u32>, own: Option<&[u32]>) -> Result<SemanticTree> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let mut tree = SemanticTree::default();
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Ok(tree);
    };
    let root = conn.setup().roots[screen_num].root;
    let client_list_atom = conn.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
    let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    let utf8_string = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;

    tree.target_app = front.and_then(|window| linux_window_title(&conn, window, net_wm_name, utf8_string));

    if let Ok(reply) = conn
        .get_property(false, root, client_list_atom, AtomEnum::WINDOW, 0, 64)?
        .reply()
    {
        if let Some(windows) = reply.value32() {
            let mut next_ref = 1u32;
            for win in windows.filter(|win| own.is_none_or(|own| own.contains(win))).take(32) {
                let title = linux_window_title(&conn, win, net_wm_name, utf8_string)
                    .unwrap_or_else(|| format!("window-{win}"));
                let Ok(geom) = conn.get_geometry(win).and_then(|c| Ok(c.reply())) else {
                    continue;
                };
                let Ok(geom) = geom else { continue };
                let coords = conn
                    .translate_coordinates(win, root, 0, 0)
                    .ok()
                    .and_then(|c| c.reply().ok());
                let (x, y) = coords
                    .map(|c| (c.dst_x as i32, c.dst_y as i32))
                    .unwrap_or((geom.x as i32, geom.y as i32));
                tree.elements.push(SemanticElement {
                    ref_id: next_ref,
                    role: "window".into(),
                    label: title,
                    bounds: Rect {
                        x,
                        y,
                        width: geom.width as u32,
                        height: geom.height as u32,
                    },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                });
                next_ref += 1;
            }
        }
    }

    Ok(tree)
}

/// xdotool leaves out a key that it does not know, presses the others and reports no error.
#[cfg(target_os = "linux")]
fn keys_of(chord: &str) -> Result<Vec<Key>> {
    let key = |part: &str| {
        let name = part.trim().to_ascii_lowercase();
        if let Some(key) = xdotool_key(&name) {
            return Some(key.to_string());
        }
        if let Some(number) = f_key(&name) {
            return linux_f_key_code(number).map(|code| code.to_string());
        }
        // It takes any other number for the code of a key, and "-h" for a question about itself.
        if !name.starts_with(|first: char| first.is_ascii_alphabetic()) {
            return None;
        }
        // Letting go of a key that is up changes nothing.
        let answer = ProcessCommand::new("xdotool").args(["keyup", &name]).output().ok()?;
        (answer.status.success() && answer.stderr.is_empty()).then_some(name)
    };
    chord.split('+').map(key).collect::<Option<_>>().with_context(|| format!("unrecognized key chord: {chord}"))
}

/// With the keyboard descriptions of 2025 xdotool presses Alt together with an F key that it
/// is given by name, and Alt+F4 closes a window. It takes the code of the key as it is.
#[cfg(target_os = "linux")]
fn linux_f_key_code(number: u32) -> Option<u8> {
    const BEFORE_F1: u32 = 0xffbd;

    let (conn, _) = x11rb::connect(None).ok()?;
    crate::linux_keys::keys_for(&conn, BEFORE_F1 + number).ok()?.first().copied()
}

#[cfg(target_os = "linux")]
fn send_turns(turns: &[Turn<Key>]) -> Result<()> {
    let mut args = Vec::new();
    for turn in turns {
        let (action, what) = match turn {
            Turn::Key(key, down) => (if *down { "keydown" } else { "keyup" }, key.clone()),
            Turn::Button(button, down) => {
                let button = match button {
                    MouseButton::Left => "1",
                    MouseButton::Middle => "2",
                    MouseButton::Right => "3",
                };
                (if *down { "mousedown" } else { "mouseup" }, button.into())
            }
            Turn::Move(x, y) => {
                args.extend(["mousemove".into(), x.to_string(), y.to_string()]);
                continue;
            }
        };
        args.extend([action.into(), what]);
    }
    if args.is_empty() {
        return Ok(());
    }
    run_xdotool(&args.iter().map(String::as_str).collect::<Vec<_>>())
}

#[cfg(target_os = "linux")]
fn dispatch_input(cmd: &Command, stops: usize) -> Result<String> {
    match cmd {
        Command::Move { x, y } => {
            if linux_xtest_move(*x, *y).is_err() {
                run_xdotool(&["mousemove", "--sync", &x.to_string(), &y.to_string()])?;
            }
            Ok(format!("moved cursor to ({x},{y})"))
        }
        Command::Click { x, y, button, count } => {
            let btn = match button {
                MouseButton::Left => 1u8,
                MouseButton::Middle => 2u8,
                MouseButton::Right => 3u8,
            };
            let clicks = (*count).max(1).min(3);
            if linux_xtest_click(*x, *y, btn, clicks).is_err() {
                run_xdotool(&[
                    "mousemove",
                    "--sync",
                    &x.to_string(),
                    &y.to_string(),
                    "click",
                    "--repeat",
                    &clicks.to_string(),
                    &btn.to_string(),
                ])?;
            }
            Ok(format!("clicked {button:?} x{clicks} at ({x},{y})"))
        }
        Command::Drag { x1, y1, x2, y2 } => {
            if linux_xtest_drag(*x1, *y1, *x2, *y2).is_err() {
                run_xdotool(&[
                    "mousemove",
                    "--sync",
                    &x1.to_string(),
                    &y1.to_string(),
                    "mousedown",
                    "1",
                    "mousemove",
                    "--sync",
                    &x2.to_string(),
                    &y2.to_string(),
                    "mouseup",
                    "1",
                ])?;
            }
            Ok(format!("dragged ({x1},{y1}) -> ({x2},{y2})"))
        }
        Command::Scroll { x, y, dx, dy } => {
            if *x != 0 || *y != 0 {
                let _ = linux_xtest_move(*x, *y);
            }
            let steps_y = ((*dy).abs() / 120).max(if *dy != 0 { 1 } else { 0 }).min(20);
            let steps_x = ((*dx).abs() / 120).max(if *dx != 0 { 1 } else { 0 }).min(20);
            if steps_y > 0 {
                // X11: button 4 = scroll up, button 5 = scroll down.
                let btn = if *dy > 0 { 5u8 } else { 4u8 };
                if linux_xtest_scroll(btn, steps_y as u8).is_err() {
                    run_xdotool(&["click", "--repeat", &steps_y.to_string(), &btn.to_string()])?;
                }
            }
            if steps_x > 0 {
                let btn = if *dx > 0 { 7u8 } else { 6u8 };
                let _ = linux_xtest_scroll(btn, steps_x as u8);
            }
            Ok(format!("scrolled dx={dx} dy={dy}"))
        }
        Command::Type { text } => {
            // In pieces of a fraction of a second, so that a stop can end it.
            let letters: Vec<char> = text.chars().collect();
            for piece in letters.chunks(20) {
                go_on(stops)?;
                run_xdotool(&["type", "--clearmodifiers", "--delay", "10", "--", &String::from_iter(piece)])?;
            }
            Ok(format!("typed {} chars", letters.len()))
        }
        Command::Press { chord } => {
            run_xdotool(&["key", "--clearmodifiers", &keys_of(chord)?.join("+")])?;
            Ok(format!("pressed {chord}"))
        }
        other => bail!("unsupported input command: {other:?}"),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn run_xdotool(args: &[&str]) -> Result<()> {
    let status = ProcessCommand::new("xdotool")
        .args(args)
        .status()
        .with_context(|| format!("failed to run xdotool {:?}", args))?;
    if !status.success() {
        bail!("xdotool exited with status {status}");
    }
    Ok(())
}

/// The X server forgets what is still on its way when a program hangs up. Without this wait
/// most clicks got lost, and a drag left the button down.
#[cfg(target_os = "linux")]
fn linux_arrived(conn: &impl x11rb::connection::Connection) -> Result<()> {
    x11rb::wrapper::ConnectionExt::sync(conn)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_xtest_move(x: i32, y: i32) -> Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    conn.xtest_fake_input(6, 0, 0, root, x as i16, y as i16, 0)?;
    linux_arrived(&conn)
}

#[cfg(target_os = "linux")]
fn linux_xtest_click(x: i32, y: i32, button: u8, count: u8) -> Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    conn.xtest_fake_input(6, 0, 0, root, x as i16, y as i16, 0)?;
    for _ in 0..count {
        conn.xtest_fake_input(4, button, 0, root, 0, 0, 0)?;
        conn.xtest_fake_input(5, button, 0, root, 0, 0, 0)?;
    }
    linux_arrived(&conn)
}

#[cfg(target_os = "linux")]
fn linux_xtest_drag(x1: i32, y1: i32, x2: i32, y2: i32) -> Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    conn.xtest_fake_input(6, 0, 0, root, x1 as i16, y1 as i16, 0)?;
    conn.xtest_fake_input(4, 1, 0, root, 0, 0, 0)?;
    conn.flush()?;
    for step in 1..=8 {
        let t = step as f32 / 8.0;
        let cx = (x1 as f32 + (x2 - x1) as f32 * t).round() as i16;
        let cy = (y1 as f32 + (y2 - y1) as f32 * t).round() as i16;
        conn.xtest_fake_input(6, 0, 0, root, cx, cy, 0)?;
        conn.flush()?;
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    conn.xtest_fake_input(5, 1, 0, root, 0, 0, 0)?;
    linux_arrived(&conn)
}

#[cfg(target_os = "linux")]
fn linux_xtest_scroll(button: u8, steps: u8) -> Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen_num) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen_num].root;
    for _ in 0..steps {
        conn.xtest_fake_input(4, button, 0, root, 0, 0, 0)?;
        conn.xtest_fake_input(5, button, 0, root, 0, 0, 0)?;
    }
    linux_arrived(&conn)
}

// ============================================================================
// Windows (Win32 GDI screen capture + SendInput + EnumChildWindows + UIPI)
// ============================================================================
// Absolute SendInput coordinates use 65,536 buckets. Aim at each
// pixel's center, including on monitors left or above the primary.
#[cfg(any(windows, test))]
fn absolute_axis(pixel: i32, origin: i32, extent: i32) -> i32 {
    let offset = i64::from(pixel) - i64::from(origin);
    (((2 * offset + 1) * 32_768) / i64::from(extent.max(1))).clamp(0, 65_535) as i32
}

#[cfg(target_os = "windows")]
pub(crate) mod win {
    use super::*;
    use crate::background::{automation, WaitLimit};
    use automater_wingsuit_core::safety::DEFAULT_BUTTON;
    use std::mem::size_of;
    use windows::core::{w, BOOL};
    use windows::Win32::{
        Foundation::{CloseHandle, E_FAIL, FILETIME, HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
            GetDIBits, PatBlt, ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO,
            BITMAPINFOHEADER, BI_RGB, BLACKNESS, DIB_RGB_COLORS, HALFTONE, SRCCOPY,
        },
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            Threading::{
                GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
            Variant::VARIANT,
        },
        UI::{
            Accessibility::{
                CUIAutomation, IUIAutomation, IUIAutomationElement, UIA_ButtonControlTypeId,
                UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId,
                UIA_EditControlTypeId, UIA_HyperlinkControlTypeId, UIA_ListItemControlTypeId,
                UIA_MenuItemControlTypeId, UIA_NativeWindowHandlePropertyId,
                UIA_RadioButtonControlTypeId, UIA_TabItemControlTypeId,
            },
            Input::KeyboardAndMouse::{
                SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
                KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
                MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
                MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
                MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
                MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
                VK_ESCAPE, VK_F1, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_MINUS,
                VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
            },
            WindowsAndMessaging::{
                EnumChildWindows, EnumWindows, FindWindowExW, GetAncestor, GetClassNameW,
                GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowLongW, GetWindowRect,
                GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, WindowFromPoint, GA_ROOT, GA_ROOTOWNER,
                GUITHREADINFO, GWL_STYLE,
                SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN,
            },
        },
    };

    const ES_PASSWORD_STYLE: i32 = 0x0020;
    /// BS_DEFPUSHBUTTON, BS_DEFSPLITBUTTON and BS_DEFCOMMANDLINK.
    const BS_DEFAULT: [i32; 3] = [1, 13, 15];

    pub(crate) fn read_process_identity_win(pid: u32) -> Option<ProcessIdentity> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut created = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            let ok = GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user).is_ok();
            let _ = CloseHandle(handle);
            if !ok {
                return None;
            }
            let ticks = ((created.dwHighDateTime as u64) << 32) | (created.dwLowDateTime as u64);
            Some(ProcessIdentity {
                pid,
                start_time_ns: ticks.saturating_mul(100),
            })
        }
    }

    pub(crate) fn process_of(window: HWND) -> Option<ProcessIdentity> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        read_process_identity_win(pid)
    }

    // The handle never comes from the webview. Keep both Windows identifiers
    // and the process creation time so a recycled PID cannot inherit a bind.
    pub(super) struct BoundWindow {
        handle: u64,
        pub(super) identity: ProcessIdentity,
        capture_png: Box<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>,
    }

    impl BoundWindow {
        pub(super) fn bind(
            handle: u64,
            pid: u32,
            capture_png: Box<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>,
        ) -> Result<Self> {
            if handle == 0 || pid == 0 || pid == std::process::id() {
                bail!("Choose another app.");
            }
            let identity = read_process_identity_win(pid).context("App identity unavailable.")?;
            let window = Self { handle, identity, capture_png };
            window.validate()?;
            Ok(window)
        }

        fn validate(&self) -> Result<(HWND, RECT)> {
            let hwnd = HWND(self.handle as usize as *mut _);
            let mut pid = 0;
            let mut rect = RECT::default();
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != self.identity.pid || read_process_identity_win(pid) != Some(self.identity)
                    || !IsWindowVisible(hwnd).as_bool()
                    || windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool()
                    || GetWindowRect(hwnd, &mut rect).is_err()
                    || rect.right <= rect.left || rect.bottom <= rect.top
                {
                    bail!("App window unavailable. Select the app again.");
                }
            }
            Ok((hwnd, rect))
        }

        pub(super) fn tree(&self) -> Result<SemanticTree> {
            let (hwnd, rect) = self.validate()?;
            let mut tree = read_window_tree(hwnd)?;
            self.validate()?;
            for element in &mut tree.elements {
                element.bounds.x = element.bounds.x.saturating_sub(rect.left);
                element.bounds.y = element.bounds.y.saturating_sub(rect.top);
            }
            Ok(tree)
        }

        pub(super) fn capture(&self, scope: &CaptureScope) -> Result<Option<RawFrame>> {
            if !matches!(scope, CaptureScope::PrivateApp { pid, start_time_ns, .. }
                if *pid == self.identity.pid && *start_time_ns == self.identity.start_time_ns) {
                bail!("App capture does not match the selected window.");
            }
            let (_, rect) = self.validate()?;
            let bytes = (self.capture_png)().map_err(automater_std::err::Error::msg)?;
            let (rgba, width, height) = decode_png_to_rgba(&bytes)?;
            let tree = self.tree()?;
            let (_, after) = self.validate()?;
            if rect != after || width == 0 || height == 0 {
                bail!("Window changed during capture. Try again.");
            }
            let sx = (rect.right - rect.left) as f32 / width as f32;
            let sy = (rect.bottom - rect.top) as f32 / height as f32;
            let sensitive_rects = tree.elements.iter().filter(|el| el.sensitive).map(|el| {
                let b = el.bounds;
                Rect {
                    x: (b.x as f32 / sx).floor() as i32,
                    y: (b.y as f32 / sy).floor() as i32,
                    width: (b.width as f32 / sx).ceil() as u32 + 1,
                    height: (b.height as f32 / sy).ceil() as u32 + 1,
                }
            }).collect();
            Ok(Some(RawFrame {
                width, height, scale: sx, captured_ms: now_ms(), process: Some(self.identity),
                rgba, sensitive_rects, password_detection_uncertain: tree.elements.is_empty(),
            }))
        }
    }

    pub(super) fn foreground_is_higher_elevation() -> Option<bool> {
        unsafe {
            let mut self_tok = windows::Win32::Foundation::HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut self_tok).is_err() {
                return None;
            }
            let mut self_elev = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let self_ok = GetTokenInformation(
                self_tok,
                TokenElevation,
                Some(&mut self_elev as *mut _ as *mut _),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(self_tok);
            if !self_ok || self_elev.TokenIsElevated != 0 {
                return Some(false);
            }
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return Some(false);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            if pid == 0 {
                return Some(false);
            }
            // If opening the foreground process with QUERY_LIMITED fails with access denied
            // while we are unelevated, treat as potentially elevated.
            let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return Some(true);
            };
            let mut fg_tok = windows::Win32::Foundation::HANDLE::default();
            let tok_ok = OpenProcessToken(proc_h, TOKEN_QUERY, &mut fg_tok).is_ok();
            let _ = CloseHandle(proc_h);
            if !tok_ok {
                return Some(true);
            }
            let mut fg_elev = TOKEN_ELEVATION::default();
            let _ = GetTokenInformation(
                fg_tok,
                TokenElevation,
                Some(&mut fg_elev as *mut _ as *mut _),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            let _ = CloseHandle(fg_tok);
            Some(fg_elev.TokenIsElevated != 0)
        }
    }

    /// What a picture of the screen shows.
    #[derive(Clone, Copy)]
    pub(crate) enum Shown<'a> {
        All,
        /// All but the windows of this very program.
        OtherApps,
        One(&'a PickedApp),
    }

    pub(crate) fn capture_screen(shown: Shown) -> Result<Option<RawFrame>> {
        unsafe {
            let full_w = GetSystemMetrics(SM_CXSCREEN);
            let full_h = GetSystemMetrics(SM_CYSCREEN);
            if full_w <= 0 || full_h <= 0 {
                return Ok(None);
            }
            let max_w = crate::driver::MAX_PLANNER_FRAME_WIDTH as i32;
            let (dst_w, dst_h, scale) = if full_w > max_w {
                let s = full_w as f32 / max_w as f32;
                let dh = ((full_h as f32 / s).round() as i32).max(1);
                (max_w, dh, s)
            } else {
                (full_w, full_h, 1.0f32)
            };

            let hdc_screen = GetDC(None);
            if hdc_screen.is_invalid() {
                bail!("GetDC(NULL) failed");
            }
            let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
            let hbm = CreateCompatibleBitmap(hdc_screen, dst_w, dst_h);
            let old = SelectObject(hdc_mem, hbm.into());
            let mut shows = true;
            let blt_ok = if let Shown::One(app) = shown {
                let empty = PatBlt(hdc_mem, 0, 0, dst_w, dst_h, BLACKNESS).as_bool();
                shows = app.paint(hdc_mem, scale);
                empty
            } else if dst_w == full_w && dst_h == full_h {
                BitBlt(hdc_mem, 0, 0, full_w, full_h, Some(hdc_screen), 0, 0, SRCCOPY).is_ok()
            } else {
                SetStretchBltMode(hdc_mem, HALFTONE);
                StretchBlt(
                    hdc_mem,
                    0,
                    0,
                    dst_w,
                    dst_h,
                    Some(hdc_screen),
                    0,
                    0,
                    full_w,
                    full_h,
                    SRCCOPY,
                )
                .as_bool()
            };

            if let Shown::OtherApps = shown {
                picked_app::paint_under_mini(hdc_mem, scale);
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: dst_w,
                    biHeight: -dst_h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
            let lines = GetDIBits(
                hdc_mem,
                hbm,
                0,
                dst_h as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );

            SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(None, hdc_screen);

            if !blt_ok {
                bail!("Win32 BitBlt/StretchBlt failed");
            }
            if lines == 0 {
                bail!("Win32 GetDIBits returned 0 scanlines");
            }
            if !shows {
                return Ok(None);
            }
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }

            let read = match shown {
                Shown::All => read_tree(false),
                Shown::OtherApps => read_tree(true),
                Shown::One(app) => app.read(),
            };
            let (sensitive_rects, password_detection_uncertain) =
                match read {
                    Ok(t) => (
                        t.elements
                            .into_iter()
                            .filter(|e| e.sensitive)
                            .map(|e| Rect {
                                x: ((e.bounds.x as f32) / scale).floor() as i32,
                                y: ((e.bounds.y as f32) / scale).floor() as i32,
                                width: ((e.bounds.width as f32) / scale).ceil().max(1.0) as u32,
                                height: ((e.bounds.height as f32) / scale).ceil().max(1.0) as u32,
                            })
                            .collect(),
                        false,
                    ),
                    Err(_) => (Vec::new(), true),
                };
            // Asked last: once an app is gone, nobody can tell where it showed a password.
            let process = match shown {
                Shown::All => process_of(GetForegroundWindow()),
                Shown::OtherApps => process_of(picked_app::window_in_use()),
                Shown::One(app) => app.process(),
            };

            Ok(Some(RawFrame {
                width: dst_w as u32,
                height: dst_h as u32,
                scale,
                captured_ms: now_ms(),
                process,
                rgba: bgra,
                sensitive_rects,
                password_detection_uncertain,
            }))
        }
    }

    /// Visits the controls of a window, breadth first, until `visit` returns false, `most`
    /// controls were seen or `budget_ms` is used up.
    pub(crate) fn walk_controls(
        uia: &IUIAutomation,
        window: IUIAutomationElement,
        most: usize,
        budget_ms: u128,
        mut visit: impl FnMut(&IUIAutomationElement) -> bool,
    ) {
        use std::collections::VecDeque;
        unsafe {
            let Ok(walker) = uia.ControlViewWalker() else {
                return;
            };
            let started = Instant::now();
            let mut queue: VecDeque<IUIAutomationElement> = VecDeque::new();
            queue.push_back(window);
            let mut visited = 0usize;

            while let Some(el) = queue.pop_front() {
                if visited >= most || started.elapsed().as_millis() > budget_ms {
                    break;
                }
                visited += 1;
                if !visit(&el) {
                    break;
                }
                if let Ok(mut child) = walker.GetFirstChildElement(&el) {
                    let mut siblings = 0usize;
                    loop {
                        queue.push_back(child.clone());
                        siblings += 1;
                        // Past the budget nothing more is visited. In an app that does not
                        // answer, each neighbour takes seconds.
                        let late = started.elapsed().as_millis() > budget_ms;
                        if siblings >= 40 || queue.len() >= most + 40 || late {
                            break;
                        }
                        match walker.GetNextSiblingElement(&child) {
                            Ok(next) => child = next,
                            Err(_) => break,
                        }
                    }
                }
            }
        }
    }

    /// What the person and the model get to know about a control, without its number.
    /// `None`: hidden, tiny, nameless or nothing to act on.
    pub(crate) fn describe(el: &IUIAutomationElement) -> Option<SemanticElement> {
        if unsafe { el.CurrentIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false) {
            return None;
        }
        describe_unseen(el).filter(|known| known.bounds.width >= 6 && known.bounds.height >= 6)
    }

    /// The same for a control that may be hidden or tiny: the keyboard reaches that as well.
    fn describe_unseen(el: &IUIAutomationElement) -> Option<SemanticElement> {
        unsafe {
            let role = match el.CurrentControlType().ok()? {
                id if id == UIA_ButtonControlTypeId => "button",
                id if id == UIA_EditControlTypeId => "field",
                id if id == UIA_HyperlinkControlTypeId => "link",
                id if id == UIA_TabItemControlTypeId => "tab",
                id if id == UIA_MenuItemControlTypeId => "menuitem",
                id if id == UIA_CheckBoxControlTypeId => "checkbox",
                id if id == UIA_RadioButtonControlTypeId => "radio",
                id if id == UIA_ComboBoxControlTypeId => "combobox",
                id if id == UIA_ListItemControlTypeId => "listitem",
                id if id == UIA_DocumentControlTypeId => "document",
                _ => return None,
            };
            let rect = el.CurrentBoundingRectangle().ok()?;
            let width = (rect.right - rect.left).max(0) as u32;
            let height = (rect.bottom - rect.top).max(0) as u32;
            let sensitive = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let label = if sensitive {
                "Password field".to_string()
            } else {
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                name.trim().chars().take(80).collect()
            };
            if !sensitive && label.is_empty() && role != "field" {
                return None;
            }
            Some(SemanticElement {
                ref_id: 0,
                role: role.to_string(),
                label,
                bounds: Rect { x: rect.left, y: rect.top, width, height },
                enabled: el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
                focused: el.CurrentHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
                sensitive,
                value_preview: None,
            })
        }
    }

    fn read_uia_elements(fg: HWND) -> Vec<SemanticElement> {
        let mut out = Vec::new();
        let uia: Result<IUIAutomation, _> = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        };
        let Ok(uia) = uia else {
            return out;
        };
        let Ok(window) = (unsafe { uia.ElementFromHandle(fg) }) else {
            return out;
        };
        walk_controls(&uia, window, 180, 25, |el| {
            if let Some(found) = describe(el) {
                out.push(SemanticElement { ref_id: (out.len() + 1) as u32, ..found });
            }
            out.len() < 60
        });
        out
    }

    /// The visible top-level windows, the top one first, and whether they are of this program.
    pub(crate) fn windows() -> Vec<(u64, bool)> {
        unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
            let mut process = 0;
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut process));
                if IsWindowVisible(window).as_bool() {
                    let found = &mut *(list.0 as *mut Vec<(u64, bool)>);
                    let id = window.0 as usize as u64;
                    found.push((id, process == std::process::id() && !crate::picked_app::counts_as_app(id)));
                }
            }
            true.into()
        }
        let mut found = Vec::new();
        let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) };
        found
    }

    /// Those of this program, or of all others.
    pub(crate) fn windows_of(this: bool) -> Vec<u64> {
        windows().into_iter().filter(|(_, own)| *own == this).map(|(window, _)| window).collect()
    }

    pub(crate) fn window_class(window: HWND) -> String {
        let mut class = [0u16; 128];
        let length = unsafe { GetClassNameW(window, &mut class) };
        String::from_utf16_lossy(&class[..length.max(0) as usize])
    }

    pub(crate) fn window_title(window: HWND) -> Option<String> {
        let mut title = [0u16; 256];
        let length = unsafe { GetWindowTextW(window, &mut title) };
        (length > 0).then(|| String::from_utf16_lossy(&title[..length as usize]))
    }

    /// What Enter presses while a field of this dialog has the keyboard. Only the style tells.
    fn default_buttons(dialog: HWND) -> Vec<SemanticElement> {
        unsafe extern "system" fn collect(part: HWND, list: LPARAM) -> BOOL {
            unsafe {
                let is_default = BS_DEFAULT.contains(&(GetWindowLongW(part, GWL_STYLE) & 0xf));
                if is_default && window_class(part).to_uppercase().contains("BUTTON") && IsWindowVisible(part).as_bool() {
                    (*(list.0 as *mut Vec<HWND>)).push(part);
                }
            }
            true.into()
        }
        let mut buttons: Vec<HWND> = Vec::new();
        let _ = unsafe { EnumChildWindows(Some(dialog), Some(collect), LPARAM(&mut buttons as *mut _ as isize)) };
        let button = |label: String| SemanticElement {
            ref_id: 0,
            role: DEFAULT_BUTTON.into(),
            label: label.replace('&', ""),
            bounds: Rect::default(),
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        };
        buttons.into_iter().filter_map(window_title).map(button).collect()
    }

    /// The controls at these places and the one that has the keyboard, in the windows with these
    /// titles. The list of a window leaves out many of them: it ends early, and an open menu is a
    /// window of its own. Without a place that list comes along. `counts`: whether a window may
    /// answer for a place. An error: the app does not tell.
    pub(crate) fn look(places: &[(i32, i32)], counts: Option<&dyn Fn(HWND) -> bool>) -> Result<SemanticTree> {
        const MOST_MS: u32 = 1_000;
        const PAGE_MS: u128 = 100;
        let uia = automation().context("Windows does not tell what is on the screen")?;
        let _limit = WaitLimit::new(&uia, MOST_MS);
        let walker = unsafe { uia.ControlViewWalker() }?;
        let started = Instant::now();
        let in_time = || match started.elapsed().as_millis() < MOST_MS.into() {
            true => Ok(()),
            false => Err(automater_std::err::anyhow!("the app does not tell in time what is there")),
        };
        // Nothing there is an answer as well, and comes as an error without a code.
        let told = |found: windows::core::Result<IUIAutomationElement>| {
            found.map(Some).or_else(|why| if why.code().is_ok() { Ok(None) } else { Err(why) })
        };
        // The control, and whether that or a page is there at all.
        let known = |found: windows::core::Result<IUIAutomationElement>, focused: bool| -> Result<(Option<SemanticElement>, bool)> {
            let (mut part, mut page) = (told(found)?, false);
            // A click on the text of a button presses the button. The page can be much further up.
            for up in 0.. {
                let Some(el) = part.filter(|_| up < 8 || !page) else { break };
                let known = match up {
                    8.. => None,
                    _ if focused => describe_unseen(&el),
                    _ => describe(&el),
                };
                // What did not come in time may look like nothing, or like a field without a password.
                in_time()?;
                if let Some(known) = known {
                    return Ok((Some(SemanticElement { focused: focused || known.focused, ..known }), true));
                }
                page |= unsafe { el.CurrentControlType() } == Ok(UIA_DocumentControlTypeId);
                part = told(unsafe { walker.GetParentElement(&el) })?;
            }
            in_time().map(|()| (None, page))
        };
        // A browser reads a page only once somebody asks, and until then it tells what it knew before.
        let in_page = |ask: &dyn Fn() -> windows::core::Result<IUIAutomationElement>, focused: bool| -> Result<Option<SemanticElement>> {
            let (asked, mut before) = (Instant::now(), None);
            loop {
                let (now, page) = known(ask(), focused)?;
                let name = now.as_ref().map(|el| (el.role.clone(), el.label.clone()));
                if page && asked.elapsed().as_millis() >= PAGE_MS && before.as_ref() == Some(&name) {
                    return Ok(now);
                }
                before = Some(name);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        // Windows overlooks the hole in a window of Mini now and then, for one while that paints.
        let in_the_app = |found: &windows::core::Result<IUIAutomationElement>| {
            let (Some(counts), Ok(el)) = (counts, found) else { return true };
            // Climbing there step by step takes 100 ms in a deep page.
            let window = || unsafe {
                let windowless = uia.CreatePropertyCondition(UIA_NativeWindowHandlePropertyId, &VARIANT::from(0))?;
                uia.CreateTreeWalker(&uia.CreateNotCondition(&windowless)?)?.NormalizeElement(el)?.CurrentNativeWindowHandle()
            };
            window().map_or(true, counts)
        };
        let mut tree = SemanticTree::default();
        let mut windows = Vec::new();
        for &(x, y) in places {
            let place = POINT { x, y };
            let window = unsafe { WindowFromPoint(place) };
            let ask = || {
                let mut asked = (0..5).map(|_| unsafe { uia.ElementFromPoint(place) });
                asked.find(in_the_app).unwrap_or_else(|| Err(E_FAIL.into()))
            };
            let is_page = window_class(window) == "Chrome_RenderWidgetHostHWND";
            tree.elements.extend(if is_page { in_page(&ask, false)? } else { known(ask(), false)?.0 });
            windows.push(unsafe { GetAncestor(window, GA_ROOT) });
        }
        let ask = || unsafe { uia.GetFocusedElement() };
        if places.is_empty() {
            let mut keys = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            let _ = unsafe { GetGUIThreadInfo(0, &mut keys) };
            let is_page = window_class(keys.hwndFocus).starts_with("Chrome_");
            tree.elements.extend(if is_page { in_page(&ask, true)? } else { known(ask(), true)?.0 });
            // The keys go to the marked entry of an open menu, but Windows names the menu bar.
            let mut menu = HWND::default();
            while let Ok(next) = unsafe { FindWindowExW(None, Some(menu), w!("#32768"), None) } {
                menu = next;
                if !unsafe { IsWindowVisible(menu) }.as_bool() {
                    continue;
                }
                let first = unsafe { uia.ElementFromHandle(menu).and_then(|menu| walker.GetFirstChildElement(&menu)) };
                let mut entry = told(first)?;
                while let Some(el) = entry {
                    in_time()?;
                    if unsafe { el.CurrentHasKeyboardFocus() }.is_ok_and(|marked| marked.as_bool()) {
                        tree.elements.extend(known(Ok(el), true)?.0);
                        break;
                    }
                    entry = told(unsafe { walker.GetNextSiblingElement(&el) })?;
                }
            }
            tree.elements.extend(read_tree(false)?.elements);
            in_time()?;
            windows.push(unsafe { GetForegroundWindow() });
        } else {
            tree.elements.extend(known(ask(), true).ok().and_then(|(el, _)| el));
        }
        tree.elements.extend(windows.iter().flat_map(|window| default_buttons(*window)));
        // Two windows of one app can show the same dialog.
        let owner = |window| Some(unsafe { GetAncestor(window, GA_ROOTOWNER) }).filter(|owner| *owner != window);
        let named = windows.into_iter().flat_map(|window| [Some(window), owner(window)]).flatten();
        tree.target_app = Some(named.filter_map(window_title).collect::<Vec<_>>().join(" | "));
        Ok(tree)
    }

    /// The controls of the window in front. `others`: while that is one of this very program, of
    /// the app that was in use before.
    pub(super) fn read_tree(others: bool) -> Result<SemanticTree> {
        read_window_tree(if others { picked_app::window_in_use() } else { unsafe { GetForegroundWindow() } })
    }

    fn read_window_tree(fg: HWND) -> Result<SemanticTree> {
        unsafe {
            let mut tree = SemanticTree::default();
            if fg.0.is_null() {
                return Ok(tree);
            }
            tree.target_app = window_title(fg);
            let uia_elements = read_uia_elements(fg);
            if !uia_elements.is_empty() {
                tree.elements = uia_elements;
                return Ok(tree);
            }
            struct EnumState {
                elements: Vec<SemanticElement>,
            }
            let mut state = EnumState { elements: Vec::new() };
            unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let st = &mut *(lparam.0 as *mut EnumState);
                if st.elements.len() >= 120 {
                    return BOOL(0);
                }
                if !IsWindowVisible(hwnd).as_bool() {
                    return BOOL(1);
                }
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    return BOOL(1);
                }
                let w = (rect.right - rect.left).max(0) as u32;
                let h = (rect.bottom - rect.top).max(0) as u32;
                if w == 0 || h == 0 {
                    return BOOL(1);
                }
                let mut cls = [0u16; 64];
                let cls_len = GetClassNameW(hwnd, &mut cls);
                let class_name = String::from_utf16_lossy(&cls[..cls_len as usize]);
                let mut txt = [0u16; 128];
                let txt_len = GetWindowTextW(hwnd, &mut txt);
                let label = String::from_utf16_lossy(&txt[..txt_len as usize]);
                let style = GetWindowLongW(hwnd, GWL_STYLE);
                let sensitive = class_name.eq_ignore_ascii_case("Edit") && (style & ES_PASSWORD_STYLE) != 0;
                let ref_id = (st.elements.len() + 1) as u32;
                st.elements.push(SemanticElement {
                    ref_id,
                    role: class_name.to_ascii_lowercase(),
                    label: if sensitive { "Password field".into() } else { label },
                    bounds: Rect {
                        x: rect.left,
                        y: rect.top,
                        width: w,
                        height: h,
                    },
                    enabled: true,
                    focused: false,
                    sensitive,
                    value_preview: None,
                });
                BOOL(1)
            }
            let _ = EnumChildWindows(Some(fg), Some(callback), LPARAM(&mut state as *mut _ as isize));
            tree.elements = state.elements;
            Ok(tree)
        }
    }

    fn abs_coords(x: i32, y: i32) -> (i32, i32) {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            (absolute_axis(x, vx, vw), absolute_axis(y, vy, vh))
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            bail!("Win32 SendInput delivered {sent} of {} events (possibly blocked by UIPI)", inputs.len());
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_vk(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn parse_vk(token: &str) -> Option<VIRTUAL_KEY> {
        let lower = token.trim().to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => Some(VK_CONTROL),
            "alt" | "option" => Some(VK_MENU),
            "shift" => Some(VK_SHIFT),
            "win" | "cmd" | "super" | "meta" => Some(VK_LWIN),
            "enter" | "return" => Some(VK_RETURN),
            "tab" => Some(VK_TAB),
            "esc" | "escape" => Some(VK_ESCAPE),
            "space" => Some(VK_SPACE),
            "backspace" | "bksp" => Some(VK_BACK),
            "del" | "delete" => Some(VK_DELETE),
            "up" | "arrowup" => Some(VK_UP),
            "down" | "arrowdown" => Some(VK_DOWN),
            "left" | "arrowleft" => Some(VK_LEFT),
            "right" | "arrowright" => Some(VK_RIGHT),
            "home" => Some(VK_HOME),
            "end" => Some(VK_END),
            "pageup" | "pgup" => Some(VK_PRIOR),
            "pagedown" | "pgdn" => Some(VK_NEXT),
            "plus" | "=" => Some(VK_OEM_PLUS),
            "minus" | "-" => Some(VK_OEM_MINUS),
            s if s.len() == 1 => {
                let ch = s.as_bytes()[0].to_ascii_uppercase();
                if ch.is_ascii_alphanumeric() {
                    Some(VIRTUAL_KEY(ch as u16))
                } else {
                    None
                }
            }
            s if s.starts_with('f') => {
                let n: u16 = s[1..].parse().ok()?;
                if (1..=12).contains(&n) {
                    Some(VIRTUAL_KEY(VK_F1.0 + (n - 1)))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub(super) type Key = VIRTUAL_KEY;

    /// Only a shortcut has more than one key.
    pub(super) fn keys_of(name: &str) -> Result<Vec<Key>> {
        Ok(vec![parse_vk(name).with_context(|| format!("unrecognized key: {name}"))?])
    }

    /// What a button sends when it goes down and when it goes up.
    fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
        match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        }
    }

    pub(super) fn send_turns(turns: &[Turn<Key>]) -> Result<()> {
        let event = |turn: &Turn<Key>| match *turn {
            Turn::Key(key, down) => key_vk(key, !down),
            Turn::Button(button, true) => mouse_input(0, 0, 0, button_flags(button).0),
            Turn::Button(button, false) => mouse_input(0, 0, 0, button_flags(button).1),
            Turn::Move(x, y) => {
                let (nx, ny) = abs_coords(x, y);
                mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
            }
        };
        send_inputs(&turns.iter().map(event).collect::<Vec<_>>())
    }

    /// Windows takes a whole text at once, so nothing here lasts long enough to be stopped.
    pub(super) fn dispatch_input(cmd: &Command, _stops: usize) -> Result<String> {
        match cmd {
            Command::Move { x, y } => {
                let (nx, ny) = abs_coords(*x, *y);
                send_inputs(&[mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])?;
                Ok(format!("moved to ({x},{y})"))
            }
            Command::Click { x, y, button, count } => {
                let (nx, ny) = abs_coords(*x, *y);
                let (down, up) = button_flags(*button);
                let mut batch = vec![mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                )];
                for _ in 0..(*count).max(1).min(3) {
                    batch.push(mouse_input(0, 0, 0, down));
                    batch.push(mouse_input(0, 0, 0, up));
                }
                send_inputs(&batch)?;
                Ok(format!("clicked {button:?} x{count} at ({x},{y})"))
            }
            Command::Drag { x1, y1, x2, y2 } => {
                let (nx1, ny1) = abs_coords(*x1, *y1);
                send_inputs(&[
                    mouse_input(nx1, ny1, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK),
                    mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN),
                ])?;
                let moved: Result<()> = (1..=8).try_for_each(|step| {
                    let t = step as f32 / 8.0;
                    let cx = (*x1 as f32 + (*x2 - *x1) as f32 * t).round() as i32;
                    let cy = (*y1 as f32 + (*y2 - *y1) as f32 * t).round() as i32;
                    let (nx, ny) = abs_coords(cx, cy);
                    send_inputs(&[mouse_input(
                        nx,
                        ny,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    )])?;
                    std::thread::sleep(std::time::Duration::from_millis(8));
                    Ok(())
                });
                // Nobody else would let go of it.
                send_inputs(&[mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP)])?;
                moved?;
                Ok(format!("dragged ({x1},{y1}) -> ({x2},{y2})"))
            }
            Command::Scroll { x, y, dx, dy } => {
                let mut batch = Vec::new();
                let (tx, ty) = (*x, *y);
                let (nx, ny) = abs_coords(tx, ty);
                batch.push(mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ));
                if *dy != 0 {
                    // Win32 positive wheel = scroll up; Wingsuit positive dy = scroll down.
                    let wheel = (-*dy) as i32 as u32;
                    batch.push(mouse_input(0, 0, wheel, MOUSEEVENTF_WHEEL));
                }
                if *dx != 0 {
                    batch.push(mouse_input(0, 0, *dx as u32, MOUSEEVENTF_HWHEEL));
                }
                send_inputs(&batch)?;
                Ok(format!("scrolled dx={dx} dy={dy} at ({tx},{ty})"))
            }
            Command::Type { text } => {
                let mut batch = Vec::with_capacity(text.len() * 2);
                for code_unit in text.encode_utf16() {
                    batch.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(0),
                                wScan: code_unit,
                                dwFlags: KEYEVENTF_UNICODE,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                    batch.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(0),
                                wScan: code_unit,
                                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
                send_inputs(&batch)?;
                Ok(format!("typed {} chars", text.chars().count()))
            }
            Command::Press { chord } => {
                let vks: Option<Vec<VIRTUAL_KEY>> = chord.split('+').map(parse_vk).collect();
                let vks = vks.with_context(|| format!("unrecognized key chord: {chord}"))?;
                let mut batch = Vec::with_capacity(vks.len() * 2);
                for &vk in &vks {
                    batch.push(key_vk(vk, false));
                }
                for &vk in vks.iter().rev() {
                    batch.push(key_vk(vk, true));
                }
                send_inputs(&batch)?;
                Ok(format!("pressed {chord}"))
            }
            other => bail!("unsupported input command: {other:?}"),
        }
    }
}

#[cfg(target_os = "windows")]
fn capture_platform_frame(scope: &CaptureScope) -> Result<Option<RawFrame>> {
    win::capture_screen(match scope {
        CaptureScope::OtherApps { .. } => win::Shown::OtherApps,
        _ => win::Shown::All,
    })
}

#[cfg(target_os = "windows")]
fn read_platform_tree(others: bool) -> Result<SemanticTree> {
    win::read_tree(others)
}

// ============================================================================
// macOS (`screencapture`; input in `mac_input`, buttons and fields in `mac_tree`)
// ============================================================================
/// What `open` has to be told: a link or a path as it is, everything else is the name of an app.
#[cfg(any(target_os = "macos", test))]
fn mac_open(target: &str) -> Vec<&str> {
    let link = target.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic()) && !rest.starts_with(' ')
    });
    if target.starts_with('/') || link { vec![target] } else { vec!["-a", target] }
}

#[cfg(target_os = "macos")]
fn capture_platform_frame(scope: &CaptureScope) -> Result<Option<RawFrame>> {
    struct TempFileGuard(std::path::PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let tmp = TempFileGuard(
        std::env::temp_dir().join(format!("wingsuit-cap-{}.png", std::process::id())),
    );
    let status = ProcessCommand::new("screencapture")
        .args(["-x", "-t", "png"])
        .arg(&tmp.0)
        .status()?;
    if !status.success() {
        return Ok(None);
    }
    let bytes = std::fs::read(&tmp.0)?;
    drop(tmp);
    let (mut rgba, width, height) = decode_png_to_rgba(&bytes)?;
    if let CaptureScope::OtherApps { .. } = scope {
        picked_app::paint_under_mini(&mut rgba, width as usize, height as usize);
    }
    let (sensitive_rects, password_detection_uncertain) = match read_platform_tree(true) {
        Ok(tree) => (
            tree.elements
                .into_iter()
                .filter(|el| el.sensitive)
                .map(|el| el.bounds)
                .collect(),
            false,
        ),
        Err(_) => (Vec::new(), true),
    };
    Ok(Some(RawFrame {
        width,
        height,
        scale: 1.0,
        captured_ms: now_ms(),
        process: None,
        rgba,
        sensitive_rects,
        password_detection_uncertain,
    }))
}

/// The list leaves this program out anyway.
#[cfg(target_os = "macos")]
fn read_platform_tree(_others: bool) -> Result<SemanticTree> {
    crate::mac_tree::read(None)
}

#[cfg(target_os = "macos")]
fn mac_process_identity(pid: u32) -> Option<ProcessIdentity> {
    extern "C" {
        fn proc_pidinfo(pid: i32, question: i32, argument: u64, told: *mut std::ffi::c_void, size: i32) -> i32;
    }
    // `proc_bsdinfo` ends with the time of the start, in seconds and microseconds.
    let mut told = [0u64; 17];
    // SAFETY: macOS writes at most as many bytes as it is told.
    let written = unsafe { proc_pidinfo(pid as i32, 3, 0, told.as_mut_ptr().cast(), 136) };
    (written == 136).then(|| ProcessIdentity { pid, start_time_ns: (told[15] * 1_000_000 + told[16]) * 1_000 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_input_lands_inside_the_requested_pixel() {
        for (origin, extent) in [(0, 5120), (-1920, 7040), (0, 2160), (-1200, 3360)] {
            for pixel in origin..origin + extent {
                let normalized = absolute_axis(pixel, origin, extent);
                assert_eq!(origin + normalized * extent / 65_536, pixel);
            }
        }
    }

    #[test]
    fn input_follows_handoff_takeover_and_release_without_a_cached_owner() {
        let dir = std::env::temp_dir().join(format!("wingsuit-input-{}-{}", std::process::id(), now_ms()));
        let mini = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, 11));
        let lite = Arc::new(WingsuitSeatArbiter::new(&dir, "lite", "Lite", 2, 22));
        let a = NativePlatformDriver::for_seat(mini.clone());
        let b = NativePlatformDriver::for_seat(lite.clone());
        let allowed = |driver: &NativePlatformDriver| {
            NativePlatformDriver::require_owner(driver.seat.as_deref()).is_ok()
        };
        assert!(!allowed(&NativePlatformDriver::new()));
        assert!(!allowed(&a) && !allowed(&b));
        assert!(mini.try_claim(now_ms(), false).unwrap());
        assert!(allowed(&a) && !allowed(&b));
        assert!(lite.try_claim(now_ms(), false).unwrap());
        assert!(!allowed(&a) && allowed(&b));
        assert!(mini.try_claim(now_ms(), true).unwrap());
        assert!(!lite.try_claim(now_ms(), false).unwrap());
        assert!(allowed(&a) && !allowed(&b));
        mini.release(now_ms()).unwrap();
        assert!(!allowed(&a) && !allowed(&b));
        assert!(lite.try_claim(now_ms(), false).unwrap());
        assert!(!allowed(&a) && allowed(&b));
        assert!(lite.try_claim(1, false).unwrap());
        assert!(!allowed(&b), "expired claim");
        let path = dir.join(automater_wingsuit_core::WINGSUIT_OWNER_LOCK_FILE);
        std::fs::write(&path, b"{").unwrap();
        assert!(!allowed(&a) && !allowed(&b), "unreadable claim");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_command_this_driver_cannot_carry_out_is_never_reported_as_done() {
        use automater_wingsuit_core::{DomVerb, ExecutionMode, SurfaceVerb, WingsuitTarget};

        let dir = std::env::temp_dir().join(format!("wingsuit-unsupported-{}-{}", std::process::id(), now_ms()));
        let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, 11));
        assert!(seat.try_claim(now_ms(), false).unwrap());
        let target = crate::LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(seat));
        // Mini reads this before it answers another AI for you.
        assert!(!target.capabilities().boss_ai_fleet);

        for command in [
            Command::Boss(BossVerb::SendAgent { session_id: "claude:1".into(), prompt: "Approve".into() }),
            Command::Boss(BossVerb::ApproveAgent { session_id: "claude:1".into() }),
            Command::Dom(DomVerb::Click { selector: "#pay".into() }),
            Command::Surface(SurfaceVerb::SwitchSpace { name: "Work".into() }),
            Command::VaultSecret { secret_ref: "login".into() },
            Command::PointLane { instruction: "the red button".into() },
            Command::CopyRegion { x: 0, y: 0, width: 10, height: 10 },
        ] {
            for mode in [ExecutionMode::Background, ExecutionMode::Drive] {
                let result = automater_std::runtime::block_on(target.execute(VerifiedCommand {
                    command: command.clone(),
                    mode,
                    observation_id: None,
                    ax_only: false,
                }))
                .unwrap();
                assert!(!result.ok, "{command:?} in {mode:?} was reported as done: {}", result.message);
                assert_eq!(result.verification.state, VerificationState::Unverified);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_does_not_fall_back_to_x11_for_pixels_pointer_or_unowned_input() {
        let driver = NativePlatformDriver {
            wayland: Some(Arc::new(crate::Wayland::new(|_| panic!("no input without a seat")))),
            ..Default::default()
        }.called("Lite");
        let caps = driver.capabilities();
        assert!(!caps.screen_stream && caps.accessibility_tree && caps.background_act && caps.drive_act);
        assert!(!driver.reuse_frame());
        assert_eq!(driver.pointer_position().unwrap(), Some(crate::wayland::HERE));
        let frame = automater_std::runtime::block_on(driver.capture_raw(&CaptureScope::WholeDisplay { display_index: 0 })).unwrap();
        assert!(frame.is_none());
        let refused = automater_std::runtime::block_on(driver.reach(&[(4, 8)])).unwrap_err();
        assert!(refused.to_string().contains("on standby"));
        let err = driver.host_error(automater_std::err::Error::msg(crate::MINI_IN_THE_WAY));
        assert_eq!(err.to_string(), "Lite is in the way. Move it, then try again.");
    }

    /// Nobody can bring this app to the front: it is not there.
    fn driver_for_a_picked_app(seat: Option<Arc<WingsuitSeatArbiter>>) -> NativePlatformDriver {
        let app = PickedApp::new(0, ProcessIdentity { pid: 0, start_time_ns: 0 });
        NativePlatformDriver { app: Some(Arc::new(app)), seat, ..Default::default() }
    }

    /// Another app may have taken over since the order began.
    #[test]
    fn without_control_no_app_comes_forward() {
        let refused = automater_std::runtime::block_on(driver_for_a_picked_app(None).reach(&[]));
        let refused = refused.expect_err("it had no control").to_string();
        assert!(refused.contains("on standby"), "{refused}");
    }

    /// An order ends with a stop, also while its step still waits for the app. In the thread of
    /// the order such a step would hold that up.
    #[test]
    fn a_step_waits_for_the_picked_app_in_a_thread_of_its_own() {
        let dir = std::env::temp_dir().join(format!("wingsuit-waits-{}-{}", std::process::id(), now_ms()));
        let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, 11));
        assert!(seat.try_claim(now_ms(), false).unwrap());
        let driver = driver_for_a_picked_app(Some(seat));
        driver.last_tree.lock().unwrap().elements.push(SemanticElement {
            ref_id: 1,
            role: "field".into(),
            label: "Name".into(),
            bounds: Rect { x: 0, y: 0, width: 90, height: 20 },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        });
        for command in [
            Command::PressElement { ref_id: 1 },
            Command::FocusElement { ref_id: 1 },
            Command::TypeElement { ref_id: 1, text: "Ada".into() },
            Command::Press { chord: "enter".into() },
        ] {
            let mode = automater_wingsuit_core::ExecutionMode::Drive;
            let step = VerifiedCommand { command, mode, observation_id: None, ax_only: false };
            let mut takes = driver.dispatch(&step);
            let waits = std::future::poll_fn(|cx| std::task::Poll::Ready(takes.as_mut().poll(cx).is_pending()));
            assert!(automater_std::runtime::block_on(waits), "{:?} held up the order", step.command);
            let refused = automater_std::runtime::block_on(takes).expect_err("nothing is there").to_string();
            assert!(refused.contains(crate::APP_OUT_OF_REACH), "{refused}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_mac_carries_out_every_input_command_the_driver_lets_through() {
        use crate::mac_input::{Held, Screen};

        let button = MouseButton::Left;
        for command in [
            Command::Move { x: 1, y: 1 },
            Command::Click { x: 1, y: 1, button, count: 1 },
            Command::Drag { x1: 1, y1: 1, x2: 2, y2: 2 },
            Command::Scroll { x: 0, y: 0, dx: 0, dy: 120 },
            Command::Type { text: "hi".into() },
            Command::Press { chord: "enter".into() },
            Command::HoldKey { key: "shift".into() },
            Command::ReleaseKey { key: "shift".into() },
            Command::HoldMouse { button },
            Command::ReleaseMouse,
        ] {
            assert!(is_platform_input(&command), "{command:?}");
            let screen = Screen { pointer: (0.0, 0.0), scale: 1.0 };
            assert!(Held::default().events(&command, &screen, &|_, _| None).is_ok(), "{command:?}");
        }
    }

    #[test]
    fn a_mac_is_told_whether_it_opens_an_app_or_a_link() {
        for app in ["TextEdit", "System Settings", "Google Chrome", "Divinity: Original Sin", "-e:notes"] {
            assert_eq!(mac_open(app), ["-a", app]);
        }
        for place in ["https://example.com/?q=red cars", "tel:5550100", "/Applications/Safari.app"] {
            assert_eq!(mac_open(place), [place]);
        }
    }

    #[test]
    fn parses_proc_stat_even_with_parentheses_and_spaces_in_comm() {
        let sample = "1234 (Web Content (1)) S 1 1234 1234 0 -1 4194304 10 0 0 0 5 2 0 0 20 0 4 0 987654 100 20";
        assert_eq!(parse_linux_proc_starttime(sample), Some(987654));
    }

    #[test]
    fn normalizes_wingsuit_chords_for_xdotool() {
        assert_eq!(normalize_xdotool_chord("ctrl+shift+t"), "ctrl+shift+t");
        assert_eq!(normalize_xdotool_chord("cmd+enter"), "super+Return");
        assert_eq!(normalize_xdotool_chord("alt+f4"), "alt+F4");
        assert_eq!(normalize_xdotool_chord("esc"), "Escape");
    }

    #[test]
    fn decodes_minimal_png_to_rgba() {
        let mut png_bytes = Vec::new();
        {
            let mut enc = automater_image::png::Encoder::new(&mut png_bytes, 2, 1);
            enc.set_color(automater_image::png::ColorType::Rgb);
            enc.set_depth(automater_image::png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
        }
        let (rgba, w, h) = decode_png_to_rgba(&png_bytes).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_current_linux_process_identity_for_frame_guard() {
        let pid = std::process::id();
        let id = read_linux_process_identity(pid).expect("current pid readable from /proc");
        assert_eq!(id.pid, pid);
        assert!(id.start_time_ns > 0);
    }
}
