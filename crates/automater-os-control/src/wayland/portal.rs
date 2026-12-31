// SPDX-License-Identifier: Apache-2.0
//! A single, non-persistent RemoteDesktop or ScreenCast grant. The connection owns the
//! session. Losing either must never fall through to XTEST or another screen.

use super::{coordinates::{Desktop, MutterScale}, layout, WaylandMonitor};
use automater_wingsuit_core::Rect;
use automater_std::{
    dbus::{Connection, Value as V},
    err::{bail, Context, Result},
};
use std::{
    io::Write,
    net::Shutdown,
    os::{fd::{AsFd, OwnedFd}, unix::net::UnixStream},
    sync::Mutex,
    time::{Duration, Instant},
};

const BUS: &str = "org.freedesktop.DBus";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const CAST: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST: &str = "org.freedesktop.portal.Request";
const TIMEOUT: Duration = Duration::from_secs(3);
const DENIED: &str = "Wayland access was not granted. Share one screen and allow remote interaction if requested, then try again.";

/// Check the two interfaces without creating a session or prompting the user.
pub(super) fn available() -> bool {
    let Ok(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS") else { return false };
    let Ok(mut conn) = Connection::connect_within(&address, Duration::from_millis(600)) else { return false };
    for (interface, name, required) in [(REMOTE, "AvailableDeviceTypes", 3), (CAST, "AvailableSourceTypes", 1)] {
        let args = [V::String(interface.into()), V::String(name.into())];
        let Ok(values) = conn.call_method(PORTAL, DESKTOP, "org.freedesktop.DBus.Properties", "Get", &args)
            else { return false };
        let [V::Variant(value)] = values.as_slice() else { return false };
        if !matches!(value.as_ref(), V::Uint32(bits) if bits & required == required) { return false }
    }
    true
}

fn options(pairs: Vec<(&str, V)>) -> V {
    V::Dict("s".into(), "v".into(), pairs.into_iter().map(|(key, value)| {
        (V::String(key.into()), V::Variant(Box::new(value)))
    }).collect())
}

fn get<'a>(dict: &'a V, name: &str) -> Option<&'a V> {
    let V::Dict(_, _, entries) = dict else { return None };
    entries.iter().find_map(|(key, value)| match (key, value) {
        (V::String(k), V::Variant(v)) if k == name => Some(v.as_ref()),
        _ => None,
    })
}

#[derive(Debug, PartialEq)]
struct Monitor {
    stream: u32,
    serial: Option<u64>,
    width: i32,
    height: i32,
    position: Option<(i32, i32)>,
}

impl Monitor {
    fn granted(response: &V, control: bool) -> Result<Self> {
        if control && !matches!(get(response, "devices"), Some(V::Uint32(devices)) if devices & 3 == 3) {
            bail!(DENIED);
        }
        let Some(V::Array(_, streams)) = get(response, "streams") else { bail!(DENIED) };
        let [V::Struct(stream)] = streams.as_slice() else { bail!(DENIED) };
        let [V::Uint32(stream), info] = stream.as_slice() else { bail!(DENIED) };
        if *stream == 0 || get(info, "source_type").is_some_and(|v| !matches!(v, V::Uint32(1))) {
            bail!(DENIED);
        }
        let Some(V::Struct(size)) = get(info, "logical_size").or_else(|| get(info, "size")) else { bail!(DENIED) };
        let [V::Int32(width), V::Int32(height)] = size.as_slice() else { bail!(DENIED) };
        if *width < 1 || *height < 1 { bail!(DENIED) }
        let serial = match get(info, "pipewire-serial") {
            Some(V::Uint64(serial)) if *serial != 0 => Some(*serial),
            None => None,
            _ => bail!(DENIED),
        };
        let position = match get(info, "position") {
            Some(V::Struct(pair)) => {
                let [V::Int32(x), V::Int32(y)] = pair.as_slice() else { bail!(DENIED) };
                Some((*x, *y))
            }
            None => None,
            _ => bail!(DENIED),
        };
        Ok(Self { stream: *stream, serial, width: *width, height: *height, position })
    }
}

/// Stop can interrupt a pending permission dialog without waiting for the input lock.
#[derive(Default)]
pub(super) struct Interrupt(Mutex<Control>);

#[derive(Default)]
struct Control {
    generation: usize,
    socket: Option<UnixStream>,
    close_request: Option<Vec<u8>>,
}

impl Interrupt {
    pub(super) fn generation(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    fn register(&self, generation: usize, socket: UnixStream) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.generation != generation { bail!("Wayland control stopped.") }
        state.socket = Some(socket);
        Ok(())
    }

