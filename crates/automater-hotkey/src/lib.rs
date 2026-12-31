// SPDX-License-Identifier: Apache-2.0
//! Cross-platform hotkey chord validation and **`1× Esc` ink-clear / `2× Esc`
//! (≤1.0 s) universal panic kill-switch** state machine shared by Automater Mini
//! and Automater Lite.

use automater_json::{JsonDeserialize, JsonSerialize};
use std::fmt;

pub mod manager;
pub mod shortcut;

pub use manager::{GlobalShortcutError, GlobalShortcutManager};
pub use shortcut::{
    Code, IntoShortcut, Modifiers, Shortcut, ShortcutEvent, ShortcutParseError, ShortcutState,
    TryIntoShortcut,
};

pub const DOUBLE_ESC_WINDOW_MS: u64 = 1_000;

#[derive(Debug, Eq, PartialEq)]
pub enum HotkeyError {
    Empty,
    InvalidModifierOnlyChord,
    UnknownToken(String),
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("hotkey chord cannot be empty"),
            Self::InvalidModifierOnlyChord => f.write_str(
                "modifier-only chords require at least 2 modifiers and are supported on Windows only",
            ),
            Self::UnknownToken(token) => write!(f, "unknown key token: {token}"),
        }
    }
}

impl std::error::Error for HotkeyError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum EscapeAction {
    /// First Esc clears active Guide drawings / Answer cards.
    ClearDrawings,
    /// Second Esc within 1.0 s triggers universal kill switch across all modes & targets.
    PanicKillAll,
}

#[derive(Default)]
pub struct EscapeKillSwitch {
    last_esc_ms: Option<u64>,
}

impl EscapeKillSwitch {
    /// Processes a physical (non-injected) Escape keydown at `now_ms`.
    pub fn on_escape(&mut self, now_ms: u64, injected: bool) -> Option<EscapeAction> {
        if injected {
            return None;
        }
        if let Some(prev) = self.last_esc_ms {
            if now_ms.saturating_sub(prev) <= DOUBLE_ESC_WINDOW_MS {
                self.last_esc_ms = None;
                return Some(EscapeAction::PanicKillAll);
            }
        }
        self.last_esc_ms = Some(now_ms);
        Some(EscapeAction::ClearDrawings)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ParsedChord {
    pub modifiers: Vec<String>,
    pub key: Option<String>,
}

/// Validates and normalizes a chord like `"Ctrl+Space"` or (Windows) `"Ctrl+Win"`.
pub fn parse_chord(raw: &str, allow_modifier_only: bool) -> Result<ParsedChord, HotkeyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HotkeyError::Empty);
    }
    let mut modifiers = Vec::new();
    let mut key: Option<String> = None;

    for part in trimmed.split('+') {
        let tok = part.trim().to_ascii_lowercase();
        if tok.is_empty() {
            continue;
        }
        match tok.as_str() {
            "ctrl" | "control" => push_unique(&mut modifiers, "ctrl"),
            "alt" | "option" => push_unique(&mut modifiers, "alt"),
            "shift" => push_unique(&mut modifiers, "shift"),
            "win" | "super" | "meta" | "cmd" | "command" | "os" => {
                push_unique(&mut modifiers, "super")
            }
            other if other.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') => {
                key = Some(other.to_string());
            }
            other => return Err(HotkeyError::UnknownToken(other.to_string())),
        }
    }

    if key.is_none() && (!allow_modifier_only || modifiers.len() < 2) {
        return Err(HotkeyError::InvalidModifierOnlyChord);
    }

    Ok(ParsedChord { modifiers, key })
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|x| x == item) {
        list.push(item.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_escape_within_one_second_kills_all_and_ignores_injected() {
        let mut ks = EscapeKillSwitch::default();
        assert_eq!(ks.on_escape(1_000, true), None);
        assert_eq!(ks.on_escape(1_000, false), Some(EscapeAction::ClearDrawings));
        assert_eq!(ks.on_escape(1_850, false), Some(EscapeAction::PanicKillAll));
        // After panic, next Esc starts a fresh window.
        assert_eq!(ks.on_escape(2_100, false), Some(EscapeAction::ClearDrawings));
        // Beyond 1.0 s stays ClearDrawings.
        assert_eq!(ks.on_escape(3_500, false), Some(EscapeAction::ClearDrawings));
    }

    #[test]
    fn validates_windows_modifier_only_and_standard_chords() {
        let win = parse_chord("Ctrl+Win", true).unwrap();
        assert_eq!(win.modifiers, vec!["ctrl", "super"]);
        assert_eq!(win.key, None);

        assert_eq!(parse_chord("Ctrl+Win", false), Err(HotkeyError::InvalidModifierOnlyChord));

        let mac = parse_chord("Control+Space", false).unwrap();
        assert_eq!(mac.modifiers, vec!["ctrl"]);
        assert_eq!(mac.key.as_deref(), Some("space"));
    }
}
