// SPDX-License-Identifier: Apache-2.0
//! First-party keyboard modifier bitflags, key codes, accelerator parser, and
//! global shortcut event types (drop-in replacement for `tauri-plugin-global-shortcut`).

use std::borrow::Cow;
use std::fmt;
use std::ops::{
    BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not, Sub, SubAssign,
};
use std::str::FromStr;

/// Keyboard modifier bitflags compatible with W3C / Tauri global shortcut modifiers.
///
/// Bits fit within the lower 16 bits so `(mods.bits() << 16) | (code as u32)`
/// produces a deterministic, collision-free, non-zero 32-bit [`Shortcut::id`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Modifiers(u32);

impl Modifiers {
    pub const ALT: Self = Self(1 << 0);
    pub const CONTROL: Self = Self(1 << 1);
    pub const SHIFT: Self = Self(1 << 2);
    pub const SUPER: Self = Self(1 << 3);
    /// Alias for [`Modifiers::SUPER`] so `Modifiers::META == Modifiers::SUPER`.
    pub const META: Self = Self::SUPER;
    pub const CAPS_LOCK: Self = Self(1 << 4);
    pub const NUM_LOCK: Self = Self(1 << 5);

    const ALL_BITS: u32 = Self::ALT.0
        | Self::CONTROL.0
        | Self::SHIFT.0
        | Self::SUPER.0
        | Self::CAPS_LOCK.0
        | Self::NUM_LOCK.0;

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn all() -> Self {
        Self(Self::ALL_BITS)
    }

