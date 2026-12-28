// SPDX-License-Identifier: Apache-2.0
//! The keys and the mouse button that earlier steps hold down.

use crate::{
    grammar::{Command, MouseButton},
    safety::chord_keys,
};

#[derive(Clone, Debug, Default)]
pub struct Held {
    /// In the order in which they went down.
    pub(crate) keys: Vec<String>,
    /// With the place where it went down, if that is known.
    pub(crate) button: Option<(MouseButton, Option<(i32, i32)>)>,
}

impl Held {
    /// `done` was carried out while the pointer was at this place.
    pub(crate) fn note(&mut self, done: &Command, pointer: Option<(i32, i32)>) {
        match done {
            Command::HoldKey { key } | Command::ReleaseKey { key } => {
                let keys = key.to_lowercase();
                self.keys.retain(|held| !chord_keys(&keys).contains(&chord_keys(held)[0]));
                if matches!(done, Command::HoldKey { .. }) {
                    self.keys.extend(keys.split('+').map(|key| key.trim().to_string()));
                }
            }
            Command::HoldMouse { button } => self.button = Some((*button, pointer)),
            Command::ReleaseMouse => self.button = None,
            _ => {}
        }
    }

    pub(crate) fn is_nothing(&self) -> bool {
        self.keys.is_empty() && self.button.is_none()
    }

    /// The steps that let go of everything.
    pub(crate) fn let_go(&self) -> Vec<Command> {
        let keys = self.keys.iter().rev().map(|key| Command::ReleaseKey { key: key.clone() });
        self.let_go_of_the_button().into_iter().chain(keys).collect()
    }

    /// It goes up where it went down: anywhere else that could choose an entry of a menu, or drop
    /// something.
    pub(crate) fn let_go_of_the_button(&self) -> Vec<Command> {
        let back = self.button.and_then(|(_, place)| place).map(|(x, y)| Command::Move { x, y });
        back.into_iter().chain(self.button.map(|_| Command::ReleaseMouse)).collect()
    }

    /// `step` together with what is held down. Everything is let go before the person is asked,
    /// so a yes has to carry out all of it. `None`: no single step can do that.
    pub(crate) fn whole(&self, step: &Command, pointer: Option<(i32, i32)>) -> Option<Command> {
        Some(match step {
            Command::Press { .. } if self.keys.is_empty() => step.clone(),
            Command::Press { chord: keys } | Command::HoldKey { key: keys } => {
                let mut all = Vec::<&str>::new();
                for key in self.keys.iter().flat_map(|held| held.split('+')).chain(keys.split('+')) {
                    if !all.iter().any(|known| chord_keys(&known.to_lowercase()) == chord_keys(&key.to_lowercase())) {
                        all.push(key);
                    }
                }
                all.sort_by_key(|key| {
                    let key = key.to_lowercase();
                    !matches!(chord_keys(&key)[..], ["cmd" | "ctrl" | "alt" | "shift"])
                });
                Command::Press { chord: all.join("+") }
            }
            // It would be let go at once, and by then the pointer is where the person said yes.
            Command::HoldMouse { button } => match pointer {
                Some((x, y)) => Command::Click { x, y, button: *button, count: 1 },
                None => step.clone(),
            },
            Command::ReleaseMouse => match (self.button, pointer) {
                (None, _) => step.clone(),
                (Some((MouseButton::Left, Some((x1, y1)))), Some((x2, y2))) => Command::Drag { x1, y1, x2, y2 },
                _ => return None,
            },
            _ => step.clone(),
        })
    }
}
