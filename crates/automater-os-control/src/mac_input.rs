// SPDX-License-Identifier: Apache-2.0
//! Keyboard and mouse input for macOS.
//!
//! A command first becomes a list of [`Event`]s. That part is plain logic without macOS
//! calls, so its tests run on every system. Only `native` talks to macOS.

use automater_std::err::{bail, Result};
use automater_wingsuit_core::{Command, MouseButton};

#[cfg(target_os = "macos")]
pub use native::escape_is_down;
#[cfg(target_os = "macos")]
pub(crate) use native::{
    allowed, dispatch, input_allowed, on_main_thread, on_main_thread_now, release, screen, size,
};

/// What macOS writes on every event while a modifier key is down.
pub(crate) const SHIFT: u64 = 0x02_0000;
pub(crate) const CONTROL: u64 = 0x04_0000;
pub(crate) const OPTION: u64 = 0x08_0000;
pub(crate) const COMMAND: u64 = 0x10_0000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event {
    /// A key goes down or up. `flags` are the modifiers that are down from then on.
    Key { code: u16, down: bool, flags: u64 },
    /// A key press that types this character, whatever the keyboard layout is.
    Text(char),
    /// `flags` are the modifiers held for the mouse.
    Mouse { action: Mouse, at: Point, flags: u64 },
    /// The wheel turns by this many points. Up and left are positive.
    Scroll { dx: i32, dy: i32, flags: u64 },
}

/// A place on the screen in points, the unit macOS counts in.
pub(crate) type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mouse {
    Move,
    /// A move with this button down.
    Drag(MouseButton),
    /// A button goes down or up. `click` is 2 for the second click of a double click.
    Button { button: MouseButton, down: bool, click: u8 },
}

/// Where the pointer is, and how many pixels one point has.
#[derive(Clone, Copy)]
pub(crate) struct Screen {
    pub pointer: Point,
    pub scale: f64,
}

impl Screen {
    pub(crate) fn pointer_pixel(&self) -> (i32, i32) {
        let pixel = |points: f64| (points * self.scale).floor() as i32;
        (pixel(self.pointer.0), pixel(self.pointer.1))
    }
}

/// What Control holds down until it lets go.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Held {
    flags: u64,
    keys: Vec<u16>,
    button: Option<MouseButton>,
}

impl Held {
    /// The events that carry out `command`, and what to say about it afterwards.
    ///
    /// What is held counts for the mouse only. Otherwise `hold cmd` and then `press q` would
    /// quit an app without the question that Control asks before `press cmd+q`.
    pub(crate) fn events(
        &mut self,
        command: &Command,
        screen: &Screen,
        layout: Layout,
    ) -> Result<(Vec<Event>, String)> {
        let flags = self.flags;
        let point = |x: &i32, y: &i32| (f64::from(*x) / screen.scale, f64::from(*y) / screen.scale);
        let mouse = |action, at| Event::Mouse { action, at, flags };
        let turn = |button, down, click, at| mouse(Mouse::Button { button, down, click }, at);
        let travel = self.button.map_or(Mouse::Move, Mouse::Drag);
        Ok(match command {
            Command::Type { text } => (type_text(text), format!("typed {} chars", text.chars().count())),
            Command::Press { chord } => (press(chord, layout)?, format!("pressed {chord}")),
            Command::Move { x, y } => (vec![mouse(travel, point(x, y))], format!("moved to ({x},{y})")),
            Command::Click { x, y, button, count } => {
                let mut events = self.release_button(screen.pointer);
                events.push(mouse(Mouse::Move, point(x, y)));
                let count = (*count).clamp(1, 3);
                for click in 1..=count {
                    events.push(turn(*button, true, click, point(x, y)));
                    events.push(turn(*button, false, click, point(x, y)));
                }
                (events, format!("clicked {button:?} x{count} at ({x},{y})"))
            }
            Command::Drag { x1, y1, x2, y2 } => {
                let (from, to) = (point(x1, y1), point(x2, y2));
                let mut events = self.release_button(screen.pointer);
                events.push(mouse(Mouse::Move, from));
                events.push(turn(MouseButton::Left, true, 1, from));
                for step in 1..=8 {
                    let part = f64::from(step) / 8.0;
                    let at = (from.0 + (to.0 - from.0) * part, from.1 + (to.1 - from.1) * part);
                    events.push(mouse(Mouse::Drag(MouseButton::Left), at));
                }
                events.push(turn(MouseButton::Left, false, 1, to));
                (events, format!("dragged ({x1},{y1}) -> ({x2},{y2})"))
            }
            Command::Scroll { x, y, dx, dy } => {
                let mut events = Vec::new();
                if (*x, *y) != (0, 0) {
                    events.push(mouse(travel, point(x, y)));
                }
                // A command counts down and right as positive.
                let [dx, dy] = [dx, dy].map(|by| -(*by).clamp(-2400, 2400));
                events.push(Event::Scroll { dx, dy, flags });
                (events, format!("scrolled dx={} dy={}", -dx, -dy))
            }
            Command::HoldKey { key } => {
                let (flag, code) = single_key(key, layout)?;
                self.flags |= flag;
                if flag == 0 {
                    self.keys.push(code);
                }
                let flags = if flag == 0 { 0 } else { self.flags };
                (vec![Event::Key { code, down: true, flags }], format!("held {key}"))
            }
            Command::ReleaseKey { key } => {
                let (flag, code) = single_key(key, layout)?;
                self.flags &= !flag;
                self.keys.retain(|&held| held != code);
                let flags = if flag == 0 { 0 } else { self.flags };
                (vec![Event::Key { code, down: false, flags }], format!("released {key}"))
            }
            Command::HoldMouse { button } => {
                let mut events = self.release_button(screen.pointer);
                events.push(turn(*button, true, 1, screen.pointer));
                self.button = Some(*button);
                (events, format!("held mouse {button:?}"))
            }
            Command::ReleaseMouse => (self.release_button(screen.pointer), "released mouse".into()),
            other => bail!("unsupported input command: {other:?}"),
        })
    }

