// SPDX-License-Identifier: Apache-2.0
//! Input and pictures for a native Wayland client. Absolute coordinates belong to the
//! monitor shared through the desktop portal. Named controls come from AT-SPI.
mod capture;
mod coordinates;
mod layout;
mod portal;

pub use layout::WaylandMonitor;

use crate::{
    held::{Held, Turn},
    linux_tree::WaylandView,
    RawFrame,
    MINI_IN_THE_WAY,
};
use automater_std::{dbus::Value, err::{bail, Context, Result}};
use automater_wingsuit_core::{safety::SilentApp, Command, MouseButton, SemanticTree};
use portal::{Interrupt, Session};
use std::{
    sync::Mutex,
    thread::sleep,
    time::Duration,
};

/// An instant pointer verb. Wayland does not let a client poll the desktop
/// pointer. Leave it in place instead of treating a missing point as (0,0).
pub(crate) const HERE: (i32, i32) = (-1, -1);

/// Implemented by Lite's GTK host. Wayland deliberately withholds other
/// clients' global geometry. Only a locally reviewed frame can leave the driver.
pub trait WaylandScreen: Send + Sync {
    fn monitors(&self) -> Option<Vec<WaylandMonitor>>;
    fn retry_share(&self, _stopped: &dyn Fn() -> bool) -> bool { false }
    fn choose(&self, monitors: &[WaylandMonitor], stopped: &dyn Fn() -> bool) -> Option<usize>;
    fn clear(&self) -> bool;
    fn review(&self, width: u32, height: u32, rgba: Vec<u8>, stopped: &dyn Fn() -> bool) -> Option<Vec<u8>>;
}

pub struct Wayland {
    screen: Option<Box<dyn WaylandScreen>>,
    guard: Box<dyn Fn(bool) -> std::result::Result<bool, &'static str> + Send + Sync>,
    view: Mutex<WaylandView>,
    connection: Mutex<Option<Input>>,
    interrupt: Interrupt,
}

struct Input {
    generation: usize,
    control: bool,
    controls_only: bool,
    monitors: Vec<WaylandMonitor>,
    session: Session,
    held: Held<i32>,
}

impl Wayland {
    /// The guard checks GTK's actual pointer or keyboard focus on its UI thread.
    pub fn new(guard: impl Fn(bool) -> std::result::Result<bool, &'static str> + Send + Sync + 'static) -> Self {
        Self {
            screen: None, guard: Box::new(guard), view: Mutex::default(), connection: Mutex::default(),
            interrupt: Interrupt::default(),
        }
    }

    pub fn with_screen(mut self, screen: impl WaylandScreen + 'static) -> Self {
        self.screen = Some(Box::new(screen));
        self
    }

    pub(crate) fn can_capture(&self) -> bool {
        self.screen.is_some() && capture::available()
    }

    /// These probes do not grant permission. Only a portal Start response can do that.
    pub fn readiness() -> crate::ReadinessReport {
        let available = portal::available();
        let accessibility = WaylandView::available();
        crate::ReadinessReport {
            os: crate::HostOs::Linux,
            ready: available,
            permissions: crate::PermissionReadiness {
                screen_capture: available && accessibility && capture::available(),
                accessibility,
                microphone: true,
                input_monitoring: false,
                elevated_foreground_blocked: false,
            },
            problems: if available { vec![] } else {
                vec!["Wayland control needs a desktop portal with screen sharing, keyboard and pointer support.".into()]
            },
            overlay_capture_excluded: true,
            pixel_password_blackout: false,
        }
    }

    pub fn stop(&self) {
        self.interrupt.cancel();
        if let Ok(mut current) = self.connection.try_lock() {
            *current = None;
        }
    }

    fn monitors(&self) -> Result<Vec<WaylandMonitor>> {
        layout::layout(self.screen.as_ref().and_then(|s| s.monitors()))
    }

    pub(crate) fn read(&self) -> Result<SemanticTree> {
        self.read_with(WaylandView::read)
    }

