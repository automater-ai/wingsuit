// SPDX-License-Identifier: Apache-2.0
//! Escape twice stops Control, whatever app is in front. For that Mini has to see the key on
//! Linux, too. The test runs on a hidden screen of its own (Xvfb), never on the person's.
//! Without Xvfb it is skipped.
#![cfg(target_os = "linux")]

use automater_os_control::{escape_is_down, x11::X11Connection};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
};

const ESCAPE: u32 = 0xff1b;

struct HiddenScreen(Child);

impl HiddenScreen {
    /// `None` without Xvfb. A number of its own, so that no other screen can ever be meant.
    fn start() -> Option<Self> {
        let display = format!(":{}", 1_000 + std::process::id() % 50_000);
        let mut server = std::process::Command::new("Xvfb")
            .args([&display, "-displayfd", "1", "-screen", "0", "800x600x24", "-nolisten", "tcp", "-noreset"])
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

/// Every key that writes this sign without Shift.
fn keys(conn: &X11Connection, sign: u32) -> Vec<u8> {
    conn.keycodes_for_keysym(sign).unwrap()
}

fn hold(conn: &X11Connection, key: u8, down: bool) {
    conn.xtest_fake_key_event(u32::from(key), down).unwrap();
    conn.sync().unwrap();
}

#[test]
fn escape_is_seen_whatever_is_in_front() {
    let Some(screen) = HiddenScreen::start() else {
        eprintln!("skipped: Xvfb is not installed");
        return;
    };
    let conn = X11Connection::connect().unwrap();
    let (escape, letter) = (keys(&conn, ESCAPE)[0], keys(&conn, 'a'.into())[0]);
    assert!(!escape_is_down(), "nothing is pressed yet");

    for _ in 0..2 {
        hold(&conn, escape, true);
        assert!(escape_is_down(), "Escape is down");
        hold(&conn, escape, false);
        assert!(!escape_is_down(), "Escape is up again");
    }
    hold(&conn, letter, true);
    assert!(!escape_is_down(), "another key is not Escape");
    hold(&conn, letter, false);

    // The person makes another key Escape while Control is at work.
    conn.change_keyboard_mapping(1, letter, 1, &[ESCAPE]).unwrap();
    conn.sync().unwrap();
    for key in [letter, escape] {
        hold(&conn, key, true);
        assert!(escape_is_down(), "key {key} is Escape, too");
        hold(&conn, key, false);
        assert!(!escape_is_down());
    }

    // A screen that goes away ends nothing, and the next one is found.
    drop((conn, screen));
    assert!(!escape_is_down(), "no screen, no key");
    let _screen = HiddenScreen::start().unwrap();
    let conn = X11Connection::connect().unwrap();
    hold(&conn, escape, true);
    assert!(escape_is_down(), "Escape on the new screen");
}