    #[inline]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        if (bits & !Self::ALL_BITS) == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    #[inline]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL_BITS)
    }

    #[inline]
    pub const fn from_bits_retain(bits: u32) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn bits(&self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_all(&self) -> bool {
        (self.0 & Self::ALL_BITS) == Self::ALL_BITS
    }

    #[inline]
    pub const fn contains(&self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(&self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    #[inline]
    pub fn toggle(&mut self, other: Self) {
        self.0 ^= other.0;
    }

    #[inline]
    pub fn set(&mut self, other: Self, value: bool) {
        if value {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }
}

impl BitOr for Modifiers {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Modifiers {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Modifiers {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for Modifiers {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl BitXor for Modifiers {
    type Output = Self;

    #[inline]
    fn bitxor(self, rhs: Self) -> Self::Output {
        Self(self.0 ^ rhs.0)
    }
}

impl BitXorAssign for Modifiers {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0 ^= rhs.0;
    }
}

impl Sub for Modifiers {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0 & !rhs.0)
    }
}

impl SubAssign for Modifiers {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.0 &= !rhs.0;
    }
}

impl Not for Modifiers {
    type Output = Self;

    #[inline]
    fn not(self) -> Self::Output {
        Self(!self.0 & Self::ALL_BITS)
    }
}

/// Physical/virtual key codes matching W3C `KeyboardEvent.code` and Tauri shortcuts.
///
/// Discriminants start at `1` so `(mods.bits() << 16) | (key as u32)` is always non-zero.
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Code {
    // Letters
    KeyA = 1,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,

    // Top-row digits
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,

    // Punctuation & symbols
    Semicolon,
    Equal,
    Comma,
    Minus,
    Period,
    Slash,
    Backquote,
    BracketLeft,
    Backslash,
    BracketRight,
    Quote,
    IntlBackslash,
    IntlRo,
    IntlYen,

    // Editing, whitespace & navigation
    Backspace,
    Tab,
    Enter,
    Pause,
    CapsLock,
    Escape,
    Space,
    PageUp,
    PageDown,
    End,
    Home,
    ArrowLeft,
    ArrowUp,
    ArrowRight,
    ArrowDown,
    PrintScreen,
    Insert,
    Delete,

    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,

    // Numpad & lock keys
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadMultiply,
    NumpadAdd,
    NumpadSubtract,
    NumpadDecimal,
    NumpadDivide,
    NumpadEnter,
    NumpadEqual,
    NumpadComma,
    NumLock,
    ScrollLock,

    // Media, volume, IME & special keys
    AudioVolumeMute,
    AudioVolumeDown,
    AudioVolumeUp,
    MediaTrackNext,
    MediaTrackPrevious,
    MediaStop,
    MediaPlayPause,
    MediaPlay,
    MediaPause,
    ContextMenu,
    Convert,
    NonConvert,
    KanaMode,
    Fn,
}

impl Code {
    /// Canonical string representation used by [`Shortcut::into_string`] and [`fmt::Display`].
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::KeyA => "KeyA",
            Self::KeyB => "KeyB",
            Self::KeyC => "KeyC",
            Self::KeyD => "KeyD",
            Self::KeyE => "KeyE",
            Self::KeyF => "KeyF",
            Self::KeyG => "KeyG",
            Self::KeyH => "KeyH",
            Self::KeyI => "KeyI",
            Self::KeyJ => "KeyJ",
            Self::KeyK => "KeyK",
            Self::KeyL => "KeyL",
            Self::KeyM => "KeyM",
            Self::KeyN => "KeyN",
            Self::KeyO => "KeyO",
            Self::KeyP => "KeyP",
            Self::KeyQ => "KeyQ",
            Self::KeyR => "KeyR",
            Self::KeyS => "KeyS",
            Self::KeyT => "KeyT",
            Self::KeyU => "KeyU",
            Self::KeyV => "KeyV",
            Self::KeyW => "KeyW",
            Self::KeyX => "KeyX",
            Self::KeyY => "KeyY",
            Self::KeyZ => "KeyZ",
            Self::Digit0 => "Digit0",
            Self::Digit1 => "Digit1",
            Self::Digit2 => "Digit2",
            Self::Digit3 => "Digit3",
            Self::Digit4 => "Digit4",
            Self::Digit5 => "Digit5",
            Self::Digit6 => "Digit6",
            Self::Digit7 => "Digit7",
            Self::Digit8 => "Digit8",
            Self::Digit9 => "Digit9",
            Self::Semicolon => "Semicolon",
            Self::Equal => "Equal",
            Self::Comma => "Comma",
            Self::Minus => "Minus",
            Self::Period => "Period",
            Self::Slash => "Slash",
            Self::Backquote => "Backquote",
            Self::BracketLeft => "BracketLeft",
            Self::Backslash => "Backslash",
            Self::BracketRight => "BracketRight",
            Self::Quote => "Quote",
            Self::IntlBackslash => "IntlBackslash",
            Self::IntlRo => "IntlRo",
            Self::IntlYen => "IntlYen",
            Self::Backspace => "Backspace",
            Self::Tab => "Tab",
            Self::Enter => "Enter",
            Self::Pause => "Pause",
            Self::CapsLock => "CapsLock",
            Self::Escape => "Escape",
            Self::Space => "space",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::End => "End",
            Self::Home => "Home",
            Self::ArrowLeft => "ArrowLeft",
            Self::ArrowUp => "ArrowUp",
            Self::ArrowRight => "ArrowRight",
            Self::ArrowDown => "ArrowDown",
            Self::PrintScreen => "PrintScreen",
            Self::Insert => "Insert",
            Self::Delete => "Delete",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::F13 => "F13",
            Self::F14 => "F14",
            Self::F15 => "F15",
            Self::F16 => "F16",
            Self::F17 => "F17",
            Self::F18 => "F18",
            Self::F19 => "F19",
            Self::F20 => "F20",
            Self::F21 => "F21",
            Self::F22 => "F22",
            Self::F23 => "F23",
            Self::F24 => "F24",
            Self::F25 => "F25",
            Self::F26 => "F26",
            Self::F27 => "F27",
            Self::F28 => "F28",
            Self::F29 => "F29",
            Self::F30 => "F30",
            Self::F31 => "F31",
            Self::F32 => "F32",
            Self::F33 => "F33",
            Self::F34 => "F34",
            Self::F35 => "F35",
            Self::Numpad0 => "Numpad0",
            Self::Numpad1 => "Numpad1",
            Self::Numpad2 => "Numpad2",
            Self::Numpad3 => "Numpad3",
            Self::Numpad4 => "Numpad4",
            Self::Numpad5 => "Numpad5",
            Self::Numpad6 => "Numpad6",
            Self::Numpad7 => "Numpad7",
            Self::Numpad8 => "Numpad8",
            Self::Numpad9 => "Numpad9",
            Self::NumpadMultiply => "NumpadMultiply",
            Self::NumpadAdd => "NumpadAdd",
            Self::NumpadSubtract => "NumpadSubtract",
            Self::NumpadDecimal => "NumpadDecimal",
            Self::NumpadDivide => "NumpadDivide",
            Self::NumpadEnter => "NumpadEnter",
            Self::NumpadEqual => "NumpadEqual",
            Self::NumpadComma => "NumpadComma",
            Self::NumLock => "NumLock",
            Self::ScrollLock => "ScrollLock",
            Self::AudioVolumeMute => "AudioVolumeMute",
            Self::AudioVolumeDown => "AudioVolumeDown",
            Self::AudioVolumeUp => "AudioVolumeUp",
            Self::MediaTrackNext => "MediaTrackNext",
            Self::MediaTrackPrevious => "MediaTrackPrevious",
            Self::MediaStop => "MediaStop",
            Self::MediaPlayPause => "MediaPlayPause",
            Self::MediaPlay => "MediaPlay",
            Self::MediaPause => "MediaPause",
            Self::ContextMenu => "ContextMenu",
            Self::Convert => "Convert",
            Self::NonConvert => "NonConvert",
            Self::KanaMode => "KanaMode",
            Self::Fn => "Fn",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Code {
    type Err = ShortcutParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(ShortcutParseError::EmptyToken);
        }
        parse_code_token(trimmed)
            .ok_or_else(|| ShortcutParseError::UnknownToken(trimmed.to_string()))
    }
}

/// Errors produced when parsing a [`Shortcut`] accelerator string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShortcutParseError {
    Empty,
    EmptyToken,
    MissingKey,
    ModifierAfterKey(String),
    DuplicateModifier(String),
    MultipleKeys(String),
    UnknownToken(String),
}

impl fmt::Display for ShortcutParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("shortcut string cannot be empty"),
            Self::EmptyToken => f.write_str("shortcut contains an empty '+'-delimited token"),
            Self::MissingKey => f.write_str("shortcut must contain a non-modifier trigger key"),
            Self::ModifierAfterKey(tok) => {
                write!(f, "modifier '{tok}' must precede the trigger key")
            }
            Self::DuplicateModifier(tok) => {
                write!(f, "duplicate modifier '{tok}' in shortcut")
            }
            Self::MultipleKeys(tok) => {
                write!(f, "multiple trigger keys in shortcut (unexpected '{tok}')")
            }
            Self::UnknownToken(tok) => write!(f, "unknown shortcut key or modifier token: '{tok}'"),
        }
    }
}