    fn read_with(&self, inspect: impl FnOnce() -> Result<WaylandView>) -> Result<SemanticTree> {
        // The engine asks for controls concurrently with capture, even before
        // a grant and when pictures are declined. Window-relative AT-SPI data
        // cannot establish which monitor owns a label, value or app name.
        let mut view = WaylandView::default();
        if let Ok(outputs) = self.monitors() {
            if outputs.len() == 1 {
                let current = inspect()?;
                if self.monitors().ok().as_ref() == Some(&outputs) { view = current; }
            }
        }
        let tree = view.tree.clone();
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = view;
        Ok(tree)
    }

    // Only the local action safety check uses this view. Keep password
    // detection active even where no controls can be sent to the planner.
    pub(crate) fn look(places: &[(i32, i32)]) -> Result<SemanticTree> {
        // No Wayland API can attest which app is at a global coordinate. Use
        // the engine's existing confirmation rule for an uninspectable point.
        if !places.is_empty() {
            return Err(SilentApp("Wayland screen".into()).into());
        }
        let view = WaylandView::read()?;
        if view.tree.target_app.is_none() { return Err(SilentApp("Wayland window".into()).into()) }
        Ok(view.tree)
    }

    fn guard(&self, keyboard: bool) -> Result<()> {
        match (self.guard)(keyboard) {
            Ok(true) => Ok(()),
            Ok(false) => bail!(MINI_IN_THE_WAY),
            Err(reason) => bail!(reason),
        }
    }

    fn use_session<T>(
        &self,
        control: bool,
        check: impl Fn() -> Result<()>,
        operation: impl FnOnce(&mut Input, bool) -> Result<T>,
    ) -> Result<T> {
        let generation = self.interrupt.generation();
        let mut current = self.connection.lock().unwrap_or_else(|e| e.into_inner());
        check()?;
        if generation != self.interrupt.generation() { bail!("Wayland control stopped.") }
        if current.as_ref().is_some_and(|input| input.generation != generation || input.control != control) {
            // The interrupt handle owns another copy of the session socket.
            // Drop both copies before switching between input and read-only.
            self.interrupt.disconnect();
            *current = None;
        }
        let new = current.is_none();
        if new {
            let monitors = self.monitors()?;
            let open = || -> Result<Session> {
                let stopped = || self.interrupt.generation() != generation || check().is_err();
                let mut session = Session::start(&self.interrupt, generation, control, || {
                    let Some(screen) = self.screen.as_ref() else { return Ok(false) };
                    if stopped() || !screen.retry_share(&stopped) || stopped() { return Ok(false) }
                    if self.monitors()? != monitors { bail!(layout::CHANGED) }
                    // Focus can still belong to the closing GTK dialog.
                    // picture checks the visible windows and protected fields
                    // after the picker closes, before opening PipeWire.
                    Ok(true)
                })?;
                check()?;
                if self.monitors()? != monitors { bail!(layout::CHANGED) }
                session.select(&monitors, control, || {
                    self.screen.as_ref()?.choose(&monitors, &stopped)
                })?;
                Ok(session)
            };
            let session = open().inspect_err(|_| self.interrupt.cancel())?;
            *current = Some(Input { generation, control, monitors, controls_only: false, session, held: Held::nothing() });
            // The consent dialog has to leave before we ask GTK about focus.
            sleep(Duration::from_millis(500));
        }
        let input = current.as_mut().context("Wayland control stopped.")?;
        let result = check().and_then(|_| self.validate(input))
            .and_then(|_| input.session.ensure_open()).and_then(|_| operation(input, new));
        if result.is_err() {
            for turn in input.held.release_all() {
                let _ = input.send(turn);
            }
        }
        if input.session.closed || generation != self.interrupt.generation() {
            self.interrupt.cancel();
            *current = None;
        }
        result
    }

    fn validate(&self, input: &mut Input) -> Result<()> {
        if self.monitors().ok().as_ref() != Some(&input.monitors) {
            input.session.closed = true;
            bail!(layout::CHANGED);
        }
        Ok(())
    }