    pub(super) fn disconnect(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).socket = None;
    }

    pub(super) fn cancel(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.generation = state.generation.wrapping_add(1);
        let close = state.close_request.take();
        if let Some(mut socket) = state.socket.take() {
            // Disconnecting alone can leave the desktop's consent dialog open.
            // This write is armed only while the worker is reading a Response.
            if let Some(close) = close {
                let _ = socket.set_nonblocking(true);
                let _ = socket.write_all(&close);
            }
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

#[derive(Debug)]
struct KdeCastFailed;

impl std::fmt::Display for KdeCastFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KDE could not start screen sharing. Try selecting a single monitor.")
    }
}

impl std::error::Error for KdeCastFailed {}

fn response(interface: &str, method: &str, body: &[V], desktop: impl FnOnce() -> Option<Desktop>) -> Result<V> {
    match body {
        [V::Uint32(0), response] => Ok(response.clone()),
        // KDE can time out starting a workspace stream after the user
        // selected it. Code 1 is cancellation and must never reopen a picker.
        [V::Uint32(2), V::Dict(k, v, entries)]
            if interface == CAST && method == "Start" && k == "s" && v == "v"
                && entries.is_empty() && desktop() == Some(Desktop::KWin) => Err(KdeCastFailed.into()),
        [V::Uint32(1), _] if interface == CAST => bail!("Screen sharing was canceled."),
        _ => bail!(DENIED),
    }
}

fn start_share<T>(cancel: &Interrupt, generation: usize, mut start: impl FnMut() -> Result<T>,
    retry: impl FnOnce() -> Result<bool>) -> Result<T> {
    let first = start();
    if !first.as_ref().is_err_and(|e| e.is::<KdeCastFailed>()) { return first }
    // The failed session owns a second copy of the D-Bus socket. Release
    // it before asking, and never reuse the failed grant or its stream ID.
    cancel.disconnect();
    if cancel.generation() != generation || !retry()? || cancel.generation() != generation {
        bail!("Screen sharing stopped.");
    }
    start()
}

struct Bus {
    conn: Connection,
    owner: String,
}

impl Bus {
    fn open(cancel: &Interrupt, generation: usize) -> Result<Self> {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")?;
        let mut conn = Connection::connect_with_fds(&address, TIMEOUT)?;
        cancel.register(generation, UnixStream::from(conn.as_fd().try_clone_to_owned()?))?;
        let path = "/org/freedesktop/DBus";
        let service = V::String(PORTAL.into());
        conn.call_method(BUS, path, BUS, "StartServiceByName", &[service.clone(), V::Uint32(0)])?;
        let reply = conn.call_method(BUS, path, BUS, "GetNameOwner", &[service])?;
        let [V::String(owner)] = reply.as_slice() else { bail!("No desktop portal.") };
        let rule = format!("type='signal',sender='{owner}',interface='{REQUEST}',member='Response'");
        conn.call_method(BUS, path, BUS, "AddMatch", &[V::String(rule)])?;
        Ok(Self { conn, owner: owner.clone() })
    }

    fn request(&mut self, cancel: &Interrupt, interface: &str, method: &str, args: &[V]) -> Result<V> {
        let reply = self.conn.call_method(&self.owner, DESKTOP, interface, method, args)?;
        let [V::ObjectPath(path)] = reply.as_slice() else { bail!(DENIED) };
        let close = automater_std::dbus::encode_method_call(
            self.conn.next_serial(), &self.owner, path, REQUEST, "Close", &[],
        );
        cancel.0.lock().unwrap_or_else(|e| e.into_inner()).close_request = Some(close);
        let until = Instant::now() + Duration::from_secs(90);
        loop {
            let left = until.checked_duration_since(Instant::now()).context("Wayland permission request expired.")?;
            self.conn.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            let msg = self.conn.read_next().context("Wayland permission was interrupted or expired.")?;
            if msg.msg_type == 4 && msg.sender.as_ref() == Some(&self.owner)
                && msg.path.as_ref() == Some(path) && msg.interface.as_deref() == Some(REQUEST)
                && msg.member.as_deref() == Some("Response")
            {
                cancel.0.lock().unwrap_or_else(|e| e.into_inner()).close_request = None;
                self.conn.set_read_timeout(Some(TIMEOUT))?;
                return response(interface, method, &msg.body, || Desktop::detect(&mut self.conn).ok());
            }
        }
    }
}