    fn release_button(&mut self, pointer: Point) -> Vec<Event> {
        let flags = self.flags;
        let up = |button| Event::Mouse {
            action: Mouse::Button { button, down: false, click: 1 },
            at: pointer,
            flags,
        };
        self.button.take().map(up).into_iter().collect()
    }

    pub(crate) fn release_all(&mut self, pointer: Point) -> Vec<Event> {
        let mut events = self.release_button(pointer);
        events.extend(self.keys.drain(..).map(|code| Event::Key { code, down: false, flags: 0 }));
        events.extend(modifiers_up(std::mem::take(&mut self.flags)));
        events
    }
}

/// The character a key types with these modifiers, on the keyboard layout in use.
pub(crate) type Layout<'a> = &'a dyn Fn(u16, u64) -> Option<char>;

/// The modifier keys, in the order they go down: their flag and their key code.
const MODIFIERS: [(u64, u16); 4] = [(CONTROL, 59), (OPTION, 58), (SHIFT, 56), (COMMAND, 55)];

fn modifier(name: &str) -> Option<u64> {
    Some(match name {
        "ctrl" | "control" => CONTROL,
        "alt" | "option" => OPTION,
        "shift" => SHIFT,
        "cmd" | "command" | "super" | "win" | "meta" => COMMAND,
        _ => return None,
    })
}

/// The keys that have a name instead of a character.
fn named_key(name: &str) -> Option<u16> {
    Some(match name {
        "enter" | "return" => 36,
        "tab" => 48,
        "space" => 49,
        // A Mac keyboard says "delete" on the key that others call Backspace.
        "backspace" | "bksp" | "delete" => 51,
        "esc" | "escape" => 53,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f3" => 99,
        "f8" => 100,
        "f9" => 101,
        "f11" => 103,
        "f10" => 109,
        "f12" => 111,
        "home" => 115,
        "pageup" | "pgup" => 116,
        "del" => 117,
        "f4" => 118,
        "end" => 119,
        "f2" => 120,
        "pagedown" | "pgdn" => 121,
        "f1" => 122,
        "left" | "arrowleft" => 123,
        "right" | "arrowright" => 124,
        "down" | "arrowdown" => 125,
        "up" | "arrowup" => 126,
        _ => return None,
    })
}

/// macOS marks arrows, F keys and the keys around them, and apps look for that. Taken from
/// the key alone: a new event also copies the mark of the key before it, and then the next
/// letter would be a system shortcut.
fn key_marks(code: u16) -> u64 {
    const FN: u64 = 0x80_0000;
    const NUMBER_PAD: u64 = 0x20_0000;
    match code {
        123..=126 => FN | NUMBER_PAD,
        96..=122 => FN,
        _ => 0,
    }
}

/// The key that types `c` on this keyboard, and Shift when it needs it. Key codes are
/// places on the keyboard: the place of A on a US keyboard is Q on a French one.
fn key_typing(c: char, flags: u64, layout: Layout) -> Option<(u16, u64)> {
    let typed_with = |held| (0..=50).find(|&code| layout(code, held) == Some(c)).map(|code| (code, held & SHIFT));
    // Some keyboards have other letters while Command is down. There a key found with Shift
    // could be the shortcut of another letter.
    let same_letter = |&(code, _): &(u16, u64)| flags & COMMAND == 0 || layout(code, 0) == layout(code, COMMAND);
    // Keyboards for other alphabets type Latin letters only while Command is down.
    typed_with(flags & COMMAND).or_else(|| typed_with(COMMAND)).or_else(|| typed_with(SHIFT).filter(same_letter))
}

/// The events of a shortcut such as `cmd+shift+t`: modifiers down, key down and up,
/// modifiers up again.
pub(crate) fn press(chord: &str, layout: Layout) -> Result<Vec<Event>> {
    let Some((flags, key)) = parse_chord(chord, layout) else {
        bail!("unrecognized key chord: {chord}");
    };
    let mut events = Vec::new();
    let mut held = 0;
    for (flag, code) in MODIFIERS {
        if flags & flag != 0 {
            held |= flag;
            events.push(Event::Key { code, down: true, flags: held });
        }
    }
    if let Some(code) = key {
        events.push(Event::Key { code, down: true, flags: held });
        events.push(Event::Key { code, down: false, flags: held });
    }
    events.extend(modifiers_up(held));
    Ok(events)
}

fn modifiers_up(mut held: u64) -> Vec<Event> {
    let mut events = Vec::new();
    for (flag, code) in MODIFIERS.into_iter().rev() {
        if held & flag != 0 {
            held &= !flag;
            events.push(Event::Key { code, down: false, flags: held });
        }
    }
    events
}

