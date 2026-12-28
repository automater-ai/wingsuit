// SPDX-License-Identifier: Apache-2.0
//! What Control does with the mouse on Linux has to arrive. The test runs on a hidden screen of
//! its own (Xvfb), never on the person's. Without Xvfb it is skipped.
#![cfg(target_os = "linux")]

use automater_os_control::{LocalDesktopTarget, NativePlatformDriver};
use automater_std::runtime::block_on;
use automater_wingsuit_core::{
    Command, ExecutionMode, MouseButton, VerifiedCommand, WingsuitSeatArbiter, WingsuitTarget,
};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
    sync::Arc,
    time::SystemTime,
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, WindowClass},
        Event,
    },
    wrapper::ConnectionExt as _,
};

const ROUNDS: i32 = 20;

struct HiddenScreen(Child);

impl HiddenScreen {
    /// `None` without Xvfb. A number of its own, so that no other screen can ever be meant.
    fn start() -> Option<Self> {
        let display = format!(":{}", 1_000 + std::process::id() % 50_000);
        let mut server = std::process::Command::new("Xvfb")
            .args([&display, "-displayfd", "1", "-screen", "0", "800x600x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut ready = String::new();
        BufReader::new(server.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        let screen = Self(server);
        assert_eq!(format!(":{}", ready.trim()), display, "Xvfb did not start");
        std::env::set_var("DISPLAY", display);
        Some(screen)
    }
}

impl Drop for HiddenScreen {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn what_the_mouse_did_has_arrived_when_control_says_so() {
    let Some(_screen) = HiddenScreen::start() else {
        eprintln!("skipped: Xvfb is not installed");
        return;
    };
    let dir = std::env::temp_dir().join(format!("linux-mouse-{}", std::process::id()));
    let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, std::process::id()));
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert!(seat.try_claim(now, true).unwrap());
    let control = LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(seat));
    let run = |command| {
        let step = VerifiedCommand { command, mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        let done = block_on(control.execute(step)).unwrap();
        assert!(done.ok, "{}", done.message);
    };

    // A window over the whole screen that hears every button.
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id().unwrap();
    let buttons = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
    let looks = CreateWindowAux::new().override_redirect(1).event_mask(buttons);
    conn.create_window(0, window, root, 0, 0, 800, 600, 0, WindowClass::INPUT_ONLY, 0, &looks).unwrap();
    conn.map_window(window).unwrap();
    // Every button that went down (+) or up (-) since the last look.
    let heard = || {
        conn.sync().unwrap();
        let mut heard = Vec::new();
        while let Some(event) = conn.poll_for_event().unwrap() {
            match event {
                Event::ButtonPress(event) => heard.push(i32::from(event.detail)),
                Event::ButtonRelease(event) => heard.push(-i32::from(event.detail)),
                _ => {}
            }
        }
        heard
    };
    let pointer = || {
        let now = conn.query_pointer(root).unwrap().reply().unwrap();
        (i32::from(now.root_x), i32::from(now.root_y), now.mask.contains(KeyButMask::BUTTON1))
    };
    heard();

    let [mut moves, mut clicks, mut drags, mut scrolls] = [0; 4];
    for n in 1..=ROUNDS {
        run(Command::Move { x: 10 + n, y: 20 });
        moves += i32::from(pointer() == (10 + n, 20, false));

        run(Command::Click { x: 10 + n, y: 40, button: MouseButton::Left, count: 1 });
        clicks += i32::from(heard() == [1, -1] && pointer() == (10 + n, 40, false));

        run(Command::Drag { x1: 10 + n, y1: 60, x2: 200 + n, y2: 90 });
        drags += i32::from(heard() == [1, -1] && pointer() == (200 + n, 90, false));

        run(Command::Scroll { x: 0, y: 0, dx: 0, dy: 240 });
        scrolls += i32::from(heard() == [5, -5, 5, -5]);
    }
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(
        (moves, clicks, drags, scrolls),
        (ROUNDS, ROUNDS, ROUNDS, ROUNDS),
        "moves, clicks, drags and scrolls that arrived"
    );
}