impl std::error::Error for ShortcutParseError {}

/// A global keyboard shortcut combining zero or more [`Modifiers`] with a trigger [`Code`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Shortcut {
    pub mods: Modifiers,
    pub key: Code,
}

impl Shortcut {
    /// Creates a new shortcut from optional modifiers and a trigger key.
    #[inline]
    pub const fn new(mods: Option<Modifiers>, key: Code) -> Self {
        let mods = match mods {
            Some(m) => m,
            None => Modifiers::empty(),
        };
        Self { mods, key }
    }

    /// Deterministic, collision-free, non-zero 32-bit identifier packing `(mods << 16) | key`.
    #[inline]
    pub const fn id(&self) -> u32 {
        ((self.mods.bits() & 0xFFFF) << 16) | (self.key as u32)
    }

    /// Checks whether `(modifiers, key)` matches this shortcut.
    #[inline]
    pub fn matches(&self, modifiers: Modifiers, key: Code) -> bool {
        self.mods == modifiers && self.key == key
    }

    /// Formats the shortcut in canonical order `["shift", "control", "alt", "super"]` + key.
    pub fn into_string(self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut wrote_any = false;
        for (flag, label) in [
            (Modifiers::SHIFT, "shift"),
            (Modifiers::CONTROL, "control"),
            (Modifiers::ALT, "alt"),
            (Modifiers::SUPER, "super"),
        ] {
            if self.mods.contains(flag) {
                if wrote_any {
                    f.write_str("+")?;
                }
                f.write_str(label)?;
                wrote_any = true;
            }
        }
        if wrote_any {
            f.write_str("+")?;
        }
        f.write_str(self.key.as_str())
    }
}

impl FromStr for Shortcut {
    type Err = ShortcutParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        if raw.trim().is_empty() {
            return Err(ShortcutParseError::Empty);
        }

        let mut mods = Modifiers::empty();
        let mut key: Option<Code> = None;

        for raw_part in raw.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err(ShortcutParseError::EmptyToken);
            }

            if let Some(m) = parse_modifier_token(part) {
                if key.is_some() {
                    return Err(ShortcutParseError::ModifierAfterKey(part.to_string()));
                }
                if mods.contains(m) {
                    return Err(ShortcutParseError::DuplicateModifier(part.to_string()));
                }
                mods.insert(m);
            } else if let Some(c) = parse_code_token(part) {
                if key.is_some() {
                    return Err(ShortcutParseError::MultipleKeys(part.to_string()));
                }
                key = Some(c);
            } else {
                return Err(ShortcutParseError::UnknownToken(part.to_string()));
            }
        }

        let Some(key) = key else {
            return Err(ShortcutParseError::MissingKey);
        };

        Ok(Self { mods, key })
    }
}

impl TryFrom<&str> for Shortcut {
    type Error = ShortcutParseError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::from_str(value)
    }
}

impl TryFrom<String> for Shortcut {
    type Error = ShortcutParseError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_str(&value)
    }
}

/// Press or release edge of a global shortcut.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ShortcutState {
    Pressed,
    Released,
}

/// Event delivered when a registered global [`Shortcut`] is pressed or released.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ShortcutEvent {
    pub id: u32,
    pub state: ShortcutState,
}

impl ShortcutEvent {
    #[inline]
    pub const fn id(&self) -> u32 {
        self.id
    }
}

