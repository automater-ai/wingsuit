// SPDX-License-Identifier: Apache-2.0
//! Which keys are down on an X11 screen, whatever app is in front.

use crate::x11::{X11Connection, X11Event};
use automater_std::err::Result;
use std::cell::RefCell;

const ESCAPE: u32 = 0xff1b;

thread_local! {
    /// Asked many times a second, so the line to the screen stays open.
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

struct Watch {
    conn: X11Connection,
    escape: Vec<u8>,
}

impl Watch {
    fn open() -> Result<Self> {
        let conn = X11Connection::connect()?;
        let escape = keys_for(&conn, ESCAPE)?;
        Ok(Self { conn, escape })
    }

    fn escape_is_down(&mut self) -> Result<bool> {
        let down = self.conn.query_keymap()?;
        // Every program is told when the keys get another meaning, asked for or not.
        let mut changed = false;
        while let Some(event) = self.conn.poll_for_event()? {
            changed |= matches!(event, X11Event::MappingNotify { .. });
        }
        if changed {
            self.escape = keys_for(&self.conn, ESCAPE)?;
        }
        Ok(self.escape.iter().any(|key| down[usize::from(key / 8)] & (1 << (key % 8)) != 0))
    }
}

/// Is Escape down right now, whatever app is in front? This needs no permission. Remote desktops
/// press keys the way Control does, so a press by Control counts, too. `false` without an X11
/// screen; on Wayland only an app that runs through X11 lets it be seen.
pub fn escape_is_down() -> bool {
    WATCH.with_borrow_mut(|watch| {
        let seen = match watch {
            Some(open) => open.escape_is_down(),
            None => Watch::open().and_then(|open| watch.insert(open).escape_is_down()),
        };
        seen.unwrap_or_else(|_| {
            // The next look tries a new line.
            *watch = None;
            false
        })
    })
}

/// Every key that writes this sign without Shift.
pub(crate) fn keys_for(conn: &X11Connection, sign: u32) -> Result<Vec<u8>> {
    Ok(conn.keycodes_for_keysym(sign)?)
}