pub(super) struct Session {
    bus: Bus,
    path: String,
    monitor: Monitor,
    mutter: Option<MutterScale>,
    pub(super) kwin_workspace: bool,
    pub(super) last_crop: Option<u64>,
    pub(super) area: Rect,
    pub(super) closed: bool,
}

impl Session {
    pub(super) fn start(cancel: &Interrupt, generation: usize, control: bool,
        retry: impl FnOnce() -> Result<bool>) -> Result<Self> {
        let open = || Self::start_once(cancel, generation, control);
        if control { return open() }
        start_share(cancel, generation, open, retry)
    }

    fn start_once(cancel: &Interrupt, generation: usize, control: bool) -> Result<Self> {
        let mut bus = Bus::open(cancel, generation).context("Start the Wayland desktop portal to use Control and Background.")?;
        let interface = if control { REMOTE } else { CAST };
        let created = bus.request(cancel, interface, "CreateSession", &[options(vec![
            ("session_handle_token", V::String("lite".into())),
        ])])?;
        let Some(V::String(path) | V::ObjectPath(path)) = get(&created, "session_handle") else { bail!(DENIED) };
        let session = V::ObjectPath(path.clone());
        if control {
            bus.request(cancel, REMOTE, "SelectDevices", &[session.clone(), options(vec![("types", V::Uint32(3))])])?;
        }
        bus.request(cancel, CAST, "SelectSources", &[session.clone(), options(vec![
            ("types", V::Uint32(1)), ("multiple", V::Bool(false)),
        ])])?;
        let granted = bus.request(cancel, interface, "Start", &[session, V::String(String::new()), options(vec![])])?;
        Ok(Self { bus, path: path.clone(), monitor: Monitor::granted(&granted, control)?, mutter: None, kwin_workspace: false, last_crop: None, area: Rect::default(), closed: false })
    }

    pub(super) fn select(&mut self, outputs: &[WaylandMonitor], control: bool, choose: impl FnOnce() -> Option<usize>) -> Result<()> {
        let m = &self.monitor;
        let desktop = Desktop::detect(&mut self.bus.conn)?;
        self.area = layout::select(outputs, (m.width, m.height), m.position, desktop, choose)?;
        self.kwin_workspace = desktop == Desktop::KWin
            && (self.area.width, self.area.height) != self.dimensions();
        if control && desktop == Desktop::Mutter {
            self.mutter = Some(MutterScale::read(&mut self.bus.conn, m.position, outputs)?);
        }
        Ok(())
    }

    pub(super) fn dimensions(&self) -> (u32, u32) {
        (self.monitor.width as u32, self.monitor.height as u32)
    }

    /// Open a fresh connection restricted by the desktop to this grant. Never
    /// connect to the default PipeWire daemon with a potentially recycled ID.
    pub(super) fn video(&mut self) -> Result<(OwnedFd, String)> {
        let remote = self.bus.conn.call_method_fd(
            &self.bus.owner, DESKTOP, CAST, "OpenPipeWireRemote",
            &[V::ObjectPath(self.path.clone()), options(vec![])],
        )?;
        let target = match self.monitor.serial {
            Some(serial) => format!("target-object={serial}"),
            None => format!("path={}", self.monitor.stream),
        };
        Ok((remote, target))
    }

    /// A named AT-SPI action can otherwise outlive the user's portal grant.
    pub(super) fn ensure_open(&mut self) -> Result<()> {
        if self.bus.conn.call_method(&self.bus.owner, &self.path, "org.freedesktop.DBus.Properties",
            "GetAll", &[V::String("org.freedesktop.portal.Session".into())]).is_err() {
            self.closed = true;
            bail!("Wayland control ended. Share the screen again to continue.");
        }
        Ok(())
    }

    pub(super) fn notify(&mut self, method: &str, args: &[V]) -> Result<()> {
        let mut values = vec![V::ObjectPath(self.path.clone()), options(vec![])];
        values.extend_from_slice(args);
        if self.bus.conn.call_method(&self.bus.owner, DESKTOP, REMOTE, method, &values).is_err() {
            self.closed = true;
            bail!("Wayland control ended. Share the screen again to continue.");
        }
        Ok(())
    }

    pub(super) fn check_point(&self, x: i32, y: i32) -> Result<()> {
        layout::point(self.area, x, y).map(|_| ())
    }