/// One modifier or one key, for holding it: its flag, or 0, and its key code.
fn single_key(name: &str, layout: Layout) -> Result<(u64, u16)> {
    let key = match parse_chord(name, layout) {
        Some((0, Some(code))) => Some((0, code)),
        Some((flags, None)) => MODIFIERS.into_iter().find(|(flag, _)| *flag == flags),
        _ => None,
    };
    match key {
        Some(key) => Ok(key),
        None => bail!("unrecognized key: {name}"),
    }
}

/// The events that type `text`. Line breaks and tabs are the real keys.
pub(crate) fn type_text(text: &str) -> Vec<Event> {
    let mut events = Vec::new();
    for c in text.replace("\r\n", "\n").chars() {
        let key = match c {
            '\r' | '\n' => named_key("enter"),
            '\t' => named_key("tab"),
            _ => None,
        };
        match key {
            Some(code) => events.extend([true, false].map(|down| Event::Key { code, down, flags: 0 })),
            None => events.push(Event::Text(c)),
        }
    }
    events
}

/// The parts in which events go out. Control can be stopped between two of them, so none ends
/// with a key or a button down that the next one lets go. The wheel turns where the pointer
/// is: a move before it is a part of its own.
fn parts(events: &[Event]) -> impl Iterator<Item = &[Event]> {
    events.chunk_by(|_, next| !matches!(next, Event::Scroll { .. } | Event::Text(_)))
}

/// Whether these events go to the app that has the keyboard, and not to a place.
fn needs_keyboard(events: &[Event]) -> bool {
    events.iter().any(|event| matches!(event, Event::Text(_) | Event::Key { down: true, .. }))
}

