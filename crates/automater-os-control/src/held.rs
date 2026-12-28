// SPDX-License-Identifier: Apache-2.0
//! What Control holds down on Windows and Linux until it lets go. macOS writes the modifiers
//! on every event, so `mac_input` keeps a list of its own.

use automater_wingsuit_core::{Command, MouseButton};

/// A key or a button goes down (`true`) or up, or the pointer goes to a place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Turn<Key> {
    Key(Key, bool),
    Button(MouseButton, bool),
    Move(i32, i32),
}

#[derive(Clone)]
pub(crate) struct Held<Key> {
    keys: Vec<Key>,
    /// With the place where it went down, if that is known.
    button: Option<(MouseButton, Option<(i32, i32)>)>,
}

impl<Key: Clone + PartialEq> Held<Key> {
    pub(crate) const fn nothing() -> Self {
        Self { keys: Vec::new(), button: None }
    }

    /// What goes down and up before `command` does anything else. `keys` are those it names, and
    /// `hold mouse` needs to know where the pointer is.
    pub(crate) fn turns(
        &mut self,
        command: &Command,
        keys: Vec<Key>,
        pointer: Option<(i32, i32)>,
    ) -> Vec<Turn<Key>> {
        match command {
            Command::HoldKey { .. } => {
                self.keys.retain(|held| !keys.contains(held));
                self.keys.extend_from_slice(&keys);
                keys.into_iter().map(|key| Turn::Key(key, true)).collect()
            }
            Command::ReleaseKey { .. } => {
                self.keys.retain(|held| !keys.contains(held));
                keys.into_iter().rev().map(|key| Turn::Key(key, false)).collect()
            }
            Command::HoldMouse { button } => {
                let mut turns = self.release_button();
                if !turns.is_empty() {
                    // This one goes down where the pointer is now.
                    turns.extend(pointer.map(|(x, y)| Turn::Move(x, y)));
                }
                self.button = Some((*button, pointer));
                turns.push(Turn::Button(*button, true));
                turns
            }
            Command::Click { .. } | Command::Drag { .. } => self.release_button(),
            Command::ReleaseMouse => {
                self.button.take().map(|(button, _)| Turn::Button(button, false)).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn release_all(&mut self) -> Vec<Turn<Key>> {
        let mut turns = self.release_button();
        turns.extend(self.keys.drain(..).rev().map(|key| Turn::Key(key, false)));
        turns
    }

    /// It goes up where it went down: anywhere else that could choose an entry of a menu, or
    /// drop something.
    fn release_button(&mut self) -> Vec<Turn<Key>> {
        let Some((button, place)) = self.button.take() else { return Vec::new() };
        let back = place.map(|(x, y)| Turn::Move(x, y));
        back.into_iter().chain([Turn::Button(button, false)]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseButton::{Left, Right};
    use Turn::{Button, Key, Move};

    #[test]
    fn only_what_is_held_goes_up() {
        let mut held = Held::nothing();
        assert_eq!(held.release_all(), []);
        let (hold, let_go) = (|| Command::HoldKey { key: "".into() }, || Command::ReleaseKey { key: "".into() });
        for (command, keys, turns) in [
            (Command::ReleaseMouse, vec![], vec![]),
            (Command::HoldMouse { button: Right }, vec![], vec![Button(Right, true)]),
            (Command::HoldMouse { button: Left }, vec![], vec![Button(Right, false), Button(Left, true)]),
            (Command::Move { x: 1, y: 1 }, vec![], vec![]),
            (Command::Click { x: 1, y: 1, button: Left, count: 1 }, vec![], vec![Button(Left, false)]),
            (Command::Click { x: 1, y: 1, button: Left, count: 1 }, vec![], vec![]),
            (Command::HoldMouse { button: Left }, vec![], vec![Button(Left, true)]),
            (Command::Drag { x1: 1, y1: 1, x2: 2, y2: 2 }, vec![], vec![Button(Left, false)]),
            (hold(), vec!["ctrl", "w"], vec![Key("ctrl", true), Key("w", true)]),
            (hold(), vec!["ctrl"], vec![Key("ctrl", true)]),
            (let_go(), vec!["ctrl"], vec![Key("ctrl", false)]),
            (Command::HoldMouse { button: Right }, vec![], vec![Button(Right, true)]),
            (hold(), vec!["shift"], vec![Key("shift", true)]),
        ] {
            assert_eq!(held.turns(&command, keys, None), turns, "{command:?}");
        }
        assert_eq!(held.release_all(), [Button(Right, false), Key("shift", false), Key("w", false)]);
        assert_eq!(held.release_all(), []);
    }

    #[test]
    fn a_button_goes_up_where_it_went_down_unless_a_step_lets_go_of_it() {
        let hold = |button| Command::HoldMouse { button };
        let back = [Move(30, 10), Button(Left, false)];
        for (then, turns) in [
            (None, back.to_vec()),
            (Some(Command::ReleaseMouse), vec![Button(Left, false)]),
            (Some(Command::Click { x: 1, y: 1, button: Left, count: 1 }), back.to_vec()),
            (Some(Command::Drag { x1: 1, y1: 1, x2: 2, y2: 2 }), back.to_vec()),
            // The next one goes down where the pointer is.
            (Some(hold(Right)), [&back[..], &[Move(30, 50), Button(Right, true)]].concat()),
        ] {
            let mut held = Held::<&str>::nothing();
            assert_eq!(held.turns(&hold(Left), vec![], Some((30, 10))), [Button(Left, true)]);
            assert_eq!(held.turns(&Command::Move { x: 30, y: 50 }, vec![], None), []);
            let done = match &then {
                Some(command) => held.turns(command, vec![], Some((30, 50))),
                None => held.release_all(),
            };
            assert_eq!(done, turns, "{then:?}");
        }
    }
}
