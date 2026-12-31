// SPDX-License-Identifier: Apache-2.0
//! Which keys and buttons really go down and up on Linux and Windows.
//!
//! These tests press, click and type, so they run on a test machine only. On Linux a virtual
//! screen will do:
//! `xvfb-run cargo test -p automater-os-control --test input -- --ignored --test-threads=1`
#![cfg(any(windows, target_os = "linux"))]

use automater_os_control::{LocalDesktopTarget, NativePlatformDriver};
use automater_std::runtime::block_on;
use automater_wingsuit_core::{
    ActionResult, Command, ExecutionMode, MouseButton, VerifiedCommand, WingsuitSeatArbiter, WingsuitTarget,
};
use std::{sync::Arc, time::Duration};
use watch::Watch;

/// A key or a button, by the number the system has for it, and whether it went down.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Turn {
    Key(u32, bool),
    Button(u32, bool),
}

impl Turn {
    fn up(self) -> Self {
        match self {
            Self::Key(key, _) => Self::Key(key, false),
            Self::Button(button, _) => Self::Button(button, false),
        }
    }
}

/// Sees all input that a program sends, on a screen of its own.
#[cfg(target_os = "linux")]
mod watch {
    use super::Turn;
    use automater_os_control::x11::{
        atom, event_mask, AutoRepeatMode, InputFocus, WindowAttrs, WindowClass, X11Connection,
        X11Event, CURRENT_TIME,
    };
    use std::cell::Cell;

    /// Also where a button turned last.
    pub struct Watch(X11Connection, Cell<(i32, i32)>);

    impl Watch {
        /// A window over the whole screen, with the keyboard. It is also the only one in the
        /// list that a window manager would keep.
        pub fn new() -> Self {
            let screen = X11Connection::connect().expect("a test screen");
            let root = screen.root_window();
            let (width, height) = screen.screen_size();
            let input = event_mask::KEY_PRESS
                | event_mask::KEY_RELEASE
                | event_mask::BUTTON_PRESS
                | event_mask::BUTTON_RELEASE;
            let look = WindowAttrs::new().override_redirect(true).event_mask(input);
            let window = screen
                .create_window(root, 0, 0, width, height, WindowClass::InputOnly, &look)
                .unwrap();
            // The input-only window belongs to this test. Without its PID a look
            // mistakes it for another app that cannot report its buttons.
            let pid = screen.intern_atom("_NET_WM_PID", false).unwrap();
            screen
                .change_property_u32(window, pid, atom::CARDINAL, &[std::process::id()])
                .unwrap();
            screen.map_window(window).unwrap();
            screen.set_input_focus(InputFocus::Parent, window, CURRENT_TIME).unwrap();
            // A key that stays down would type again and again.
            screen.change_keyboard_auto_repeat(AutoRepeatMode::Off).unwrap();
            let watch = Self(screen, Cell::default());
            watch.list(&[window]);
            watch
        }

        /// The windows that a window manager would list.
        fn list(&self, windows: &[u32]) {
            let root = self.0.root_window();
            let list = self.0.intern_atom("_NET_CLIENT_LIST", false).unwrap();
            self.0.change_property_u32(root, list, atom::WINDOW, windows).unwrap();
        }

        /// From now on a small window at this place is the only one in that list.
        pub fn list_only(&self, x: i16, y: i16) {
            let root = self.0.root_window();
            let look = WindowAttrs::new().override_redirect(true);
            let window = self
                .0
                .create_window(root, x, y, 10, 10, WindowClass::InputOnly, &look)
                .unwrap();
            self.list(&[window]);
        }

        pub fn place(&self) -> (i32, i32) {
            self.1.get()
        }