/// The modifiers of a shortcut and its key. `None` when any part of it is unknown.
fn parse_chord(chord: &str, layout: Layout) -> Option<(u64, Option<u16>)> {
    let chord = chord.to_lowercase();
    let mut flags = 0;
    let mut key = None;
    for name in chord.split('+').map(str::trim) {
        match modifier(name) {
            Some(flag) => flags |= flag,
            None if key.is_none() => key = Some(name),
            None => return None,
        }
    }
    let Some(name) = key else { return Some((flags, None)) };
    if let Some(code) = named_key(name) {
        return Some((flags, Some(code)));
    }
    let mut characters = name.chars();
    let c = match (name, characters.next(), characters.next()) {
        ("plus", ..) => '+',
        ("minus", ..) => '-',
        (_, Some(c), None) => c,
        _ => return None,
    };
    let (code, shift) = key_typing(c, flags, layout)?;
    Some((flags | shift, Some(code)))
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use crate::{picked_app::Way, platforms::MAC_INPUT_NOT_ALLOWED};
    use automater_std::err::Context;
    use automater_wingsuit_core::Command;
    use core_foundation::{
        base::{CFRelease, CFTypeRef, TCFType},
        boolean::CFBoolean,
        data::{CFDataGetBytePtr, CFDataRef},
        dictionary::{CFDictionary, CFDictionaryRef},
        string::{CFString, CFStringRef},
    };
    use core_graphics::{
        display::CGDisplay,
        event::{
            CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
        },
        event_source::{CGEventSource, CGEventSourceStateID},
        geometry::CGPoint,
    };
    use std::{
        cell::OnceCell,
        ffi::c_void,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
            mpsc, Mutex, MutexGuard, PoisonError,
        },
        time::Duration,
    };

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: CFStringRef;
        fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        static kTISPropertyUnicodeKeyLayoutData: CFStringRef;
        fn TISCopyCurrentKeyboardLayoutInputSource() -> CFTypeRef;
        fn TISGetInputSourceProperty(source: CFTypeRef, key: CFStringRef) -> CFTypeRef;
        fn LMGetKbdType() -> u8;
        #[allow(clippy::too_many_arguments)]
        fn UCKeyTranslate(
            layout: *const u8,
            key: u16,
            action: u16,
            modifiers: u32,
            keyboard: u32,
            options: u32,
            dead_keys: *mut u32,
            capacity: usize,
            length: *mut usize,
            typed: *mut u16,
        ) -> i32;
    }

    extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
        fn dispatch_sync_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
        fn pthread_main_np() -> i32;
    }

    static HELD: Mutex<Held> = Mutex::new(Held { flags: 0, keys: Vec::new(), button: None });

    /// How often Control was stopped. A step that is on its way ends early when that changes.
    static STOPS: AtomicUsize = AtomicUsize::new(0);

    fn held() -> MutexGuard<'static, Held> {
        HELD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `way` is the one past the windows of this very app, if there is one.
    pub(crate) fn dispatch(command: &Command, way: Option<&mut Way>) -> Result<String> {
        let stops = STOPS.load(SeqCst);
        let go_on = || {
            if STOPS.load(SeqCst) != stops {
                bail!("Control was stopped before this step was finished.");
            }
            Ok(())
        };
        allowed()?;
        // Not locked while macOS is asked for something: a stop must not wait for that.
        let mut next = held().clone();
        // Read only when a command names a character. Enter, Escape or an arrow do not need it.
        let keys = OnceCell::new();
        let events = next.events(command, &screen()?, &|code, flags| {
            let keys: &Keys = keys.get_or_init(keyboard_layout).as_ref().ok()?;
            keys.get(&flags)?.get(usize::from(code)).copied().flatten()
        });
        if let Some(Err(unknown_layout)) = keys.into_inner() {
            return Err(unknown_layout);
        }
        let (events, done) = events?;
        let press = events.iter().find_map(|event| match event {
            Event::Mouse { action: Mouse::Button { down: true, .. }, at, .. } => Some(*at),
            _ => None,
        });
        if let Some(at) = press {
            crate::mac_tree::bring_forward(at, way.is_some())?;
        }
        let types = needs_keyboard(&events);
        if types {
            crate::mac_tree::hand_over_keyboard()?;
        }
        let go = || {
            // Locked only now: a stop on the main thread may wait for it.
            let mut held = held();
            // A stop until now has let go of what `next` still takes for held.
            go_on()?;
            for part in parts(&events) {
                go_on()?;
                if types && crate::mac_tree::has_keyboard() {
                    bail!("This app took the keyboard back, so only a part of the text was typed.");
                }
                send(part)?;
            }
            *held = next.clone();
            Ok(())
        };
        match way {
            Some(way) => way.once_free(go)?,
            None => go()?,
        }
        Ok(done)
    }

    /// Ends the step that is on its way and lets go of every key and button that Control
    /// holds down.
    pub(crate) fn release() -> Result<()> {
        STOPS.fetch_add(1, SeqCst);
        let mut held = held();
        if *held == Held::default() {
            return Ok(());
        }
        let mut next = held.clone();
        send(&next.release_all(pointer()?))?;
        *held = next;
        Ok(())
    }

    fn pointer() -> Result<Point> {
        let event = CGEvent::new(source()?).ok().context("macOS did not tell where the pointer is")?;
        Ok((event.location().x, event.location().y))
    }

    pub(crate) fn screen() -> Result<Screen> {
        let mode = CGDisplay::main().display_mode().context("macOS did not tell the size of the screen")?;
        Ok(Screen { pointer: pointer()?, scale: mode.pixel_width() as f64 / mode.width() as f64 })
    }

    /// The pixels of the main screen, across and down.
    pub(crate) fn size() -> Result<(u32, u32)> {
        let mode = CGDisplay::main().display_mode().context("macOS did not tell the size of the screen")?;
        Ok((mode.pixel_width() as u32, mode.pixel_height() as u32))
    }

    /// macOS drops input from an app without this permission and reports nothing.
    pub(crate) fn allowed() -> Result<()> {
        if !input_allowed() {
            bail!("{MAC_INPUT_NOT_ALLOWED}");
        }
        Ok(())
    }

    /// At the first step macOS shows its own question if it has to, and lists the app under
    /// Accessibility. It has a smaller permission for input alone, but a button is found by its
    /// name, and an app comes to the front, only with this one.
    pub(crate) fn input_allowed() -> bool {
        static ASKED: AtomicBool = AtomicBool::new(false);
        // SAFETY: a constant text of macOS, and a list of options that lives until the answer.
        unsafe {
            let ask = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
            let now = CFBoolean::from(!ASKED.swap(true, SeqCst));
            let options = CFDictionary::from_CFType_pairs(&[(ask, now)]);
            AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) != 0
        }
    }

    /// Is Escape down right now, whatever app is in front? This needs no permission.
    pub fn escape_is_down() -> bool {
        // SAFETY: a question without side effects. 1 stands for the keyboard, 53 for Escape.
        unsafe { CGEventSourceKeyState(1, 53) }
    }

    fn source() -> Result<CGEventSource> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok().context("macOS gave no source for input")
    }

    fn send(events: &[Event]) -> Result<()> {
        let source = source()?;
        // Built before the first one goes out, so that a failure leaves nothing held down.
        let mut ready = Vec::new();
        for event in events {
            match *event {
                Event::Key { code, down, flags } => ready.push(key_event(&source, code, down, flags)?),
                Event::Text(c) => {
                    for down in [true, false] {
                        let event = key_event(&source, 0, down, 0)?;
                        event.set_string(c.encode_utf8(&mut [0; 4]));
                        ready.push(event);
                    }
                }
                Event::Mouse { action, at, flags } => ready.push(mouse_event(&source, action, at, flags)?),
                Event::Scroll { dx, dy, flags } => {
                    let event = CGEvent::new_scroll_event(source.clone(), ScrollEventUnit::PIXEL, 2, dy, dx, 0);
                    let event = event.ok().context("macOS could not create a wheel event")?;
                    event.set_flags(CGEventFlags::from_bits_retain(flags));
                    ready.push(event);
                }
            }
        }
        for event in ready {
            event.post(CGEventTapLocation::HID);
            // The app in front has to keep up, a drag most of all.
            let typing = matches!(event.get_type(), CGEventType::KeyDown | CGEventType::KeyUp);
            std::thread::sleep(Duration::from_millis(if typing { 2 } else { 8 }));
        }
        Ok(())
    }

    fn key_event(source: &CGEventSource, code: u16, down: bool, flags: u64) -> Result<CGEvent> {
        let event = CGEvent::new_keyboard_event(source.clone(), code, down).ok();
        let event = event.context("macOS could not create a key event")?;
        event.set_flags(CGEventFlags::from_bits_retain(flags | key_marks(code)));
        Ok(event)
    }

    fn mouse_event(source: &CGEventSource, action: Mouse, (x, y): Point, flags: u64) -> Result<CGEvent> {
        use MouseButton::{Left, Middle, Right};
        let (kind, button) = match action {
            Mouse::Move => (CGEventType::MouseMoved, Left),
            Mouse::Drag(Left) => (CGEventType::LeftMouseDragged, Left),
            Mouse::Drag(Right) => (CGEventType::RightMouseDragged, Right),
            Mouse::Drag(Middle) => (CGEventType::OtherMouseDragged, Middle),
            Mouse::Button { button: Left, down: true, .. } => (CGEventType::LeftMouseDown, Left),
            Mouse::Button { button: Left, down: false, .. } => (CGEventType::LeftMouseUp, Left),
            Mouse::Button { button: Right, down: true, .. } => (CGEventType::RightMouseDown, Right),
            Mouse::Button { button: Right, down: false, .. } => (CGEventType::RightMouseUp, Right),
            Mouse::Button { button: Middle, down: true, .. } => (CGEventType::OtherMouseDown, Middle),
            Mouse::Button { button: Middle, down: false, .. } => (CGEventType::OtherMouseUp, Middle),
        };
        let button = match button {
            Left => CGMouseButton::Left,
            Right => CGMouseButton::Right,
            Middle => CGMouseButton::Center,
        };
        let event = CGEvent::new_mouse_event(source.clone(), kind, CGPoint::new(x, y), button).ok();
        let event = event.context("macOS could not create a mouse event")?;
        event.set_flags(CGEventFlags::from_bits_retain(flags));
        if let Mouse::Button { click, .. } = action {
            event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click.into());
        }
        Ok(event)
    }

    /// Does this work a moment later, or at once if this is the main thread. What it is given has
    /// to be a pointer that it can use there.
    pub(crate) fn on_main_thread(given: *mut c_void, work: extern "C" fn(*mut c_void)) {
        // SAFETY: the queue of the main thread is always there.
        unsafe {
            if pthread_main_np() != 0 {
                work(given);
            } else {
                dispatch_async_f(std::ptr::addr_of!(_dispatch_main_q), given, work);
            }
        }
    }

    /// The same, and waits for its end. The caller must hold no lock that the main thread may
    /// wait for.
    pub(crate) fn on_main_thread_now<W: FnMut() + Send>(mut work: W) {
        extern "C" fn run<W: FnMut()>(work: *mut c_void) {
            // SAFETY: the work below, which stays there until this has ended.
            unsafe { (*work.cast::<W>())() }
        }
        // SAFETY: the queue of the main thread is always there.
        unsafe {
            if pthread_main_np() != 0 {
                return work();
            }
            dispatch_sync_f(std::ptr::addr_of!(_dispatch_main_q), std::ptr::addr_of_mut!(work).cast(), run::<W>);
        }
    }

    type Keys = std::collections::BTreeMap<u64, Vec<Option<char>>>;

    /// What every key types on the layout in use: alone, with Command and with Shift.
    /// macOS answers this on the main thread only.
    fn keyboard_layout() -> Result<Keys> {
        extern "C" fn answer(reply: *mut c_void) {
            // SAFETY: the box handed over below; macOS runs this exactly once.
            let reply = unsafe { Box::from_raw(reply.cast::<mpsc::Sender<Option<Keys>>>()) };
            let _ = reply.send(read_layout());
        }
        let (reply, keys) = mpsc::channel::<Option<Keys>>();
        // `answer` takes the box back. When it comes too late, its reply goes nowhere.
        on_main_thread(Box::into_raw(Box::new(reply)).cast(), answer);
        let keys = keys.recv_timeout(Duration::from_secs(2)).ok().flatten();
        keys.context("macOS did not tell which keyboard layout is in use")
    }

    fn read_layout() -> Option<Keys> {
        // SAFETY: called on the main thread. `data` belongs to `source`, which is released
        // only after the last key was read; the buffers are as long as stated.
        unsafe {
            let source = TISCopyCurrentKeyboardLayoutInputSource();
            if source.is_null() {
                return None;
            }
            let data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) as CFDataRef;
            let keys = (!data.is_null()).then(|| {
                let layout = CFDataGetBytePtr(data);
                // UCKeyTranslate counts Command as 1 and Shift as 2.
                [(0, 0), (COMMAND, 1), (SHIFT, 2)]
                    .into_iter()
                    .map(|(flags, modifiers)| {
                        let typed = |code| {
                            let (mut dead, mut length, mut typed) = (0, 0, [0u16; 4]);
                            let status = UCKeyTranslate(
                                layout, code, 0, modifiers, LMGetKbdType().into(), 1, &mut dead,
                                typed.len(), &mut length, typed.as_mut_ptr(),
                            );
                            (status == 0 && length == 1).then(|| char::from_u32(typed[0].into())).flatten()
                        };
                        (flags, (0..=50).map(typed).collect())
                    })
                    .collect()
            });
            CFRelease(source);
            keys
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the keys 0 to 50 type on a US keyboard, without and with Shift.
    const US: [&str; 2] = [
        "asdfhgzxcv\u{a7}bqweryt123465=97-80]ou[ip\rlj'k;\\,/nm.\t `",
        "ASDFHGZXCV\u{b1}BQWERYT!@#$^%+(&_*)}OU{IP\rLJ\"K:|<?NM>\t ~",
    ];

    fn us(code: u16, flags: u64) -> Option<char> {
        // Like the real layout: with Command down, Shift does not change the character.
        let shifted = flags & SHIFT != 0 && flags & COMMAND == 0;
        US[shifted as usize].chars().nth(code.into())
    }

    fn key(code: u16, down: bool, flags: u64) -> Event {
        Event::Key { code, down, flags }
    }

    #[test]
    fn a_shortcut_is_the_real_key_with_its_modifiers_held() {
        assert_eq!(
            press("cmd+w", &us).unwrap(),
            [key(55, true, COMMAND), key(13, true, COMMAND), key(13, false, COMMAND), key(55, false, 0)]
        );
        assert_eq!(press("enter", &us).unwrap(), [key(36, true, 0), key(36, false, 0)]);
    }

    #[test]
    fn arrows_and_function_keys_are_marked_and_letters_never() {
        // What macOS 26 writes on its own key events. A letter with the first mark is a
        // system shortcut: fn and A opens the Dock instead of typing an A.
        for (code, marks) in [
            (0, 0),
            (36, 0),
            (51, 0),
            (53, 0),
            (55, 0),
            (96, 0x80_0000),
            (115, 0x80_0000),
            (117, 0x80_0000),
            (119, 0x80_0000),
            (122, 0x80_0000),
            (123, 0xA0_0000),
            (126, 0xA0_0000),
        ] {
            assert_eq!(key_marks(code), marks, "key {code}");
        }
    }

    #[test]
    fn a_shortcut_means_the_same_in_every_spelling() {
        let same = press("cmd+shift+t", &us).unwrap();
        for spelling in ["Command+Shift+T", "shift + super + t", "win+shift+t", "meta+shift+shift+t"] {
            assert_eq!(press(spelling, &us).unwrap(), same, "{spelling}");
        }
        assert_eq!(press("control+option+esc", &us).unwrap(), press("ctrl+alt+escape", &us).unwrap());
    }

    #[test]
    fn every_shortcut_mini_sends_by_itself_on_a_mac_is_known() {
        use automater_wingsuit_core::{Command, HostPlatform, InstantContext, InstantEngine, InstantMatch};
        let context = InstantContext {
            platform: HostPlatform::Macos,
            frontmost_app: Some("Safari".into()),
            ..InstantContext::default()
        };
        for order in [
            "next tab", "previous tab", "zoom in", "zoom out", "undo", "copy", "paste", "cut", "select all",
            "save", "minimize", "maximize", "switch window", "enter", "escape", "backspace", "find", "new tab",
            "close tab", "reopen tab", "address bar", "reload", "back", "forward", "press space", "press f12",
            "press del", "press delete", "press cmd+,", "press cmd+plus", "press cmd+minus", "press arrowleft",
            "press right", "press up", "press down", "press home", "press end", "press pgup", "press pagedown",
        ] {
            let Some(InstantMatch::Commands(commands)) = InstantEngine::default().try_match(order, &context) else {
                panic!("{order} is no instant command");
            };
            let [Command::Press { chord }] = &commands[..] else { panic!("{order}: {commands:?}") };
            assert!(press(chord, &us).is_ok(), "{order} sends {chord}");
        }
    }

    #[test]
    fn a_shortcut_with_an_unknown_key_is_refused_whole() {
        for chord in ["", "cmd+", "cmd+printscreen", "cmd+f99", "hello", "cmd+w+q", "cmd+k cmd+s", "ctrl+\u{e9}"] {
            let error = press(chord, &us).expect_err(chord).to_string();
            assert_eq!(error, format!("unrecognized key chord: {chord}"));
        }
    }

    #[test]
    fn the_key_is_the_one_that_types_the_letter_on_this_keyboard() {
        // On a French keyboard the key in the place of A types Q, and Cmd+Q quits the app.
        let french = |code, _| match code { 0 => Some('q'), 6 => Some('w'), 12 => Some('a'), 13 => Some('z'), _ => None };
        assert!(press("cmd+a", &french).unwrap().contains(&key(12, true, COMMAND)));
        assert!(press("cmd+z", &french).unwrap().contains(&key(13, true, COMMAND)));

        // A Russian keyboard types Latin letters only while Command is down.
        let russian = |code, flags| match (code, flags & COMMAND != 0) {
            (13, true) => Some('w'),
            (13, false) => Some('\u{446}'),
            _ => None,
        };
        assert!(press("cmd+w", &russian).unwrap().contains(&key(13, true, COMMAND)));
        assert!(press("ctrl+w", &russian).unwrap().contains(&key(13, true, CONTROL)));
    }

    #[test]
    fn a_character_that_needs_shift_brings_it_along() {
        assert_eq!(press("cmd+plus", &us).unwrap(), press("cmd+shift+=", &us).unwrap());
        assert_eq!(press("cmd+?", &us).unwrap(), press("cmd+shift+/", &us).unwrap());
    }

    #[test]
    fn a_shortcut_never_turns_into_another_one() {
        // On "Dvorak - QWERTY ⌘" one key types ' and ", but with Command down it is Q.
        // Shift with it would log the person out, and nobody asked before.
        let dvorak = |code, flags| match (code, flags) {
            (12, COMMAND) => Some('q'),
            (12, SHIFT) => Some('"'),
            (12, _) => Some('\''),
            (19, SHIFT) => Some('@'),
            (19, _) => Some('2'),
            _ => None,
        };
        assert!(press("cmd+\"", &dvorak).is_err());
        assert!(press("cmd+q", &dvorak).unwrap().contains(&key(12, true, COMMAND)));
        assert!(press("cmd+@", &dvorak).unwrap().contains(&key(19, true, COMMAND | SHIFT)));
        assert!(press("alt+\"", &dvorak).unwrap().contains(&key(12, true, OPTION | SHIFT)));
    }

    #[test]
    fn text_is_typed_as_characters_and_line_breaks_as_the_return_key() {
        let tap = |code| [key(code, true, 0), key(code, false, 0)];
        assert_eq!(type_text("Q\u{e9}\u{1f600}+"), ['Q', '\u{e9}', '\u{1f600}', '+'].map(Event::Text));
        assert_eq!(type_text("\n"), tap(36));
        assert_eq!(type_text("\r\n"), tap(36));
        assert_eq!(type_text("\r"), tap(36));
        assert_eq!(type_text("\t"), tap(48));
    }

    #[test]
    fn only_what_is_typed_needs_the_keyboard() {
        let typed = |command| needs_keyboard(&run(&mut Held::default(), command));
        assert!(typed(Command::Type { text: "a".into() }));
        assert!(typed(Command::Press { chord: "cmd+a".into() }));
        assert!(typed(Command::HoldKey { key: "shift".into() }));
        // Letting go must not take the keyboard away from someone.
        assert!(!typed(Command::ReleaseKey { key: "shift".into() }));
        assert!(!typed(Command::Click { x: 8, y: 8, button: MouseButton::Left, count: 1 }));
        assert!(!typed(Command::Scroll { x: 8, y: 8, dx: 0, dy: 90 }));
    }

    #[test]
    fn a_text_can_be_stopped_after_every_letter_and_a_click_never_halfway() {
        let sizes = |events: &[Event]| parts(events).map(<[Event]>::len).collect::<Vec<_>>();
        assert_eq!(sizes(&type_text("ab\nc")), [1, 3, 1]);
        assert_eq!(sizes(&press("cmd+shift+t", &us).unwrap()), [6]);
        let click = Command::Click { x: 8, y: 8, button: MouseButton::Left, count: 2 };
        assert_eq!(sizes(&run(&mut Held::default(), click)), [5]);
        // The wheel turns where the pointer is, so the move has to be out before.
        assert_eq!(sizes(&run(&mut Held::default(), Command::Scroll { x: 8, y: 8, dx: 0, dy: 90 })), [1, 1]);
    }

    const SCREEN: Screen = Screen { pointer: (50.0, 60.0), scale: 1.0 };

    fn run(held: &mut Held, command: Command) -> Vec<Event> {
        held.events(&command, &SCREEN, &us).unwrap().0
    }

    fn mouse(action: Mouse, at: Point, flags: u64) -> Event {
        Event::Mouse { action, at, flags }
    }

    fn button(button: MouseButton, down: bool, click: u8) -> Mouse {
        Mouse::Button { button, down, click }
    }

    #[test]
    fn a_click_moves_there_and_presses_the_button_as_often_as_asked() {
        // Commands count pixels, macOS counts points: half as many on a Retina screen.
        let retina = Screen { scale: 2.0, ..SCREEN };
        let click = |count| Command::Click { x: 600, y: 401, button: MouseButton::Right, count };
        let at = (300.0, 200.5);
        let events = Held::default().events(&click(2), &retina, &us).unwrap().0;
        assert_eq!(
            events,
            [
                mouse(Mouse::Move, at, 0),
                mouse(button(MouseButton::Right, true, 1), at, 0),
                mouse(button(MouseButton::Right, false, 1), at, 0),
                mouse(button(MouseButton::Right, true, 2), at, 0),
                mouse(button(MouseButton::Right, false, 2), at, 0),
            ]
        );
        for (count, clicks) in [(0, 1), (1, 1), (3, 3), (200, 3)] {
            let (events, done) = Held::default().events(&click(count), &retina, &us).unwrap();
            assert_eq!(events.len(), 1 + 2 * clicks, "count {count}");
            assert_eq!(done, format!("clicked Right x{clicks} at (600,401)"));
        }
    }

    #[test]
    fn the_pointer_is_told_in_the_pixels_that_commands_use() {
        for (pointer, scale, pixel) in [
            ((991.9, 243.3), 1.0, (991, 243)),
            ((1439.99, 899.99), 2.0, (2879, 1799)),
            // On a second display, left of the main one.
            ((-0.5, 10.0), 2.0, (-1, 20)),
        ] {
            assert_eq!(Screen { pointer, scale }.pointer_pixel(), pixel);
        }
    }

    #[test]
    fn a_drag_keeps_the_left_button_down_from_start_to_end() {
        let events = run(&mut Held::default(), Command::Drag { x1: 80, y1: 10, x2: 0, y2: 90 });
        let (from, to) = ((80.0, 10.0), (0.0, 90.0));
        assert_eq!(events[0], mouse(Mouse::Move, from, 0));
        assert_eq!(events[1], mouse(button(MouseButton::Left, true, 1), from, 0));
        assert_eq!(events[2], mouse(Mouse::Drag(MouseButton::Left), (70.0, 20.0), 0));
        assert_eq!(events[events.len() - 2], mouse(Mouse::Drag(MouseButton::Left), to, 0));
        assert_eq!(events[events.len() - 1], mouse(button(MouseButton::Left, false, 1), to, 0));
        assert!(events[2..events.len() - 1]
            .iter()
            .all(|e| matches!(e, Event::Mouse { action: Mouse::Drag(MouseButton::Left), .. })));
    }

    #[test]
    fn scrolling_goes_to_the_named_place_or_stays_at_the_pointer() {
        // A command counts down and right as positive, macOS up and left.
        let scroll = |x, y, dx, dy| run(&mut Held::default(), Command::Scroll { x, y, dx, dy });
        assert_eq!(
            scroll(7, 9, 40, 600),
            [mouse(Mouse::Move, (7.0, 9.0), 0), Event::Scroll { dx: -40, dy: -600, flags: 0 }]
        );
        assert_eq!(scroll(0, 0, 0, -120), [Event::Scroll { dx: 0, dy: 120, flags: 0 }]);
        assert_eq!(scroll(0, 0, i32::MIN, i32::MAX), [Event::Scroll { dx: 2400, dy: -2400, flags: 0 }]);
    }

    #[test]
    fn a_held_key_counts_for_the_mouse_and_never_for_other_keys() {
        let mut held = Held::default();
        let hold = |key: &str| Command::HoldKey { key: key.into() };
        assert_eq!(run(&mut held, hold("cmd")), [key(55, true, COMMAND)]);
        assert_eq!(run(&mut held, hold("shift")), [key(56, true, COMMAND | SHIFT)]);
        assert_eq!(
            run(&mut held, Command::Move { x: 1, y: 2 }),
            [mouse(Mouse::Move, (1.0, 2.0), COMMAND | SHIFT)]
        );
        // Otherwise "hold cmd" and then "press q" would quit an app without a question.
        assert_eq!(run(&mut held, Command::Press { chord: "q".into() }), [key(12, true, 0), key(12, false, 0)]);
        assert_eq!(run(&mut held, hold("q")), [key(12, true, 0)]);
        assert_eq!(run(&mut held, Command::Type { text: "q".into() }), [Event::Text('q')]);
        assert_eq!(run(&mut held, Command::ReleaseKey { key: "cmd".into() }), [key(55, false, SHIFT)]);
        assert_eq!(run(&mut held, Command::ReleaseKey { key: "q".into() }), [key(12, false, 0)]);
        assert_eq!(
            run(&mut held, Command::Scroll { x: 0, y: 0, dx: 0, dy: 1 }),
            [Event::Scroll { dx: 0, dy: -1, flags: SHIFT }]
        );
    }

    #[test]
    fn only_one_real_key_can_be_held_at_a_time() {
        for name in ["cmd+q", "shift+cmd", "?", "hyper", ""] {
            let mut held = Held::default();
            for command in [Command::HoldKey { key: name.into() }, Command::ReleaseKey { key: name.into() }] {
                assert!(held.events(&command, &SCREEN, &us).is_err(), "{command:?}");
            }
            assert_eq!(held, Held::default(), "{name:?} is held although it was refused");
        }
    }

    #[test]
    fn a_move_drags_while_the_mouse_button_is_held() {
        let mut held = Held::default();
        let at = SCREEN.pointer;
        let hold = |button| Command::HoldMouse { button };
        assert_eq!(run(&mut held, hold(MouseButton::Left)), [mouse(button(MouseButton::Left, true, 1), at, 0)]);
        assert_eq!(
            run(&mut held, Command::Move { x: 5, y: 5 }),
            [mouse(Mouse::Drag(MouseButton::Left), (5.0, 5.0), 0)]
        );
        // One button at a time: the next one, a click or a drag lets go of the first.
        let left_up = mouse(button(MouseButton::Left, false, 1), at, 0);
        assert_eq!(
            run(&mut held, hold(MouseButton::Middle)),
            [left_up, mouse(button(MouseButton::Middle, true, 1), at, 0)]
        );
        let middle_up = mouse(button(MouseButton::Middle, false, 1), at, 0);
        assert_eq!(run(&mut held, Command::ReleaseMouse), [middle_up]);
        assert_eq!(run(&mut held, Command::ReleaseMouse), []);
        for command in [
            Command::Click { x: 1, y: 1, button: MouseButton::Left, count: 1 },
            Command::Drag { x1: 1, y1: 1, x2: 2, y2: 2 },
        ] {
            run(&mut held, hold(MouseButton::Left));
            assert_eq!(run(&mut held, command)[0], left_up);
            assert_eq!(held, Held::default());
        }
    }

    #[test]
    fn letting_go_releases_all_that_is_held_and_nothing_else() {
        let mut held = Held::default();
        assert_eq!(held.release_all((1.0, 1.0)), []);
        for name in ["shift", "a", "alt"] {
            run(&mut held, Command::HoldKey { key: name.into() });
        }
        run(&mut held, Command::HoldMouse { button: MouseButton::Left });
        assert_eq!(
            held.release_all((1.0, 1.0)),
            [
                mouse(button(MouseButton::Left, false, 1), (1.0, 1.0), OPTION | SHIFT),
                key(0, false, 0),
                key(56, false, OPTION),
                key(58, false, 0),
            ]
        );
        assert_eq!(held, Held::default());
    }

    #[test]
    fn what_was_done_is_told_without_the_typed_text() {
        let told = |command| Held::default().events(&command, &SCREEN, &us).unwrap().1;
        assert_eq!(told(Command::Type { text: "geheim".into() }), "typed 6 chars");
        assert_eq!(told(Command::Press { chord: "cmd+t".into() }), "pressed cmd+t");
        assert_eq!(told(Command::Move { x: 3, y: 4 }), "moved to (3,4)");
        assert!(Held::default().events(&Command::Wait { ms: 1 }, &SCREEN, &us).is_err());
    }
}