    pub(super) fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        let (x, y) = layout::point(self.area, x, y)?;
        // Validate the original logical point first, then convert exactly
        // once at the portal boundary, including moves during a drag.
        let ((x, y), delta) = if let Some(scale) = &self.mutter {
            if let Err(why) = scale.validate(&mut self.bus.conn) {
                self.closed = true;
                return Err(why);
            }
            scale.motion(x, y, self.monitor.width, self.monitor.height)
        } else {
            ((f64::from(x), f64::from(y)), (0, 0))
        };
        self.notify("NotifyPointerMotionAbsolute", &[
            V::Uint32(self.monitor.stream), V::Double(x), V::Double(y),
        ])?;
        if delta != (0, 0) {
            self.notify("NotifyPointerMotion", &[
                V::Double(f64::from(delta.0)), V::Double(f64::from(delta.1)),
            ])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_kde_screencast_start_error_can_offer_another_share() {
        let failed = |desktop, interface, method, code| {
            response(interface, method, &[V::Uint32(code), options(vec![])], || desktop)
                .unwrap_err().is::<KdeCastFailed>()
        };
        let kde = Some(Desktop::KWin);
        assert!(failed(kde, CAST, "Start", 2));
        for desktop in [Some(Desktop::Mutter), Some(Desktop::Other), None] {
            assert!(!failed(desktop, CAST, "Start", 2));
        }
        assert!(!failed(kde, REMOTE, "Start", 2));
        assert!(!failed(kde, CAST, "SelectSources", 2));
        assert!(!failed(kde, CAST, "Start", 1));
        assert!(!failed(kde, CAST, "Start", 3));
        let malformed = response(CAST, "Start", &[V::Uint32(2)], || kde).unwrap_err();
        assert!(!malformed.is::<KdeCastFailed>());
        assert!(response(CAST, "Start", &[V::Uint32(0), options(vec![])], || unreachable!()).is_ok());
    }

    #[test]
    fn a_fresh_grant_needs_consent_and_only_one_retry_is_possible() {
        let cancel = Interrupt::default();
        let mut starts = 0;
        let granted = start_share(&cancel, 0, || {
            starts += 1;
            if starts == 1 { return Err(KdeCastFailed.into()) }
            Ok(25)
        }, || Ok(true)).unwrap();
        assert_eq!(granted, 25);
        for (accept, expected) in [(true, 2), (false, 1)] {
            let mut calls = 0;
            let result: Result<()> = start_share(&cancel, 0, || {
                calls += 1;
                Err(KdeCastFailed.into())
            }, || Ok(accept));
            assert!(result.is_err());
            assert_eq!(calls, expected);
        }
        let mut calls = 0;
        let stopped: Result<()> = start_share(&cancel, 0, || {
            calls += 1;
            Err(KdeCastFailed.into())
        }, || { cancel.cancel(); Ok(true) });
        assert!(stopped.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn stop_interrupts_a_pending_grant_and_prevents_late_registration() {
        use std::io::Read;
        let signal = Interrupt::default();
        let before = signal.generation();
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        signal.register(before, socket.try_clone().unwrap()).unwrap();
        signal.0.lock().unwrap().close_request = Some(b"close".to_vec());
        signal.cancel();
        let mut received = Vec::new();
        peer.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"close");
        assert!(signal.register(before, socket).is_err());
        assert_ne!(before, signal.generation());
    }

    #[test]
    fn a_partial_or_ambiguous_grant_never_enables_input() {
        let stream = V::Struct(vec![V::Uint32(20), options(vec![
            ("size", V::Struct(vec![V::Int32(1920), V::Int32(1080)])),
            ("logical_size", V::Struct(vec![V::Int32(960), V::Int32(540)])),
        ])]);
        let grant = |devices, streams| options(vec![
            ("devices", V::Uint32(devices)), ("streams", V::Array("(ua{sv})".into(), streams)),
        ]);
        let read_only = options(vec![("streams", V::Array("(ua{sv})".into(), vec![stream.clone()]))]);
        assert!(Monitor::granted(&read_only, false).is_ok());
        assert!(Monitor::granted(&read_only, true).is_err());
        assert!(Monitor::granted(&grant(1, vec![stream.clone()]), true).is_err());
        assert!(Monitor::granted(&grant(2, vec![stream.clone()]), true).is_err());
        assert!(Monitor::granted(&grant(3, vec![]), true).is_err());
        assert!(Monitor::granted(&grant(3, vec![stream.clone(), stream.clone()]), true).is_err());
        assert_eq!(Monitor::granted(&grant(3, vec![stream]), true).unwrap(), Monitor { stream: 20, serial: None, width: 960, height: 540, position: None });
    }
}