        pub fn now(&self) -> Vec<Turn> {
            self.0.get_input_focus().unwrap();
            let events = std::iter::from_fn(|| self.0.poll_for_event().unwrap());
            let turn = |event| match event {
                X11Event::ButtonPress(button) if button.detail < 4 => {
                    self.1.set((button.root_x.into(), button.root_y.into()));
                    Some(Turn::Button(button.detail.into(), true))
                }
                X11Event::ButtonRelease(button) if button.detail < 4 => {
                    self.1.set((button.root_x.into(), button.root_y.into()));
                    Some(Turn::Button(button.detail.into(), false))
                }
                X11Event::KeyPress(key) => Some(Turn::Key(key.detail.into(), true)),
                X11Event::KeyRelease(key) => Some(Turn::Key(key.detail.into(), false)),
                X11Event::ButtonPress(button) => Some(Turn::Button(button.detail.into(), true)),
                X11Event::ButtonRelease(button) => Some(Turn::Button(button.detail.into(), false)),
                _ => None,
            };
            events.filter_map(turn).collect()
        }
    }
}

/// Sees all input that a program sends, and keeps it from the other windows.
#[cfg(windows)]
mod watch {
    use super::Turn;
    use std::sync::{mpsc, Mutex};
    use windows::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::*,
    };

    static SEEN: Mutex<Vec<Turn>> = Mutex::new(Vec::new());
    /// Where a button turned last.
    static PLACE: Mutex<(i32, i32)> = Mutex::new((0, 0));

    unsafe extern "system" fn keys(code: i32, wide: WPARAM, long: LPARAM) -> LRESULT {
        let key = &*(long.0 as *const KBDLLHOOKSTRUCT);
        if code < 0 || !key.flags.contains(LLKHF_INJECTED) {
            return CallNextHookEx(None, code, wide, long);
        }
        SEEN.lock().unwrap().push(Turn::Key(key.vkCode, !key.flags.contains(LLKHF_UP)));
        LRESULT(1)
    }

    unsafe extern "system" fn mouse(code: i32, wide: WPARAM, long: LPARAM) -> LRESULT {
        let event = &*(long.0 as *const MSLLHOOKSTRUCT);
        if code < 0 || event.flags & LLMHF_INJECTED == 0 {
            return CallNextHookEx(None, code, wide, long);
        }
        let turn = match wide.0 as u32 {
            WM_LBUTTONDOWN => Turn::Button(1, true),
            WM_LBUTTONUP => Turn::Button(1, false),
            WM_MBUTTONDOWN => Turn::Button(2, true),
            WM_MBUTTONUP => Turn::Button(2, false),
            WM_RBUTTONDOWN => Turn::Button(3, true),
            WM_RBUTTONUP => Turn::Button(3, false),
            _ => return CallNextHookEx(None, code, wide, long),
        };
        SEEN.lock().unwrap().push(turn);
        *PLACE.lock().unwrap() = (event.pt.x, event.pt.y);
        LRESULT(1)
    }

    pub struct Watch;

    impl Watch {
        pub fn new() -> Self {
            let (ready, is_ready) = mpsc::channel();
            std::thread::spawn(move || unsafe {
                let hooks = [
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keys), None, 0).unwrap(),
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0).unwrap(),
                ];
                ready.send(()).unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).as_bool() {}
                for hook in hooks {
                    let _ = UnhookWindowsHookEx(hook);
                }
            });
            is_ready.recv().unwrap();
            let watch = Self;
            watch.now();
            watch
        }

        pub fn now(&self) -> Vec<Turn> {
            std::mem::take(&mut SEEN.lock().unwrap())
        }

        pub fn place(&self) -> (i32, i32) {
            *PLACE.lock().unwrap()
        }
    }
}

impl Watch {
    /// What went down and up since the last look. Input of other programs takes a moment.
    fn turns(&self) -> Vec<Turn> {
        std::thread::sleep(Duration::from_millis(150));
        self.now()
    }
}

type Desktop = LocalDesktopTarget<NativePlatformDriver>;

fn desktop() -> (Desktop, Watch) {
    let dir = std::env::temp_dir().join(format!("wingsuit-input-test-{}", std::process::id()));
    let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "test", "Test", 1, std::process::id()));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert!(seat.try_claim(now, true).unwrap());
    (LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(seat)), Watch::new())
}