/// Conversion trait allowing [`crate::GlobalShortcutManager`] methods to accept either
/// a parsed [`Shortcut`] or an accelerator string (`&str`, `String`, `&String`).
pub trait TryIntoShortcut {
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError>;
}

impl TryIntoShortcut for Shortcut {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Ok(self)
    }
}

impl TryIntoShortcut for &Shortcut {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Ok(*self)
    }
}

impl TryIntoShortcut for &str {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Shortcut::from_str(self)
    }
}

impl TryIntoShortcut for String {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Shortcut::from_str(&self)
    }
}

impl TryIntoShortcut for &String {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Shortcut::from_str(self.as_str())
    }
}

impl TryIntoShortcut for Cow<'_, str> {
    #[inline]
    fn try_into_shortcut(self) -> Result<Shortcut, ShortcutParseError> {
        Shortcut::from_str(self.as_ref())
    }
}

pub use TryIntoShortcut as IntoShortcut;

fn parse_modifier_token(token: &str) -> Option<Modifiers> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "alt" | "option" | "opt" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "super" | "win" | "windows" | "meta" | "cmd" | "command" => Some(Modifiers::SUPER),
        "commandorcontrol" | "cmdorctrl" | "commandorctrl" | "cmdorcontrol" => {
            if cfg!(target_os = "macos") {
                Some(Modifiers::SUPER)
            } else {
                Some(Modifiers::CONTROL)
            }
        }
        _ => None,
    }
}