    pub(crate) fn picture(&self, control: bool, check: impl Fn() -> Result<()>) -> Result<Option<RawFrame>> {
        let Some(screen) = self.screen.as_ref() else { return Ok(None) };
        // Skip the portal entirely when no picture can be shared. Input-only
        // sessions keep working when video decoding or inspection is unavailable.
        if !capture::available() || !screen.clear() { return Ok(None) }
        let current = self.connection.lock().unwrap_or_else(|e| e.into_inner());
        let existing = current.as_ref().filter(|input| input.control == control);
        if existing.is_some_and(|input| input.controls_only) { return Ok(None) }
        let needs_grant = existing.is_none();
        drop(current);
        if needs_grant && WaylandView::for_picture().is_none() { return Ok(None) }
        self.use_session(control, &check, |input, _| {
            if input.controls_only || !screen.clear() { return Ok(None) }
            let Some(before) = WaylandView::for_picture() else { return Ok(None) };
            let generation = input.generation;
            let stopped = || self.interrupt.generation() != generation || check().is_err();
            let (width, height) = (input.session.area.width, input.session.area.height);
            let Ok(pixels) = capture::take(&mut input.session, stopped) else {
                input.session.ensure_open()?;
                input.controls_only = true;
                return Ok(None);
            };
            let captured_ms = crate::native_driver::now_ms();
            self.validate(input)?;
            if stopped() || crate::is_all_black_rgba(&pixels, width, height) || !screen.clear()
                || !WaylandView::for_picture().is_some_and(|after| before.unchanged(&after))
            {
                return Ok(None);
            }
            input.session.ensure_open()?;
            let Some(rgba) = screen.review(width, height, pixels, &stopped) else {
                input.controls_only = true;
                return Ok(None);
            };
            // Never reuse a preview after Stop, a seat change, or portal revocation.
            input.session.ensure_open()?;
            check()?;
            self.validate(input)?;
            if stopped() { return Ok(None) }
            Ok(Some(RawFrame {
                width, height, scale: 1.0, captured_ms, process: None, rgba,
                sensitive_rects: vec![], password_detection_uncertain: false,
            }))
        })
    }

    pub(crate) fn reach(&self, places: &[(i32, i32)], check: impl Fn() -> Result<()>) -> Result<Result<SemanticTree>> {
        self.use_session(true, check, |input, new| {
            if let Some(&(x, y)) = places.first() {
                if (x, y) == HERE && new {
                    bail!("Screen shared. Point at the target and try again.");
                }
                input.point(x, y)?;
                self.guard(false)?;
            }
            Ok(Self::look(places))
        })
    }