fn does(desktop: &Desktop, command: Command) -> automater_std::err::Result<ActionResult> {
    let step = VerifiedCommand { command, mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
    block_on(desktop.execute(step))
}

fn key(name: &str) -> Command {
    Command::HoldKey { key: name.into() }
}

fn button(button: MouseButton) -> Command {
    Command::HoldMouse { button }
}

/// An X server forgets what is still on its way when a program hangs up.
#[test]
#[ignore = "moves the pointer and clicks: only on a test machine"]
fn what_is_reported_as_done_has_happened() {
    let (desktop, watch) = desktop();
    let left = Turn::Button(1, true);
    #[cfg(target_os = "linux")]
    let wheel = Turn::Button(5, true);
    for (command, pointer, turns) in [
        (Command::Move { x: 200, y: 90 }, (200, 90), vec![]),
        (
            Command::Click { x: 50, y: 50, button: MouseButton::Left, count: 2 },
            (50, 50),
            vec![left, left.up(), left, left.up()],
        ),
        (Command::Drag { x1: 10, y1: 10, x2: 60, y2: 70 }, (60, 70), vec![left, left.up()]),
        #[cfg(target_os = "linux")]
        (Command::Scroll { x: 30, y: 40, dx: 0, dy: 120 }, (30, 40), vec![wheel, wheel.up()]),
    ] {
        assert!(does(&desktop, command.clone()).unwrap().ok);
        assert_eq!((desktop.pointer_position().unwrap(), watch.turns()), (Some(pointer), turns), "{command:?}");
    }
}

/// The person may hold the same key, and a right button that goes up can open a menu.
#[test]
#[ignore = "presses keys and buttons: only on a test machine"]
fn a_stop_lets_go_of_what_control_holds_and_of_nothing_else() {
    let (desktop, watch) = desktop();
    for held in [
        vec![],
        vec![key("a")],
        vec![key("shift"), key("a")],
        vec![button(MouseButton::Left)],
        vec![button(MouseButton::Right)],
        vec![key("ctrl"), button(MouseButton::Middle)],
    ] {
        for step in &held {
            assert!(does(&desktop, step.clone()).unwrap().ok);
        }
        let down = watch.turns();
        assert_eq!(down.len(), held.len(), "{held:?} sent {down:?}");
        block_on(desktop.stop_all()).unwrap();
        let up = watch.turns();
        assert!(up.len() == down.len() && down.iter().all(|turn| up.contains(&turn.up())), "{held:?} ended with {up:?}");
        block_on(desktop.stop_all()).unwrap();
        assert_eq!(watch.turns(), [], "a second stop after {held:?}");
    }
}

#[test]
#[ignore = "presses buttons: only on a test machine"]
fn only_the_button_that_is_down_goes_up() {
    let (desktop, watch) = desktop();
    let (left, right) = (Turn::Button(1, true), Turn::Button(3, true));
    for (command, turns) in [
        (Command::ReleaseMouse, vec![]),
        (button(MouseButton::Right), vec![right]),
        (Command::ReleaseMouse, vec![right.up()]),
        (button(MouseButton::Right), vec![right]),
        (button(MouseButton::Left), vec![right.up(), left]),
        (Command::Click { x: 50, y: 50, button: MouseButton::Left, count: 1 }, vec![left.up(), left, left.up()]),
        (Command::ReleaseMouse, vec![]),
    ] {
        assert!(does(&desktop, command.clone()).unwrap().ok);
        assert_eq!(watch.turns(), turns, "{command:?}");
    }
}

/// Anywhere else that could choose an entry of a menu, or drop something.
#[test]
#[ignore = "moves the pointer and presses buttons: only on a test machine"]
fn a_stop_lets_go_of_the_mouse_where_it_went_down() {
    let (desktop, watch) = desktop();
    for step in [Command::Move { x: 50, y: 60 }, button(MouseButton::Left), Command::Move { x: 200, y: 90 }] {
        assert!(does(&desktop, step).unwrap().ok);
    }
    block_on(desktop.stop_all()).unwrap();
    assert_eq!((watch.turns(), watch.place()), (vec![Turn::Button(1, true), Turn::Button(1, false)], (50, 60)));
}

/// A step presses an element by the number that the last list gave it.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "clicks: only on a test screen"]
fn a_look_keeps_the_numbers_of_the_list() {
    let (desktop, watch) = desktop();
    let first = block_on(desktop.query_semantic_tree()).unwrap().elements.remove(0);
    watch.list_only(20, 30);
    let seen = block_on(desktop.look(&[(25, 35)])).unwrap().elements;
    assert_eq!((seen[0].ref_id, seen[0].bounds.center()), (first.ref_id, (25, 35)), "{seen:?}");
    assert!(does(&desktop, Command::PressElement { ref_id: first.ref_id }).unwrap().ok);
    assert_eq!((watch.turns().len(), watch.place()), (2, first.bounds.center()));
}

/// Without that key it is another shortcut.
#[test]
#[ignore = "presses keys: only on a test machine"]
fn a_shortcut_with_an_unknown_key_is_not_pressed_at_all() {
    let (desktop, watch) = desktop();
    // xdotool takes the last two for questions about itself.
    for chord in ["ctrl+nokey", "nokey+a", "ctrl++", "nokey", "ctrl+-h", "--help"] {
        for command in [Command::Press { chord: chord.into() }, key(chord)] {
            let answer = does(&desktop, command.clone());
            assert_eq!(watch.turns(), [], "{command:?}");
            assert!(answer.unwrap_err().to_string().contains(chord), "{command:?}");
        }
    }
    // Control itself presses these for "zoom in" and "zoom out".
    for chord in ["ctrl+=", "ctrl+-", "ctrl+a"] {
        does(&desktop, Command::Press { chord: chord.into() }).unwrap();
        let turns = watch.turns();
        let down: Vec<_> = turns.iter().filter(|turn| **turn != turn.up()).collect();
        assert!(down.len() >= 2 && turns.len() == 2 * down.len(), "{chord}: {turns:?}");
    }
}

/// xdotool added Alt to it, and Alt+F4 closes a window.
#[test]
#[ignore = "presses keys: only on a test machine"]
fn an_f_key_is_pressed_alone() {
    let (desktop, watch) = desktop();
    does(&desktop, Command::Press { chord: "f4".into() }).unwrap();
    let turns = watch.turns();
    assert!(turns.len() == 2 && turns[1] == turns[0].up(), "{turns:?}");
    does(&desktop, Command::Press { chord: "alt+f4".into() }).unwrap();
    assert_eq!(watch.turns().len(), 4);
    assert!(does(&desktop, Command::Press { chord: "f40".into() }).is_err());
    assert_eq!(watch.turns(), []);
}

/// Windows takes the whole text at once.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "types: only on a test screen"]
fn a_stop_ends_the_typing() {
    let (desktop, watch) = desktop();
    std::thread::scope(|scope| {
        let typing = scope.spawn(|| does(&desktop, Command::Type { text: "automater ".repeat(60) }));
        while watch.now().is_empty() {
            std::thread::yield_now();
        }
        block_on(desktop.stop_all()).unwrap();
        watch.turns();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(watch.now(), [], "it typed on after the stop");
        assert!(typing.join().unwrap().is_err());
    });
}

/// There is a moment between the click into the field and the first letter.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "clicks and types: only on a test screen"]
fn a_stop_after_the_click_into_a_field_keeps_the_text_out_of_it() {
    let (desktop, watch) = desktop();
    let field = block_on(desktop.query_semantic_tree()).unwrap().elements[0].ref_id;
    std::thread::scope(|scope| {
        let typing = scope.spawn(|| does(&desktop, Command::TypeElement { ref_id: field, text: "automater".into() }));
        let mut clicked = Vec::new();
        while clicked.len() < 2 {
            clicked.extend(watch.now());
        }
        block_on(desktop.stop_all()).unwrap();
        assert_eq!(clicked, [Turn::Button(1, true), Turn::Button(1, false)]);
        assert!(typing.join().unwrap().is_err());
        assert_eq!(watch.turns(), []);
    });
}