fn parse_code_token(token: &str) -> Option<Code> {
    let lower = token.to_ascii_lowercase();
    let s = lower.as_str();

    // Single-character letters, digits, or punctuation symbols
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        return match b {
            b'a' => Some(Code::KeyA),
            b'b' => Some(Code::KeyB),
            b'c' => Some(Code::KeyC),
            b'd' => Some(Code::KeyD),
            b'e' => Some(Code::KeyE),
            b'f' => Some(Code::KeyF),
            b'g' => Some(Code::KeyG),
            b'h' => Some(Code::KeyH),
            b'i' => Some(Code::KeyI),
            b'j' => Some(Code::KeyJ),
            b'k' => Some(Code::KeyK),
            b'l' => Some(Code::KeyL),
            b'm' => Some(Code::KeyM),
            b'n' => Some(Code::KeyN),
            b'o' => Some(Code::KeyO),
            b'p' => Some(Code::KeyP),
            b'q' => Some(Code::KeyQ),
            b'r' => Some(Code::KeyR),
            b's' => Some(Code::KeyS),
            b't' => Some(Code::KeyT),
            b'u' => Some(Code::KeyU),
            b'v' => Some(Code::KeyV),
            b'w' => Some(Code::KeyW),
            b'x' => Some(Code::KeyX),
            b'y' => Some(Code::KeyY),
            b'z' => Some(Code::KeyZ),
            b'0' => Some(Code::Digit0),
            b'1' => Some(Code::Digit1),
            b'2' => Some(Code::Digit2),
            b'3' => Some(Code::Digit3),
            b'4' => Some(Code::Digit4),
            b'5' => Some(Code::Digit5),
            b'6' => Some(Code::Digit6),
            b'7' => Some(Code::Digit7),
            b'8' => Some(Code::Digit8),
            b'9' => Some(Code::Digit9),
            b';' => Some(Code::Semicolon),
            b'=' => Some(Code::Equal),
            b',' => Some(Code::Comma),
            b'-' => Some(Code::Minus),
            b'.' => Some(Code::Period),
            b'/' => Some(Code::Slash),
            b'`' | b'~' => Some(Code::Backquote),
            b'[' => Some(Code::BracketLeft),
            b'\\' => Some(Code::Backslash),
            b']' => Some(Code::BracketRight),
            b'\'' => Some(Code::Quote),
            _ => None,
        };
    }

    // "keya".."keyz"
    if let Some(letter) = s.strip_prefix("key") {
        if letter.len() == 1 && letter.as_bytes()[0].is_ascii_lowercase() {
            return parse_code_token(letter);
        }
    }

    // "digit0".."digit9"
    if let Some(digit) = s.strip_prefix("digit") {
        if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() {
            return parse_code_token(digit);
        }
    }

    // "f1".."f35"
    if let Some(fnum) = s.strip_prefix('f') {
        if let Ok(n) = fnum.parse::<u8>() {
            return match n {
                1 => Some(Code::F1),
                2 => Some(Code::F2),
                3 => Some(Code::F3),
                4 => Some(Code::F4),
                5 => Some(Code::F5),
                6 => Some(Code::F6),
                7 => Some(Code::F7),
                8 => Some(Code::F8),
                9 => Some(Code::F9),
                10 => Some(Code::F10),
                11 => Some(Code::F11),
                12 => Some(Code::F12),
                13 => Some(Code::F13),
                14 => Some(Code::F14),
                15 => Some(Code::F15),
                16 => Some(Code::F16),
                17 => Some(Code::F17),
                18 => Some(Code::F18),
                19 => Some(Code::F19),
                20 => Some(Code::F20),
                21 => Some(Code::F21),
                22 => Some(Code::F22),
                23 => Some(Code::F23),
                24 => Some(Code::F24),
                25 => Some(Code::F25),
                26 => Some(Code::F26),
                27 => Some(Code::F27),
                28 => Some(Code::F28),
                29 => Some(Code::F29),
                30 => Some(Code::F30),
                31 => Some(Code::F31),
                32 => Some(Code::F32),
                33 => Some(Code::F33),
                34 => Some(Code::F34),
                35 => Some(Code::F35),
                _ => None,
            };
        }
    }

    match s {
        // Whitespace, editing & navigation
        "space" => Some(Code::Space),
        "tab" => Some(Code::Tab),
        "enter" | "return" => Some(Code::Enter),
        "escape" | "esc" => Some(Code::Escape),
        "backspace" => Some(Code::Backspace),
        "delete" | "del" => Some(Code::Delete),
        "insert" | "ins" => Some(Code::Insert),
        "home" => Some(Code::Home),
        "end" => Some(Code::End),
        "pageup" | "pgup" => Some(Code::PageUp),
        "pagedown" | "pgdn" | "pgdown" => Some(Code::PageDown),
        "arrowup" | "up" => Some(Code::ArrowUp),
        "arrowdown" | "down" => Some(Code::ArrowDown),
        "arrowleft" | "left" => Some(Code::ArrowLeft),
        "arrowright" | "right" => Some(Code::ArrowRight),

        // Locks & system
        "capslock" => Some(Code::CapsLock),
        "numlock" => Some(Code::NumLock),
        "scrolllock" => Some(Code::ScrollLock),
        "pause" | "pausebreak" => Some(Code::Pause),
        "printscreen" | "prtsc" | "sysrq" => Some(Code::PrintScreen),

        // Punctuation names & aliases
        "semicolon" => Some(Code::Semicolon),
        "equal" | "plus" => Some(Code::Equal),
        "comma" => Some(Code::Comma),
        "minus" => Some(Code::Minus),
        "period" => Some(Code::Period),
        "slash" => Some(Code::Slash),
        "backquote" | "backtick" | "grave" => Some(Code::Backquote),
        "bracketleft" => Some(Code::BracketLeft),
        "backslash" => Some(Code::Backslash),
        "bracketright" => Some(Code::BracketRight),
        "quote" => Some(Code::Quote),
        "intlbackslash" => Some(Code::IntlBackslash),
        "intlro" => Some(Code::IntlRo),
        "intlyen" => Some(Code::IntlYen),

        // Numpad
        "numpad0" | "num0" => Some(Code::Numpad0),
        "numpad1" | "num1" => Some(Code::Numpad1),
        "numpad2" | "num2" => Some(Code::Numpad2),
        "numpad3" | "num3" => Some(Code::Numpad3),
        "numpad4" | "num4" => Some(Code::Numpad4),
        "numpad5" | "num5" => Some(Code::Numpad5),
        "numpad6" | "num6" => Some(Code::Numpad6),
        "numpad7" | "num7" => Some(Code::Numpad7),
        "numpad8" | "num8" => Some(Code::Numpad8),
        "numpad9" | "num9" => Some(Code::Numpad9),
        "numpadadd" | "numadd" => Some(Code::NumpadAdd),
        "numpadsubtract" | "numsub" => Some(Code::NumpadSubtract),
        "numpadmultiply" | "nummult" => Some(Code::NumpadMultiply),
        "numpaddivide" | "numdiv" => Some(Code::NumpadDivide),
        "numpaddecimal" | "numdec" => Some(Code::NumpadDecimal),
        "numpadenter" | "numenter" => Some(Code::NumpadEnter),
        "numpadequal" | "numequal" => Some(Code::NumpadEqual),
        "numpadcomma" | "numcomma" => Some(Code::NumpadComma),

        // Media, volume & special keys
        "audiovolumemute" | "volumemute" => Some(Code::AudioVolumeMute),
        "audiovolumedown" | "volumedown" => Some(Code::AudioVolumeDown),
        "audiovolumeup" | "volumeup" => Some(Code::AudioVolumeUp),
        "mediaplaypause" => Some(Code::MediaPlayPause),
        "mediaplay" => Some(Code::MediaPlay),
        "mediapause" => Some(Code::MediaPause),
        "mediastop" => Some(Code::MediaStop),
        "mediatracknext" | "medianexttrack" => Some(Code::MediaTrackNext),
        "mediatrackprevious" | "mediaprevtrack" | "mediatrackprev" => {
            Some(Code::MediaTrackPrevious)
        }
        "contextmenu" => Some(Code::ContextMenu),
        "convert" => Some(Code::Convert),
        "nonconvert" => Some(Code::NonConvert),
        "kanamode" => Some(Code::KanaMode),
        "fn" => Some(Code::Fn),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const ALL_CODES: &[Code] = &[
        Code::KeyA,
        Code::KeyB,
        Code::KeyC,
        Code::KeyD,
        Code::KeyE,
        Code::KeyF,
        Code::KeyG,
        Code::KeyH,
        Code::KeyI,
        Code::KeyJ,
        Code::KeyK,
        Code::KeyL,
        Code::KeyM,
        Code::KeyN,
        Code::KeyO,
        Code::KeyP,
        Code::KeyQ,
        Code::KeyR,
        Code::KeyS,
        Code::KeyT,
        Code::KeyU,
        Code::KeyV,
        Code::KeyW,
        Code::KeyX,
        Code::KeyY,
        Code::KeyZ,
        Code::Digit0,
        Code::Digit1,
        Code::Digit2,
        Code::Digit3,
        Code::Digit4,
        Code::Digit5,
        Code::Digit6,
        Code::Digit7,
        Code::Digit8,
        Code::Digit9,
        Code::Semicolon,
        Code::Equal,
        Code::Comma,
        Code::Minus,
        Code::Period,
        Code::Slash,
        Code::Backquote,
        Code::BracketLeft,
        Code::Backslash,
        Code::BracketRight,
        Code::Quote,
        Code::IntlBackslash,
        Code::IntlRo,
        Code::IntlYen,
        Code::Backspace,
        Code::Tab,
        Code::Enter,
        Code::Pause,
        Code::CapsLock,
        Code::Escape,
        Code::Space,
        Code::PageUp,
        Code::PageDown,
        Code::End,
        Code::Home,
        Code::ArrowLeft,
        Code::ArrowUp,
        Code::ArrowRight,
        Code::ArrowDown,
        Code::PrintScreen,
        Code::Insert,
        Code::Delete,
        Code::F1,
        Code::F2,
        Code::F3,
        Code::F4,
        Code::F5,
        Code::F6,
        Code::F7,
        Code::F8,
        Code::F9,
        Code::F10,
        Code::F11,
        Code::F12,
        Code::F13,
        Code::F14,
        Code::F15,
        Code::F16,
        Code::F17,
        Code::F18,
        Code::F19,
        Code::F20,
        Code::F21,
        Code::F22,
        Code::F23,
        Code::F24,
        Code::F25,
        Code::F26,
        Code::F27,
        Code::F28,
        Code::F29,
        Code::F30,
        Code::F31,
        Code::F32,
        Code::F33,
        Code::F34,
        Code::F35,
        Code::Numpad0,
        Code::Numpad1,
        Code::Numpad2,
        Code::Numpad3,
        Code::Numpad4,
        Code::Numpad5,
        Code::Numpad6,
        Code::Numpad7,
        Code::Numpad8,
        Code::Numpad9,
        Code::NumpadMultiply,
        Code::NumpadAdd,
        Code::NumpadSubtract,
        Code::NumpadDecimal,
        Code::NumpadDivide,
        Code::NumpadEnter,
        Code::NumpadEqual,
        Code::NumpadComma,
        Code::NumLock,
        Code::ScrollLock,
        Code::AudioVolumeMute,
        Code::AudioVolumeDown,
        Code::AudioVolumeUp,
        Code::MediaTrackNext,
        Code::MediaTrackPrevious,
        Code::MediaStop,
        Code::MediaPlayPause,
        Code::MediaPlay,
        Code::MediaPause,
        Code::ContextMenu,
        Code::Convert,
        Code::NonConvert,
        Code::KanaMode,
        Code::Fn,
    ];

    #[test]
    fn modifiers_bit_operations_and_meta_super_equivalence() {
        assert_eq!(Modifiers::META, Modifiers::SUPER);
        assert_eq!(Modifiers::META.bits(), Modifiers::SUPER.bits());

        let mut mods = Modifiers::empty();
        assert!(mods.is_empty());
        assert_eq!(mods.bits(), 0);

        mods.insert(Modifiers::CONTROL);
        mods |= Modifiers::ALT;
        assert!(!mods.is_empty());
        assert!(mods.contains(Modifiers::CONTROL));
        assert!(mods.contains(Modifiers::ALT));
        assert!(!mods.contains(Modifiers::SHIFT));
        assert!(mods.intersects(Modifiers::ALT | Modifiers::SUPER));
        assert!(!mods.intersects(Modifiers::SHIFT | Modifiers::SUPER));

        let with_super = mods | Modifiers::META;
        assert!(with_super.contains(Modifiers::SUPER));
        assert_eq!(with_super & Modifiers::SUPER, Modifiers::META);

        let without_alt = with_super - Modifiers::ALT;
        assert!(!without_alt.contains(Modifiers::ALT));
        assert!(without_alt.contains(Modifiers::CONTROL | Modifiers::SUPER));

        mods.remove(Modifiers::CONTROL);
        assert_eq!(mods, Modifiers::ALT);
        mods.toggle(Modifiers::SHIFT);
        assert_eq!(mods, Modifiers::ALT | Modifiers::SHIFT);
        mods.set(Modifiers::ALT, false);
        assert_eq!(mods, Modifiers::SHIFT);

        let inv = !Modifiers::ALT;
        assert!(!inv.contains(Modifiers::ALT));
        assert!(inv.contains(Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::SUPER));
        assert_eq!(
            Modifiers::from_bits_truncate(0xFFFF_FFFF),
            Modifiers::all()
        );
        assert_eq!(Modifiers::from_bits(0xFFFF_0000), None);
        assert_eq!(
            Modifiers::from_bits(Modifiers::CAPS_LOCK.bits() | Modifiers::NUM_LOCK.bits()),
            Some(Modifiers::CAPS_LOCK | Modifiers::NUM_LOCK)
        );
    }

    #[test]
    fn canonical_shortcut_round_trips_and_aliases() {
        let s1 = Shortcut::from_str("Ctrl+Alt+Space").unwrap();
        let s2 = Shortcut::from_str("control+alt+space").unwrap();
        let s3 = Shortcut::from_str("Alt+Control+SPACE").unwrap();
        assert_eq!(s1, s2);
        assert_eq!(s1, s3);
        assert_eq!(s1.into_string(), "control+alt+space");
        assert_eq!(Shortcut::from_str(&s1.into_string()), Ok(s1));

        let win = Shortcut::from_str("Win+F9").unwrap();
        let sup = Shortcut::from_str("Super+F9").unwrap();
        let meta = Shortcut::from_str("Meta+F9").unwrap();
        let cmd = Shortcut::from_str("Cmd+F9").unwrap();
        let command = Shortcut::from_str("Command+F9").unwrap();
        assert_eq!(win, sup);
        assert_eq!(win, meta);
        assert_eq!(win, cmd);
        assert_eq!(win, command);
        assert_eq!(win.into_string(), "super+F9");

        let d1 = Shortcut::from_str("Ctrl+Shift+D").unwrap();
        let d2 = Shortcut::from_str("shift+control+KeyD").unwrap();
        assert_eq!(d1, d2);
        assert_eq!(d1.into_string(), "shift+control+KeyD");

        let cmd_or_ctrl = Shortcut::from_str("CommandOrControl+Shift+K").unwrap();
        let alias = Shortcut::from_str("CmdOrCtrl+Shift+KeyK").unwrap();
        assert_eq!(cmd_or_ctrl, alias);
        let expected_mod = if cfg!(target_os = "macos") {
            Modifiers::SUPER
        } else {
            Modifiers::CONTROL
        };
        assert_eq!(
            cmd_or_ctrl,
            Shortcut::new(Some(expected_mod | Modifiers::SHIFT), Code::KeyK)
        );
        assert!(cmd_or_ctrl.matches(expected_mod | Modifiers::SHIFT, Code::KeyK));
        assert!(!cmd_or_ctrl.matches(Modifiers::SHIFT, Code::KeyK));
    }

    #[test]
    fn every_code_variant_round_trips_with_unique_nonzero_id() {
        let mod_combos = [
            Modifiers::empty(),
            Modifiers::CONTROL,
            Modifiers::ALT,
            Modifiers::SHIFT,
            Modifiers::SUPER,
            Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::SUPER,
        ];
        let mut seen_ids = HashSet::new();

        for &mods in &mod_combos {
            for &code in ALL_CODES {
                let sc = Shortcut::new(
                    if mods.is_empty() { None } else { Some(mods) },
                    code,
                );
                let id = sc.id();
                assert_ne!(id, 0, "{sc:?} produced zero ID");
                assert!(
                    seen_ids.insert(id),
                    "duplicate Shortcut::id() {id:#x} for {sc:?}"
                );
                let formatted = sc.into_string();
                let reparsed = Shortcut::from_str(&formatted)
                    .unwrap_or_else(|e| panic!("failed to re-parse '{formatted}': {e}"));
                assert_eq!(reparsed, sc);
            }
        }
    }

    #[test]
    fn parses_punctuation_f_keys_numpad_and_media_aliases() {
        let cases = [
            ("Ctrl+;", Code::Semicolon),
            ("Ctrl+Semicolon", Code::Semicolon),
            ("Ctrl+=", Code::Equal),
            ("Ctrl+Plus", Code::Equal),
            ("Ctrl+Equal", Code::Equal),
            ("Ctrl+,", Code::Comma),
            ("Ctrl+-", Code::Minus),
            ("Ctrl+.", Code::Period),
            ("Ctrl+/", Code::Slash),
            ("Ctrl+`", Code::Backquote),
            ("Ctrl+~", Code::Backquote),
            ("Ctrl+Backtick", Code::Backquote),
            ("Ctrl+[", Code::BracketLeft),
            ("Ctrl+\\", Code::Backslash),
            ("Ctrl+]", Code::BracketRight),
            ("Ctrl+'", Code::Quote),
            ("Ctrl+0", Code::Digit0),
            ("Ctrl+Digit9", Code::Digit9),
            ("F1", Code::F1),
            ("F24", Code::F24),
            ("F35", Code::F35),
            ("Ctrl+Up", Code::ArrowUp),
            ("Ctrl+ArrowDown", Code::ArrowDown),
            ("Ctrl+Left", Code::ArrowLeft),
            ("Ctrl+Right", Code::ArrowRight),
            ("Ctrl+Return", Code::Enter),
            ("Ctrl+Esc", Code::Escape),
            ("Ctrl+Del", Code::Delete),
            ("Ctrl+PauseBreak", Code::Pause),
            ("Alt+Numpad0", Code::Numpad0),
            ("Alt+Num9", Code::Numpad9),
            ("Alt+NumpadAdd", Code::NumpadAdd),
            ("Alt+NumSub", Code::NumpadSubtract),
            ("Alt+NumMult", Code::NumpadMultiply),
            ("Alt+NumDiv", Code::NumpadDivide),
            ("Alt+NumDec", Code::NumpadDecimal),
            ("Alt+NumpadEnter", Code::NumpadEnter),
            ("Alt+NumpadEqual", Code::NumpadEqual),
            ("Alt+NumpadComma", Code::NumpadComma),
            ("VolumeMute", Code::AudioVolumeMute),
            ("AudioVolumeMute", Code::AudioVolumeMute),
            ("VolumeDown", Code::AudioVolumeDown),
            ("VolumeUp", Code::AudioVolumeUp),
            ("MediaPlayPause", Code::MediaPlayPause),
            ("MediaPlay", Code::MediaPlay),
            ("MediaPause", Code::MediaPause),
            ("MediaStop", Code::MediaStop),
            ("MediaNextTrack", Code::MediaTrackNext),
            ("MediaTrackNext", Code::MediaTrackNext),
            ("MediaPrevTrack", Code::MediaTrackPrevious),
            ("MediaTrackPrev", Code::MediaTrackPrevious),
            ("MediaTrackPrevious", Code::MediaTrackPrevious),
        ];

        for (raw, expected_code) in cases {
            let parsed = Shortcut::from_str(raw)
                .unwrap_or_else(|e| panic!("expected '{raw}' to parse, got {e}"));
            assert_eq!(parsed.key, expected_code, "mismatch for '{raw}'");
        }
    }

    #[test]
    fn rejects_malformed_modifier_only_duplicate_and_out_of_order_shortcuts() {
        let invalid = [
            "",
            "   ",
            "+",
            "Ctrl+",
            "+A",
            "Ctrl++A",
            "Ctrl+Super+",
            "Ctrl+Alt+Nope",
            "DefenitelyNotAKey",
            // Modifier after trigger key (explicitly required by apps/mini):
            "Space+Ctrl",
            "F9+Win",
            "A+Shift",
            // Modifier-only strings without trigger key (explicitly required by apps/companion):
            "Ctrl",
            "Win",
            "Shift",
            "Ctrl+Super",
            "Alt+Shift",
            "Ctrl+Alt+Shift+Super",
            // Duplicate modifier:
            "Ctrl+Ctrl+A",
            "Ctrl+Control+A",
            "Win+Super+F9",
            "Alt+Option+K",
            // Multiple trigger keys:
            "A+B",
            "Ctrl+A+B",
            "Space+Enter",
        ];

        for bad in invalid {
            assert!(
                Shortcut::from_str(bad).is_err(),
                "expected '{bad}' to be rejected, but got {:?}",
                Shortcut::from_str(bad)
            );
        }
    }

    #[test]
    fn try_into_shortcut_accepts_all_string_and_struct_forms() {
        fn convert(s: impl IntoShortcut) -> Result<Shortcut, ShortcutParseError> {
            s.try_into_shortcut()
        }

        let expected = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::KeyV);
        assert_eq!(convert(expected), Ok(expected));
        let expected_ref: &Shortcut = &expected;
        assert_eq!(convert(expected_ref), Ok(expected));
        assert_eq!(convert("Ctrl+Shift+V"), Ok(expected));
        let owned = String::from("control+shift+KeyV");
        assert_eq!(convert(&owned), Ok(expected));
        assert_eq!(convert(owned), Ok(expected));
        assert_eq!(convert(Cow::Borrowed("Ctrl+Shift+V")), Ok(expected));
    }
}