    pub(crate) fn dispatch(&self, command: &Command, check: impl Fn() -> Result<()>) -> Result<()> {
        self.use_session(true, &check, |input, new| {
            let key = |down: bool| -> Result<()> {
                check()?;
                if down { self.guard(true)?; }
                Ok(())
            };
            let button = |down: bool| -> Result<()> {
                check()?;
                if down { self.guard(false)?; }
                Ok(())
            };
            if new && (command.target_coords() == Some(HERE) || matches!(command, Command::HoldMouse { .. })) {
                bail!("Screen shared. Point at the target and try again.");
            }
            match command {
                Command::Click { x, y, button: which, count } => {
                    input.point(*x, *y)?;
                    for i in 0..(*count).clamp(1, 3) {
                        if i > 0 { sleep(Duration::from_millis(60)); }
                        button(true)?;
                        input.tap(*which)?;
                    }
                }
                Command::Move { x, y } => input.session.move_to(*x, *y)?,
                Command::Drag { x1, y1, x2, y2 } => {
                    input.session.check_point(*x2, *y2)?;
                    input.point(*x1, *y1)?;
                    button(true)?;
                    let left = MouseButton::Left;
                    input.send(Turn::Button(left, true))?;
                    let moved = check().and_then(|_| input.point(*x2, *y2));
                    let up = input.send(Turn::Button(left, false));
                    moved.and(up)?;
                }
                Command::Scroll { x, y, dx, dy } => {
                    // The wheel with no explicit point turns under the pointer.
                    if (*x, *y) != (0, 0) { input.point(*x, *y)?; }
                    else if new { bail!("Screen shared. Point at the target and try again."); }
                    for (axis, delta) in [(0, *dy), (1, *dx)] {
                        if delta == 0 { continue; }
                        button(true)?;
                        let steps = delta.signum() * (delta.unsigned_abs() / 120).clamp(1, 20) as i32;
                        input.session.notify("NotifyPointerAxisDiscrete", &[Value::Uint32(axis), Value::Int32(steps)])?;
                    }
                }
                Command::Press { chord } => {
                    let keys = keysyms(chord)?;
                    key(true)?;
                    input.stroke(&keys, &check)?;
                }
                Command::Type { text } => input.type_text(text, || key(true))?,
                Command::HoldKey { .. } | Command::ReleaseKey { .. } | Command::HoldMouse { .. } | Command::ReleaseMouse => {
                    let keys = match command {
                        Command::HoldKey { key } | Command::ReleaseKey { key } => keysyms(key)?,
                        _ => vec![],
                    };
                    for turn in input.held.turns(command, keys, None) {
                        match turn {
                            Turn::Key(_, down) => key(down)?,
                            Turn::Button(_, down) => button(down)?,
                            _ => check()?,
                        }
                        input.send(turn)?;
                    }
                }
                Command::PressElement { ref_id } | Command::FocusElement { ref_id } | Command::TypeElement { ref_id, .. } => {
                    check()?;
                    if input.monitors.len() != 1 {
                        bail!("Named controls cannot be located on one Wayland monitor.");
                    }
                    let view = self.view.lock().unwrap_or_else(|e| e.into_inner());
                    view.act(*ref_id, !matches!(command, Command::PressElement { .. }), || {
                        check()?;
                        input.session.ensure_open()
                    })?;
                    if let Command::TypeElement { text, .. } = command {
                        sleep(Duration::from_millis(60));
                        view.require_focus(*ref_id)?;
                        input.type_text(text, || key(true))?;
                    }
                }
                _ => bail!("This action is not available through Wayland."),
            }
            Ok(())
        })
    }
}

impl Input {
    fn point(&mut self, x: i32, y: i32) -> Result<()> {
        if (x, y) != HERE {
            self.session.move_to(x, y)?;
            // A portal reply precedes the compositor's enter / leave events.
            sleep(Duration::from_millis(80));
        }
        Ok(())
    }

    fn send(&mut self, turn: Turn<i32>) -> Result<()> {
        let (method, code, down) = match turn {
            Turn::Move(x, y) => return self.session.move_to(x, y),
            Turn::Button(button, down) => {
                let code = match button {
                    MouseButton::Left => 0x110,
                    MouseButton::Right => 0x111,
                    MouseButton::Middle => 0x112,
                };
                ("NotifyPointerButton", code, down)
            }
            Turn::Key(key, down) => ("NotifyKeyboardKeysym", key, down),
        };
        self.session.notify(method, &[Value::Int32(code), Value::Uint32(down.into())])
    }

    fn tap(&mut self, button: MouseButton) -> Result<()> {
        self.send(Turn::Button(button, true))?;
        self.send(Turn::Button(button, false))
    }

    fn stroke(&mut self, keys: &[i32], check: impl Fn() -> Result<()>) -> Result<()> {
        let mut sent = 0;
        let mut result = Ok(());
        for &key in keys {
            result = check().and_then(|_| self.send(Turn::Key(key, true)));
            if result.is_err() { break }
            sent += 1;
        }
        for &key in keys[..sent].iter().rev() {
            result = result.and(self.send(Turn::Key(key, false)));
        }
        result
    }

    fn type_text(&mut self, text: &str, check: impl Fn() -> Result<()>) -> Result<()> {
        let keys: Vec<_> = text.chars().map(symbol).collect::<Result<_>>()?;
        for key in keys {
            self.stroke(&[key], &check)?;
        }
        Ok(())
    }
}

fn symbol(c: char) -> Result<i32> {
    Ok(match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        _ if c.is_control() => bail!("Unsupported control character."),
        _ if c as u32 <= 255 => c as i32,
        _ => 0x01000000 | c as i32,
    })
}

fn keysyms(chord: &str) -> Result<Vec<i32>> {
    chord.split('+').map(|part| {
        let name = part.trim().to_ascii_lowercase();
        Ok(match name.as_str() {
            "ctrl" | "control" => 0xffe3,
            "alt" | "option" => 0xffe9,
            "cmd" | "super" | "win" | "meta" => 0xffeb,
            "shift" => 0xffe1,
            "enter" | "return" => 0xff0d,
            "esc" | "escape" => 0xff1b,
            "tab" => 0xff09,
            "space" => 32,
            "backspace" | "bksp" => 0xff08,
            "del" | "delete" => 0xffff,
            "home" => 0xff50,
            "left" | "arrowleft" => 0xff51,
            "up" | "arrowup" => 0xff52,
            "right" | "arrowright" => 0xff53,
            "down" | "arrowdown" => 0xff54,
            "pageup" | "pgup" => 0xff55,
            "pagedown" | "pgdn" => 0xff56,
            "end" => 0xff57,
            "plus" => 43,
            "minus" => 45,
            one if one.chars().count() == 1 => symbol(one.chars().next().unwrap())?,
            other => match other.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()) {
                Some(n @ 1..=35) => 0xffbd + n,
                _ => bail!("Unrecognized key in shortcut."),
            },
        })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_or_unverified_outputs_withhold_names_and_clear_previous_references() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        struct Screens(Arc<AtomicUsize>);
        impl WaylandScreen for Screens {
            fn monitors(&self) -> Option<Vec<WaylandMonitor>> {
                let count = self.0.load(Ordering::SeqCst);
                (count > 0).then(|| (0..count).map(|id| WaylandMonitor {
                    identity: id, x: id as i32 * 800, y: 0, width: 800, height: 600, scale: 1,
                }).collect())
            }
            fn choose(&self, _: &[WaylandMonitor], _: &dyn Fn() -> bool) -> Option<usize> { unreachable!() }
            fn clear(&self) -> bool { unreachable!() }
            fn review(&self, _: u32, _: u32, _: Vec<u8>, _: &dyn Fn() -> bool) -> Option<Vec<u8>> { unreachable!() }
        }
        let count = Arc::new(AtomicUsize::new(1));
        let device = Wayland::new(|_| Ok(true)).with_screen(Screens(count.clone()));
        let read = || {
            let mut view = WaylandView::default();
            view.tree.target_app = Some("private app".into());
            Ok(view)
        };
        assert!(device.read_with(read).unwrap().target_app.is_some());
        for n in [2, 0] {
            count.store(n, Ordering::SeqCst);
            let tree = device.read_with(|| panic!("do not export off-screen controls")).unwrap();
            assert!(tree.target_app.is_none() && tree.elements.is_empty());
            assert!(device.view.lock().unwrap().tree.target_app.is_none());
        }
        count.store(1, Ordering::SeqCst);
        assert!(device.read_with(|| {
            count.store(2, Ordering::SeqCst);
            read()
        }).unwrap().target_app.is_none());
    }

    #[test]
    fn invalid_shortcuts_are_rejected_before_sending_any_modifier() {
        assert!(keysyms("ctrl+unknown").is_err());
        assert!(keysyms("alt+").is_err());
        assert_eq!(keysyms("Ctrl+Shift+a").unwrap(), [0xffe3, 0xffe1, 97]);
        assert_eq!(keysyms("f4").unwrap(), [0xffc1]);
        assert!(symbol('\0').is_err());
    }

    #[test]
    fn the_guard_treats_lite_as_an_obstruction_for_both_devices() {
        let blocked = Wayland::new(|_| Ok(false));
        for keyboard in [false, true] {
            assert_eq!(blocked.guard(keyboard).unwrap_err().to_string(), MINI_IN_THE_WAY);
        }
        assert!(Wayland::new(|_| Ok(true)).guard(false).is_ok());
        let absent = Wayland::new(|_| Err("No keyboard."));
        assert_eq!(absent.guard(true).unwrap_err().to_string(), "No keyboard.");
    }
}
