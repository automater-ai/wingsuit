// SPDX-License-Identifier: Apache-2.0
//! Cross-platform zero-dependency OS global shortcut manager (`Win32`, `X11`, `Carbon`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use crate::shortcut::{
    Code, Shortcut, ShortcutEvent, ShortcutParseError, ShortcutState, TryIntoShortcut,
};

/// Errors returned by [`GlobalShortcutManager`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GlobalShortcutError {
    /// Failed to parse the shortcut string.
    Parse(ShortcutParseError),
    /// Shortcut is already registered (either by this manager or another application).
    AlreadyRegistered(Shortcut),
    /// Shortcut was not registered.
    NotRegistered(Shortcut),
    /// Key code has no native virtual key / keysym mapping on the active OS backend.
    UnsupportedKey(Code),
    /// Native global hotkey backend is unavailable (e.g. headless Linux without `$DISPLAY`).
    BackendUnavailable(String),
    /// OS call failed for another reason.
    PlatformFailure(String),
}

impl fmt::Display for GlobalShortcutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(err) => write!(f, "invalid shortcut: {err}"),
            // Note: callers (e.g. companion `shortcut_taken_by_another_app`) match
            // case-insensitively on `"already registered"`.
            Self::AlreadyRegistered(shortcut) => {
                write!(f, "HotKey already registered: {shortcut}")
            }
            Self::NotRegistered(shortcut) => write!(f, "shortcut not registered: {shortcut}"),
            Self::UnsupportedKey(code) => {
                write!(f, "unsupported hotkey code on this platform: {code}")
            }
            Self::BackendUnavailable(msg) => {
                write!(f, "global shortcut backend unavailable: {msg}")
            }
            Self::PlatformFailure(msg) => write!(f, "global shortcut platform error: {msg}"),
        }
    }
}

impl std::error::Error for GlobalShortcutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parse(err) => Some(err),
            _ => None,
        }
    }
}

impl From<ShortcutParseError> for GlobalShortcutError {
    fn from(err: ShortcutParseError) -> Self {
        Self::Parse(err)
    }
}

type HandlerFn = Arc<dyn Fn(Shortcut, ShortcutEvent) + Send + Sync + 'static>;

#[derive(Clone)]
struct RegisteredEntry {
    shortcut: Shortcut,
    per_shortcut_handler: Option<HandlerFn>,
}

struct Registry {
    global_handler: Option<HandlerFn>,
    entries: HashMap<u32, RegisteredEntry>,
}

pub(crate) trait PlatformBackend: Send {
    fn register(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError>;
    fn unregister(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError>;
    fn unregister_all(&mut self) -> Result<(), GlobalShortcutError>;
}

type BackendFactory =
    Box<dyn Fn(mpsc::Sender<(u32, ShortcutState)>) -> Result<Box<dyn PlatformBackend>, GlobalShortcutError> + Send + Sync>;

struct ActiveRuntime {
    backend: Option<Box<dyn PlatformBackend>>,
    dispatcher_thread: Option<JoinHandle<()>>,
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        // Drop the OS backend BEFORE joining the dispatcher thread so each backend
        // unregisters its hotkeys and releases its `event_tx` sender cleanly without
        // requiring synchronous cross-thread round-trips during teardown.
        if let Some(backend) = self.backend.take() {
            drop(backend);
        }
        if let Some(handle) = self.dispatcher_thread.take() {
            let _ = handle.join();
        }
    }
}

struct ManagerInner {
    registry: Arc<Mutex<Registry>>,
    runtime: Mutex<Option<ActiveRuntime>>,
    factory: BackendFactory,
    #[cfg(target_os = "macos")]
    marshal_to_main: bool,
}

/// Thread-safe cross-platform OS global shortcut manager supporting both global
/// (`with_handler` + `register`) and independent per-shortcut (`on_shortcut`) handlers.
#[derive(Clone)]
pub struct GlobalShortcutManager {
    inner: Arc<ManagerInner>,
}

impl Default for GlobalShortcutManager {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for GlobalShortcutManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = lock(&self.inner.registry).entries.len();
        f.debug_struct("GlobalShortcutManager")
            .field("registered_count", &count)
            .finish()
    }
}

impl GlobalShortcutManager {
    /// Creates a global shortcut manager without a default global callback.
    ///
    /// Does not spawn any OS thread until the first [`Self::register`] or [`Self::on_shortcut`] call.
    pub fn new() -> Self {
        Self::build(
            None,
            Box::new(start_native_backend),
            #[cfg(target_os = "macos")]
            true,
        )
    }

    /// Creates a global shortcut manager with a global callback invoked for shortcuts
    /// registered via [`Self::register`].
    ///
    /// Shortcuts registered via [`Self::on_shortcut`] invoke their own per-shortcut
    /// callback independently of `handler`.
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(Shortcut, ShortcutEvent) + Send + Sync + 'static,
    {
        Self::build(
            Some(Arc::new(handler)),
            Box::new(start_native_backend),
            #[cfg(target_os = "macos")]
            true,
        )
    }

    fn build(
        global_handler: Option<HandlerFn>,
        factory: BackendFactory,
        #[cfg(target_os = "macos")] marshal_to_main: bool,
    ) -> Self {
        let registry = Arc::new(Mutex::new(Registry {
            global_handler,
            entries: HashMap::new(),
        }));
        Self {
            inner: Arc::new(ManagerInner {
                registry,
                runtime: Mutex::new(None),
                factory,
                #[cfg(target_os = "macos")]
                marshal_to_main,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_backend(
        global_handler: Option<HandlerFn>,
        factory: BackendFactory,
    ) -> Self {
        Self::build(
            global_handler,
            factory,
            #[cfg(target_os = "macos")]
            false,
        )
    }

    #[cfg(target_os = "macos")]
    fn with_main_thread_if_needed<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R + Send,
        R: Send,
    {
        if self.inner.marshal_to_main && !macos_backend::is_main_thread() {
            macos_backend::run_on_main_sync(f)
        } else {
            f()
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[inline]
    fn with_main_thread_if_needed<F, R>(&self, f: F) -> R
    where
        F: FnOnce() -> R + Send,
        R: Send,
    {
        f()
    }

    /// Registers `shortcut` to fire the manager's global handler (configured via [`Self::with_handler`]).
    pub fn register(&self, shortcut: impl TryIntoShortcut) -> Result<(), GlobalShortcutError> {
        let shortcut = shortcut.try_into_shortcut()?;
        self.register_entry(shortcut, None)
    }

    /// Registers `shortcut` with a dedicated per-shortcut `handler` independent of any global handler.
    pub fn on_shortcut<F>(
        &self,
        shortcut: impl TryIntoShortcut,
        handler: F,
    ) -> Result<(), GlobalShortcutError>
    where
        F: Fn(Shortcut, ShortcutEvent) + Send + Sync + 'static,
    {
        let shortcut = shortcut.try_into_shortcut()?;
        self.register_entry(shortcut, Some(Arc::new(handler)))
    }

    /// Registers multiple shortcuts atomically, rolling back earlier registrations if one fails.
    pub fn register_multiple<I, S>(&self, shortcuts: I) -> Result<(), GlobalShortcutError>
    where
        I: IntoIterator<Item = S>,
        S: TryIntoShortcut,
    {
        let mut parsed = Vec::new();
        for item in shortcuts {
            parsed.push(item.try_into_shortcut()?);
        }
        let mut registered = Vec::with_capacity(parsed.len());
        for s in parsed {
            if let Err(err) = self.register_entry(s, None) {
                for prev in registered {
                    let _ = self.unregister(prev);
                }
                return Err(err);
            }
            registered.push(s);
        }
        Ok(())
    }

    /// Registers multiple shortcuts sharing a dedicated per-shortcut `handler`.
    pub fn on_shortcuts<I, S, F>(
        &self,
        shortcuts: I,
        handler: F,
    ) -> Result<(), GlobalShortcutError>
    where
        I: IntoIterator<Item = S>,
        S: TryIntoShortcut,
        F: Fn(Shortcut, ShortcutEvent) + Send + Sync + 'static,
    {
        let shared: HandlerFn = Arc::new(handler);
        let mut parsed = Vec::new();
        for item in shortcuts {
            parsed.push(item.try_into_shortcut()?);
        }
        let mut registered = Vec::with_capacity(parsed.len());
        for s in parsed {
            if let Err(err) = self.register_entry(s, Some(Arc::clone(&shared))) {
                for prev in registered {
                    let _ = self.unregister(prev);
                }
                return Err(err);
            }
            registered.push(s);
        }
        Ok(())
    }

    /// Unregisters `shortcut` if currently registered.
    pub fn unregister(&self, shortcut: impl TryIntoShortcut) -> Result<(), GlobalShortcutError> {
        let shortcut = shortcut.try_into_shortcut()?;
        let id = shortcut.id();

        // Enforce strict lock ordering (`main_queue -> runtime -> registry` on macOS,
        // `runtime -> registry` everywhere) so `runtime` is never held while waiting on
        // the macOS main dispatch queue.
        self.with_main_thread_if_needed(|| {
            let mut runtime_guard = lock(&self.inner.runtime);
            let removed = lock(&self.inner.registry).entries.remove(&id);
            if removed.is_none() {
                return Ok(());
            }
            if let Some(rt) = runtime_guard.as_mut() {
                if let Some(backend) = rt.backend.as_mut() {
                    backend.unregister(shortcut)?;
                }
            }
            Ok(())
        })
    }

    /// Unregisters multiple shortcuts.
    pub fn unregister_multiple<I, S>(&self, shortcuts: I) -> Result<(), GlobalShortcutError>
    where
        I: IntoIterator<Item = S>,
        S: TryIntoShortcut,
    {
        let mut parsed = Vec::new();
        for item in shortcuts {
            parsed.push(item.try_into_shortcut()?);
        }
        for s in parsed {
            self.unregister(s)?;
        }
        Ok(())
    }

    /// Unregisters all currently registered shortcuts.
    pub fn unregister_all(&self) -> Result<(), GlobalShortcutError> {
        self.with_main_thread_if_needed(|| {
            let mut runtime_guard = lock(&self.inner.runtime);
            let was_empty = {
                let mut reg = lock(&self.inner.registry);
                let empty = reg.entries.is_empty();
                reg.entries.clear();
                empty
            };
            if was_empty {
                return Ok(());
            }
            if let Some(rt) = runtime_guard.as_mut() {
                if let Some(backend) = rt.backend.as_mut() {
                    backend.unregister_all()?;
                }
            }
            Ok(())
        })
    }

    /// Returns `true` if `shortcut` parses validly and is currently registered with this manager.
    pub fn is_registered(&self, shortcut: impl TryIntoShortcut) -> bool {
        let Ok(shortcut) = shortcut.try_into_shortcut() else {
            return false;
        };
        lock(&self.inner.registry)
            .entries
            .contains_key(&shortcut.id())
    }

    fn register_entry(
        &self,
        shortcut: Shortcut,
        per_shortcut_handler: Option<HandlerFn>,
    ) -> Result<(), GlobalShortcutError> {
        let id = shortcut.id();
        self.with_main_thread_if_needed(|| {
            let mut runtime_guard = lock(&self.inner.runtime);

            if lock(&self.inner.registry).entries.contains_key(&id) {
                return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
            }

            if runtime_guard.is_none() {
                *runtime_guard = Some(self.start_runtime()?);
            }

            let rt = runtime_guard.as_mut().expect("runtime initialized");
            let backend = rt.backend.as_mut().expect("backend active");
            // Insert into registry before calling `backend.register` so if an immediate
            // event fires on another thread right as the OS registers the hotkey, the
            // dispatcher already sees the entry; remove on failure.
            lock(&self.inner.registry).entries.insert(
                id,
                RegisteredEntry {
                    shortcut,
                    per_shortcut_handler,
                },
            );

            if let Err(err) = backend.register(shortcut) {
                lock(&self.inner.registry).entries.remove(&id);
                return Err(err);
            }
            Ok(())
        })
    }

    fn start_runtime(&self) -> Result<ActiveRuntime, GlobalShortcutError> {
        let (event_tx, event_rx) = mpsc::channel::<(u32, ShortcutState)>();
        let backend = (self.inner.factory)(event_tx)?;
        let registry = Arc::clone(&self.inner.registry);
        let dispatcher_thread = thread::Builder::new()
            .name("automater-hotkey-dispatch".into())
            .spawn(move || dispatch_loop(event_rx, registry))
            .map_err(|err| {
                GlobalShortcutError::PlatformFailure(format!(
                    "spawn hotkey dispatcher thread: {err}"
                ))
            })?;
        Ok(ActiveRuntime {
            backend: Some(backend),
            dispatcher_thread: Some(dispatcher_thread),
        })
    }
}

fn dispatch_loop(rx: mpsc::Receiver<(u32, ShortcutState)>, registry: Arc<Mutex<Registry>>) {
    while let Ok((id, state)) = rx.recv() {
        let target = {
            let guard = lock(&registry);
            guard.entries.get(&id).and_then(|entry| {
                let handler = entry
                    .per_shortcut_handler
                    .clone()
                    .or_else(|| guard.global_handler.clone())?;
                Some((entry.shortcut, handler))
            })
        };
        // Invoke user callback WITHOUT holding any registry or runtime lock so
        // re-entrant `register` / `unregister` / `is_registered` calls never deadlock.
        if let Some((shortcut, handler)) = target {
            handler(shortcut, ShortcutEvent { id, state });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ============================================================================
// Cross-Platform Keycode & Modifier Mapping Tables
// ============================================================================

#[cfg(any(windows, test))]
pub(crate) mod win_keymap {
    use crate::shortcut::{Code, Modifiers};

    pub const MOD_ALT: u32 = 0x0001;
    pub const MOD_CONTROL: u32 = 0x0002;
    pub const MOD_SHIFT: u32 = 0x0004;
    pub const MOD_WIN: u32 = 0x0008;
    pub const MOD_NOREPEAT: u32 = 0x4000;

    pub fn mods_to_win_flags(mods: Modifiers) -> u32 {
        let mut flags = MOD_NOREPEAT;
        if mods.contains(Modifiers::ALT) {
            flags |= MOD_ALT;
        }
        if mods.contains(Modifiers::CONTROL) {
            flags |= MOD_CONTROL;
        }
        if mods.contains(Modifiers::SHIFT) {
            flags |= MOD_SHIFT;
        }
        if mods.contains(Modifiers::SUPER) {
            flags |= MOD_WIN;
        }
        flags
    }

    pub fn code_to_win_vk(code: Code) -> Option<u32> {
        use Code::*;
        Some(match code {
            KeyA => 0x41,
            KeyB => 0x42,
            KeyC => 0x43,
            KeyD => 0x44,
            KeyE => 0x45,
            KeyF => 0x46,
            KeyG => 0x47,
            KeyH => 0x48,
            KeyI => 0x49,
            KeyJ => 0x4A,
            KeyK => 0x4B,
            KeyL => 0x4C,
            KeyM => 0x4D,
            KeyN => 0x4E,
            KeyO => 0x4F,
            KeyP => 0x50,
            KeyQ => 0x51,
            KeyR => 0x52,
            KeyS => 0x53,
            KeyT => 0x54,
            KeyU => 0x55,
            KeyV => 0x56,
            KeyW => 0x57,
            KeyX => 0x58,
            KeyY => 0x59,
            KeyZ => 0x5A,
            Digit0 => 0x30,
            Digit1 => 0x31,
            Digit2 => 0x32,
            Digit3 => 0x33,
            Digit4 => 0x34,
            Digit5 => 0x35,
            Digit6 => 0x36,
            Digit7 => 0x37,
            Digit8 => 0x38,
            Digit9 => 0x39,
            Semicolon => 0xBA,
            Equal => 0xBB,
            Comma => 0xBC,
            Minus => 0xBD,
            Period => 0xBE,
            Slash => 0xBF,
            Backquote => 0xC0,
            BracketLeft => 0xDB,
            Backslash => 0xDC,
            BracketRight => 0xDD,
            Quote => 0xDE,
            IntlBackslash => 0xE2,
            Backspace => 0x08,
            Tab => 0x09,
            Enter => 0x0D,
            Pause => 0x13,
            CapsLock => 0x14,
            Escape => 0x1B,
            Space => 0x20,
            PageUp => 0x21,
            PageDown => 0x22,
            End => 0x23,
            Home => 0x24,
            ArrowLeft => 0x25,
            ArrowUp => 0x26,
            ArrowRight => 0x27,
            ArrowDown => 0x28,
            PrintScreen => 0x2C,
            Insert => 0x2D,
            Delete => 0x2E,
            F1 => 0x70,
            F2 => 0x71,
            F3 => 0x72,
            F4 => 0x73,
            F5 => 0x74,
            F6 => 0x75,
            F7 => 0x76,
            F8 => 0x77,
            F9 => 0x78,
            F10 => 0x79,
            F11 => 0x7A,
            F12 => 0x7B,
            F13 => 0x7C,
            F14 => 0x7D,
            F15 => 0x7E,
            F16 => 0x7F,
            F17 => 0x80,
            F18 => 0x81,
            F19 => 0x82,
            F20 => 0x83,
            F21 => 0x84,
            F22 => 0x85,
            F23 => 0x86,
            F24 => 0x87,
            Numpad0 => 0x60,
            Numpad1 => 0x61,
            Numpad2 => 0x62,
            Numpad3 => 0x63,
            Numpad4 => 0x64,
            Numpad5 => 0x65,
            Numpad6 => 0x66,
            Numpad7 => 0x67,
            Numpad8 => 0x68,
            Numpad9 => 0x69,
            NumpadMultiply => 0x6A,
            NumpadAdd => 0x6B,
            NumpadComma => 0x6C,
            NumpadSubtract => 0x6D,
            NumpadDecimal => 0x6E,
            NumpadDivide => 0x6F,
            NumpadEnter => 0x0D,
            NumpadEqual => 0x92,
            NumLock => 0x90,
            ScrollLock => 0x91,
            AudioVolumeMute => 0xAD,
            AudioVolumeDown => 0xAE,
            AudioVolumeUp => 0xAF,
            MediaTrackNext => 0xB0,
            MediaTrackPrevious => 0xB1,
            MediaStop => 0xB2,
            MediaPlayPause => 0xB3,
            MediaPlay => 0xFA,
            MediaPause => 0x13,
            ContextMenu => 0x5D,
            Convert => 0x1C,
            NonConvert => 0x1D,
            KanaMode => 0x15,
            _ => return None,
        })
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) mod x11_keymap {
    use crate::shortcut::{Code, Modifiers};
    use std::ffi::{c_uint, c_ulong};

    pub const SHIFT_MASK: c_uint = 1 << 0;
    pub const LOCK_MASK: c_uint = 1 << 1;
    pub const CONTROL_MASK: c_uint = 1 << 2;
    pub const MOD1_MASK: c_uint = 1 << 3;
    pub const MOD2_MASK: c_uint = 1 << 4;
    pub const MOD4_MASK: c_uint = 1 << 6;

    pub const RELEVANT_MODS_MASK: c_uint = SHIFT_MASK | CONTROL_MASK | MOD1_MASK | MOD4_MASK;

    pub fn mods_to_x11_mask(mods: Modifiers) -> c_uint {
        let mut mask = 0;
        if mods.contains(Modifiers::SHIFT) {
            mask |= SHIFT_MASK;
        }
        if mods.contains(Modifiers::CONTROL) {
            mask |= CONTROL_MASK;
        }
        if mods.contains(Modifiers::ALT) {
            mask |= MOD1_MASK;
        }
        if mods.contains(Modifiers::SUPER) {
            mask |= MOD4_MASK;
        }
        mask
    }

    pub fn lock_combinations(base_mods: c_uint) -> [c_uint; 4] {
        [
            base_mods,
            base_mods | LOCK_MASK,
            base_mods | MOD2_MASK,
            base_mods | LOCK_MASK | MOD2_MASK,
        ]
    }

    pub fn code_to_x11_keysym(code: Code) -> Option<c_ulong> {
        use Code::*;
        Some(match code {
            KeyA => 0x0061,
            KeyB => 0x0062,
            KeyC => 0x0063,
            KeyD => 0x0064,
            KeyE => 0x0065,
            KeyF => 0x0066,
            KeyG => 0x0067,
            KeyH => 0x0068,
            KeyI => 0x0069,
            KeyJ => 0x006A,
            KeyK => 0x006B,
            KeyL => 0x006C,
            KeyM => 0x006D,
            KeyN => 0x006E,
            KeyO => 0x006F,
            KeyP => 0x0070,
            KeyQ => 0x0071,
            KeyR => 0x0072,
            KeyS => 0x0073,
            KeyT => 0x0074,
            KeyU => 0x0075,
            KeyV => 0x0076,
            KeyW => 0x0077,
            KeyX => 0x0078,
            KeyY => 0x0079,
            KeyZ => 0x007A,
            Digit0 => 0x0030,
            Digit1 => 0x0031,
            Digit2 => 0x0032,
            Digit3 => 0x0033,
            Digit4 => 0x0034,
            Digit5 => 0x0035,
            Digit6 => 0x0036,
            Digit7 => 0x0037,
            Digit8 => 0x0038,
            Digit9 => 0x0039,
            Semicolon => 0x003B,
            Equal => 0x003D,
            Comma => 0x002C,
            Minus => 0x002D,
            Period => 0x002E,
            Slash => 0x002F,
            Backquote => 0x0060,
            BracketLeft => 0x005B,
            Backslash => 0x005C,
            BracketRight => 0x005D,
            Quote => 0x0027,
            IntlBackslash => 0x003C, // XK_less (ISO 102nd key)
            IntlYen => 0x00A5,       // XK_yen
            Backspace => 0xFF08,
            Tab => 0xFF09,
            Enter => 0xFF0D,
            Pause => 0xFF13,
            ScrollLock => 0xFF14,
            Escape => 0xFF1B,
            Convert => 0xFF23,    // XK_Henkan
            NonConvert => 0xFF22, // XK_Muhenkan
            KanaMode => 0xFF27,   // XK_Hiragana_Katakana
            Space => 0x0020,
            Home => 0xFF50,
            ArrowLeft => 0xFF51,
            ArrowUp => 0xFF52,
            ArrowRight => 0xFF53,
            ArrowDown => 0xFF54,
            PageUp => 0xFF55,
            PageDown => 0xFF56,
            End => 0xFF57,
            PrintScreen => 0xFF61, // XK_Print
            Insert => 0xFF63,
            ContextMenu => 0xFF67, // XK_Menu
            NumLock => 0xFF7F,     // XK_Num_Lock
            CapsLock => 0xFFE5,    // XK_Caps_Lock
            Delete => 0xFFFF,
            F1 => 0xFFBE,
            F2 => 0xFFBF,
            F3 => 0xFFC0,
            F4 => 0xFFC1,
            F5 => 0xFFC2,
            F6 => 0xFFC3,
            F7 => 0xFFC4,
            F8 => 0xFFC5,
            F9 => 0xFFC6,
            F10 => 0xFFC7,
            F11 => 0xFFC8,
            F12 => 0xFFC9,
            F13 => 0xFFCA,
            F14 => 0xFFCB,
            F15 => 0xFFCC,
            F16 => 0xFFCD,
            F17 => 0xFFCE,
            F18 => 0xFFCF,
            F19 => 0xFFD0,
            F20 => 0xFFD1,
            F21 => 0xFFD2,
            F22 => 0xFFD3,
            F23 => 0xFFD4,
            F24 => 0xFFD5,
            F25 => 0xFFD6,
            F26 => 0xFFD7,
            F27 => 0xFFD8,
            F28 => 0xFFD9,
            F29 => 0xFFDA,
            F30 => 0xFFDB,
            F31 => 0xFFDC,
            F32 => 0xFFDD,
            F33 => 0xFFDE,
            F34 => 0xFFDF,
            F35 => 0xFFE0,
            Numpad0 => 0xFFB0,
            Numpad1 => 0xFFB1,
            Numpad2 => 0xFFB2,
            Numpad3 => 0xFFB3,
            Numpad4 => 0xFFB4,
            Numpad5 => 0xFFB5,
            Numpad6 => 0xFFB6,
            Numpad7 => 0xFFB7,
            Numpad8 => 0xFFB8,
            Numpad9 => 0xFFB9,
            NumpadEnter => 0xFF8D,
            NumpadEqual => 0xFFBD,
            NumpadMultiply => 0xFFAA,
            NumpadAdd => 0xFFAB,
            NumpadComma => 0xFFAC,
            NumpadSubtract => 0xFFAD,
            NumpadDecimal => 0xFFAE,
            NumpadDivide => 0xFFAF,
            AudioVolumeDown => 0x1008_FF11,    // XF86XK_AudioLowerVolume
            AudioVolumeMute => 0x1008_FF12,    // XF86XK_AudioMute
            AudioVolumeUp => 0x1008_FF13,      // XF86XK_AudioRaiseVolume
            MediaPlayPause => 0x1008_FF14,     // XF86XK_AudioPlay
            MediaPlay => 0x1008_FF14,          // XF86XK_AudioPlay
            MediaStop => 0x1008_FF15,          // XF86XK_AudioStop
            MediaTrackPrevious => 0x1008_FF16, // XF86XK_AudioPrev
            MediaTrackNext => 0x1008_FF17,     // XF86XK_AudioNext
            MediaPause => 0x1008_FF31,         // XF86XK_AudioPause
            _ => return None,
        })
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos_keymap {
    use crate::shortcut::{Code, Modifiers};

    pub const CMD_KEY: u32 = 1 << 8;
    pub const SHIFT_KEY: u32 = 1 << 9;
    pub const ALPHA_LOCK: u32 = 1 << 10;
    pub const OPTION_KEY: u32 = 1 << 11;
    pub const CONTROL_KEY: u32 = 1 << 12;

    pub fn mods_to_carbon_flags(mods: Modifiers) -> u32 {
        let mut flags = 0;
        if mods.contains(Modifiers::SUPER) {
            flags |= CMD_KEY;
        }
        if mods.contains(Modifiers::SHIFT) {
            flags |= SHIFT_KEY;
        }
        if mods.contains(Modifiers::CAPS_LOCK) {
            flags |= ALPHA_LOCK;
        }
        if mods.contains(Modifiers::ALT) {
            flags |= OPTION_KEY;
        }
        if mods.contains(Modifiers::CONTROL) {
            flags |= CONTROL_KEY;
        }
        flags
    }

    pub fn code_to_carbon_vk(code: Code) -> Option<u32> {
        use Code::*;
        Some(match code {
            KeyA => 0x00,
            KeyS => 0x01,
            KeyD => 0x02,
            KeyF => 0x03,
            KeyH => 0x04,
            KeyG => 0x05,
            KeyZ => 0x06,
            KeyX => 0x07,
            KeyC => 0x08,
            KeyV => 0x09,
            IntlBackslash => 0x0A,
            KeyB => 0x0B,
            KeyQ => 0x0C,
            KeyW => 0x0D,
            KeyE => 0x0E,
            KeyR => 0x0F,
            KeyY => 0x10,
            KeyT => 0x11,
            Digit1 => 0x12,
            Digit2 => 0x13,
            Digit3 => 0x14,
            Digit4 => 0x15,
            Digit6 => 0x16,
            Digit5 => 0x17,
            Equal => 0x18,
            Digit9 => 0x19,
            Digit7 => 0x1A,
            Minus => 0x1B,
            Digit8 => 0x1C,
            Digit0 => 0x1D,
            BracketRight => 0x1E,
            KeyO => 0x1F,
            KeyU => 0x20,
            BracketLeft => 0x21,
            KeyI => 0x22,
            KeyP => 0x23,
            Enter => 0x24,
            KeyL => 0x25,
            KeyJ => 0x26,
            Quote => 0x27,
            KeyK => 0x28,
            Semicolon => 0x29,
            Backslash => 0x2A,
            Comma => 0x2B,
            Slash => 0x2C,
            KeyN => 0x2D,
            KeyM => 0x2E,
            Period => 0x2F,
            Tab => 0x30,
            Space => 0x31,
            Backquote => 0x32,
            Backspace => 0x33,
            Escape => 0x35,
            CapsLock => 0x39,
            F17 => 0x40,
            NumpadDecimal => 0x41,
            NumpadMultiply => 0x43,
            NumpadAdd => 0x45,
            NumLock => 0x47,
            AudioVolumeUp => 0x48,
            AudioVolumeDown => 0x49,
            AudioVolumeMute => 0x4A,
            NumpadDivide => 0x4B,
            NumpadEnter => 0x4C,
            NumpadSubtract => 0x4E,
            F18 => 0x4F,
            F19 => 0x50,
            NumpadEqual => 0x51,
            Numpad0 => 0x52,
            Numpad1 => 0x53,
            Numpad2 => 0x54,
            Numpad3 => 0x55,
            Numpad4 => 0x56,
            Numpad5 => 0x57,
            Numpad6 => 0x58,
            Numpad7 => 0x59,
            F20 => 0x5A,
            Numpad8 => 0x5B,
            Numpad9 => 0x5C,
            IntlYen => 0x5D,
            IntlRo => 0x5E,
            NumpadComma => 0x5F,
            F5 => 0x60,
            F6 => 0x61,
            F7 => 0x62,
            F3 => 0x63,
            F8 => 0x64,
            F9 => 0x65,
            KanaMode => 0x68,
            F11 => 0x67,
            F13 | PrintScreen => 0x69,
            F16 => 0x6A,
            F14 | ScrollLock => 0x6B,
            F10 => 0x6D,
            ContextMenu => 0x6E,
            F12 => 0x6F,
            F15 | Pause => 0x71,
            Insert => 0x72,
            Home => 0x73,
            PageUp => 0x74,
            Delete => 0x75,
            F4 => 0x76,
            End => 0x77,
            F2 => 0x78,
            PageDown => 0x79,
            F1 => 0x7A,
            ArrowLeft => 0x7B,
            ArrowRight => 0x7C,
            ArrowDown => 0x7D,
            ArrowUp => 0x7E,
            _ => return None,
        })
    }
}

// ============================================================================
// Native Backend Selection
// ============================================================================

#[cfg(windows)]
fn start_native_backend(
    event_tx: mpsc::Sender<(u32, ShortcutState)>,
) -> Result<Box<dyn PlatformBackend>, GlobalShortcutError> {
    win32_backend::Win32Backend::start(event_tx).map(|b| Box::new(b) as Box<dyn PlatformBackend>)
}

#[cfg(target_os = "linux")]
fn start_native_backend(
    event_tx: mpsc::Sender<(u32, ShortcutState)>,
) -> Result<Box<dyn PlatformBackend>, GlobalShortcutError> {
    linux_backend::LinuxX11Backend::start(event_tx).map(|b| Box::new(b) as Box<dyn PlatformBackend>)
}

#[cfg(target_os = "macos")]
fn start_native_backend(
    event_tx: mpsc::Sender<(u32, ShortcutState)>,
) -> Result<Box<dyn PlatformBackend>, GlobalShortcutError> {
    macos_backend::CarbonBackend::start(event_tx).map(|b| Box::new(b) as Box<dyn PlatformBackend>)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn start_native_backend(
    _event_tx: mpsc::Sender<(u32, ShortcutState)>,
) -> Result<Box<dyn PlatformBackend>, GlobalShortcutError> {
    Err(GlobalShortcutError::BackendUnavailable(
        "global shortcuts are not supported on this platform".into(),
    ))
}

// ============================================================================
// Windows Backend (`user32` / `kernel32` dedicated message pump thread)
// ============================================================================

#[cfg(windows)]
mod win32_backend {
    use super::{win_keymap, GlobalShortcutError, PlatformBackend};
    use crate::shortcut::{Shortcut, ShortcutState};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};

    type HWND = *mut c_void;
    type UINT = u32;
    type DWORD = u32;
    type BOOL = i32;
    type WPARAM = usize;
    type LPARAM = isize;
    #[allow(non_camel_case_types)]
    type UINT_PTR = usize;

    const WM_TIMER: UINT = 0x0113;
    const WM_HOTKEY: UINT = 0x0312;
    const WM_QUIT: UINT = 0x0012;
    const WM_USER: UINT = 0x0400;
    const WM_APP_CMD: UINT = WM_USER + 1;
    const PM_NOREMOVE: UINT = 0x0000;
    const ERROR_HOTKEY_ALREADY_REGISTERED: DWORD = 1409;
    const RELEASE_POLL_MS: UINT = 15;
    // Win32 `RegisterHotKey` requires application hotkey IDs in `0x0000..=0xBFFF`.
    const MAX_WIN_HOTKEY_ID: i32 = 0xBFFF;

    #[repr(C)]
    #[derive(Default)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: UINT,
        w_param: WPARAM,
        l_param: LPARAM,
        time: DWORD,
        pt: POINT,
    }

    impl Default for MSG {
        fn default() -> Self {
            Self {
                hwnd: null_mut(),
                message: 0,
                w_param: 0,
                l_param: 0,
                time: 0,
                pt: POINT::default(),
            }
        }
    }

    #[link(name = "user32")]
    extern "system" {
        fn PeekMessageW(
            lp_msg: *mut MSG,
            h_wnd: HWND,
            w_msg_filter_min: UINT,
            w_msg_filter_max: UINT,
            w_remove_msg: UINT,
        ) -> BOOL;
        fn GetMessageW(
            lp_msg: *mut MSG,
            h_wnd: HWND,
            w_msg_filter_min: UINT,
            w_msg_filter_max: UINT,
        ) -> BOOL;
        fn PostThreadMessageW(
            id_thread: DWORD,
            msg: UINT,
            w_param: WPARAM,
            l_param: LPARAM,
        ) -> BOOL;
        fn RegisterHotKey(h_wnd: HWND, id: i32, fs_modifiers: UINT, vk: UINT) -> BOOL;
        fn UnregisterHotKey(h_wnd: HWND, id: i32) -> BOOL;
        fn GetAsyncKeyState(v_key: i32) -> i16;
        fn SetTimer(
            h_wnd: HWND,
            n_id_event: UINT_PTR,
            u_elapse: UINT,
            lp_timer_func: *const c_void,
        ) -> UINT_PTR;
        fn KillTimer(h_wnd: HWND, u_id_event: UINT_PTR) -> BOOL;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> DWORD;
        fn GetLastError() -> DWORD;
    }

    enum Cmd {
        Register(Shortcut, mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        Unregister(Shortcut, mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        UnregisterAll(mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        Shutdown,
    }

    pub(super) struct Win32Backend {
        thread_id: DWORD,
        cmd_tx: mpsc::Sender<Cmd>,
        thread: Option<JoinHandle<()>>,
    }

    impl Win32Backend {
        pub fn start(
            event_tx: mpsc::Sender<(u32, ShortcutState)>,
        ) -> Result<Self, GlobalShortcutError> {
            let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<DWORD>(1);

            let thread = thread::Builder::new()
                .name("automater-hotkey-win32".into())
                .spawn(move || win32_loop(cmd_rx, ready_tx, event_tx))
                .map_err(|err| {
                    GlobalShortcutError::PlatformFailure(format!(
                        "spawn Win32 hotkey thread: {err}"
                    ))
                })?;

            let thread_id = ready_rx.recv().map_err(|_| {
                GlobalShortcutError::BackendUnavailable(
                    "Win32 hotkey thread terminated during startup".into(),
                )
            })?;

            Ok(Self {
                thread_id,
                cmd_tx,
                thread: Some(thread),
            })
        }

        fn send_sync(
            &self,
            make_cmd: impl FnOnce(mpsc::SyncSender<Result<(), GlobalShortcutError>>) -> Cmd,
        ) -> Result<(), GlobalShortcutError> {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.cmd_tx.send(make_cmd(reply_tx)).map_err(|_| {
                GlobalShortcutError::BackendUnavailable("Win32 hotkey thread stopped".into())
            })?;
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_APP_CMD, 0, 0);
            }
            reply_rx.recv().map_err(|_| {
                GlobalShortcutError::BackendUnavailable(
                    "Win32 hotkey thread dropped reply".into(),
                )
            })?
        }
    }

    impl PlatformBackend for Win32Backend {
        fn register(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            self.send_sync(|reply| Cmd::Register(shortcut, reply))
        }

        fn unregister(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            self.send_sync(|reply| Cmd::Unregister(shortcut, reply))
        }

        fn unregister_all(&mut self) -> Result<(), GlobalShortcutError> {
            self.send_sync(Cmd::UnregisterAll)
        }
    }

    impl Drop for Win32Backend {
        fn drop(&mut self) {
            let _ = self.cmd_tx.send(Cmd::Shutdown);
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    struct WinSlot {
        win_id: i32,
        shortcut: Shortcut,
        vk: u32,
    }

    fn alloc_win_id(used: &HashMap<i32, u32>, cursor: &mut i32) -> Option<i32> {
        for _ in 0..MAX_WIN_HOTKEY_ID {
            let candidate = *cursor;
            *cursor = if *cursor >= MAX_WIN_HOTKEY_ID {
                1
            } else {
                *cursor + 1
            };
            if !used.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn win32_loop(
        cmd_rx: mpsc::Receiver<Cmd>,
        ready_tx: mpsc::SyncSender<DWORD>,
        event_tx: mpsc::Sender<(u32, ShortcutState)>,
    ) {
        let mut msg = MSG::default();
        // Force creation of the Win32 thread message queue before publishing `thread_id`.
        unsafe {
            let _ = PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
        }
        let thread_id = unsafe { GetCurrentThreadId() };
        if ready_tx.send(thread_id).is_err() {
            return;
        }

        let mut next_win_id: i32 = 1;
        let mut by_shortcut_id: HashMap<u32, WinSlot> = HashMap::new();
        let mut win_to_shortcut_id: HashMap<i32, u32> = HashMap::new();
        // `(shortcut_id, vk)` currently held down awaiting release edge.
        let mut held_keys: Vec<(u32, u32)> = Vec::new();
        let mut timer_id: UINT_PTR = 0;

        let stop_timer_if_idle = |held: &Vec<(u32, u32)>, timer: &mut UINT_PTR| {
            if held.is_empty() && *timer != 0 {
                unsafe {
                    let _ = KillTimer(null_mut(), *timer);
                }
                *timer = 0;
            }
        };

        loop {
            // Drain all pending commands before blocking in `GetMessageW`.
            let mut should_quit = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    Cmd::Register(shortcut, reply) => {
                        let res = (|| {
                            let vk = win_keymap::code_to_win_vk(shortcut.key)
                                .ok_or(GlobalShortcutError::UnsupportedKey(shortcut.key))?;
                            let flags = win_keymap::mods_to_win_flags(shortcut.mods);
                            let win_id = alloc_win_id(&win_to_shortcut_id, &mut next_win_id)
                                .ok_or_else(|| {
                                    GlobalShortcutError::PlatformFailure(
                                        "exhausted Win32 hotkey IDs".into(),
                                    )
                                })?;
                            let ok = unsafe { RegisterHotKey(null_mut(), win_id, flags, vk) };
                            if ok == 0 {
                                let err = unsafe { GetLastError() };
                                if err == ERROR_HOTKEY_ALREADY_REGISTERED {
                                    return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
                                }
                                return Err(GlobalShortcutError::PlatformFailure(format!(
                                    "RegisterHotKey failed (Win32 error {err})"
                                )));
                            }
                            let sid = shortcut.id();
                            win_to_shortcut_id.insert(win_id, sid);
                            by_shortcut_id.insert(
                                sid,
                                WinSlot {
                                    win_id,
                                    shortcut,
                                    vk,
                                },
                            );
                            Ok(())
                        })();
                        let _ = reply.send(res);
                    }
                    Cmd::Unregister(shortcut, reply) => {
                        let sid = shortcut.id();
                        if let Some(slot) = by_shortcut_id.remove(&sid) {
                            win_to_shortcut_id.remove(&slot.win_id);
                            unsafe {
                                let _ = UnregisterHotKey(null_mut(), slot.win_id);
                            }
                        }
                        held_keys.retain(|(id, _)| *id != sid);
                        stop_timer_if_idle(&held_keys, &mut timer_id);
                        let _ = reply.send(Ok(()));
                    }
                    Cmd::UnregisterAll(reply) => {
                        for (_, slot) in by_shortcut_id.drain() {
                            unsafe {
                                let _ = UnregisterHotKey(null_mut(), slot.win_id);
                            }
                        }
                        win_to_shortcut_id.clear();
                        held_keys.clear();
                        stop_timer_if_idle(&held_keys, &mut timer_id);
                        let _ = reply.send(Ok(()));
                    }
                    Cmd::Shutdown => {
                        should_quit = true;
                        break;
                    }
                }
            }

            if should_quit {
                break;
            }

            let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if ret <= 0 {
                break;
            }

            match msg.message {
                WM_HOTKEY => {
                    let win_id = msg.w_param as i32;
                    if let Some(&sid) = win_to_shortcut_id.get(&win_id) {
                        if let Some(slot) = by_shortcut_id.get(&sid) {
                            if !held_keys.iter().any(|(id, _)| *id == sid) {
                                let _ = event_tx.send((slot.shortcut.id(), ShortcutState::Pressed));
                                held_keys.push((sid, slot.vk));
                                if timer_id == 0 {
                                    timer_id = unsafe {
                                        SetTimer(null_mut(), 0, RELEASE_POLL_MS, null())
                                    };
                                }
                                if timer_id == 0 {
                                    // Could not arm release poll timer; immediately release
                                    // so the shortcut never permanently wedges as held.
                                    for (released_sid, _) in held_keys.drain(..) {
                                        let _ =
                                            event_tx.send((released_sid, ShortcutState::Released));
                                    }
                                }
                            }
                        }
                    }
                }
                WM_TIMER => {
                    let mut idx = 0;
                    while idx < held_keys.len() {
                        let (sid, vk) = held_keys[idx];
                        let is_down =
                            (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0;
                        if !is_down {
                            held_keys.swap_remove(idx);
                            let _ = event_tx.send((sid, ShortcutState::Released));
                        } else {
                            idx += 1;
                        }
                    }
                    stop_timer_if_idle(&held_keys, &mut timer_id);
                }
                WM_APP_CMD => {
                    // Command queue will be drained at the top of the next iteration.
                }
                _ => {}
            }
        }

        if timer_id != 0 {
            unsafe {
                let _ = KillTimer(null_mut(), timer_id);
            }
        }
        for (_, slot) in by_shortcut_id.drain() {
            unsafe {
                let _ = UnregisterHotKey(null_mut(), slot.win_id);
            }
        }
    }
}

// ============================================================================
// Linux Backend (Dynamic `libX11.so.6` via `dlopen`/`dlsym` + `pipe` + `poll`)
// ============================================================================

#[cfg(target_os = "linux")]
mod linux_backend {
    use super::{lock, x11_keymap, GlobalShortcutError, PlatformBackend};
    use crate::shortcut::{Shortcut, ShortcutState};
    use std::collections::HashMap;
    use std::ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};

    #[repr(C)]
    struct Display {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XKeyEvent {
        type_: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: *mut Display,
        window: c_ulong,
        root: c_ulong,
        subwindow: c_ulong,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        keycode: c_uint,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union XEvent {
        type_: c_int,
        xkey: XKeyEvent,
        pad: [c_long; 24],
    }

    #[repr(C)]
    struct XErrorEvent {
        type_: c_int,
        display: *mut Display,
        resourceid: c_ulong,
        serial: c_ulong,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }

    type XErrorHandlerFn = unsafe extern "C" fn(*mut Display, *mut XErrorEvent) -> c_int;
    type XErrorHandler = Option<XErrorHandlerFn>;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    const RTLD_LAZY: c_int = 1;
    const POLLIN: c_short = 0x0001;
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    const F_SETFD: c_int = 2;
    const FD_CLOEXEC: c_int = 1;
    const O_NONBLOCK: c_int = 0x0800;

    const KEY_PRESS: c_int = 2;
    const KEY_RELEASE: c_int = 3;
    const GRAB_MODE_ASYNC: c_int = 1;
    const BAD_ACCESS: u8 = 10;

    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    extern "C" {
        fn pipe(pipefd: *mut c_int) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }

    struct X11Api {
        x_open_display: unsafe extern "C" fn(*const c_char) -> *mut Display,
        x_close_display: unsafe extern "C" fn(*mut Display) -> c_int,
        x_default_root_window: unsafe extern "C" fn(*mut Display) -> c_ulong,
        x_keysym_to_keycode: unsafe extern "C" fn(*mut Display, c_ulong) -> u8,
        x_grab_key: unsafe extern "C" fn(
            *mut Display,
            c_int,
            c_uint,
            c_ulong,
            c_int,
            c_int,
            c_int,
        ) -> c_int,
        x_ungrab_key: unsafe extern "C" fn(*mut Display, c_int, c_uint, c_ulong) -> c_int,
        x_pending: unsafe extern "C" fn(*mut Display) -> c_int,
        x_next_event: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
        x_peek_event: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
        x_sync: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        x_set_error_handler: unsafe extern "C" fn(XErrorHandler) -> XErrorHandler,
        x_connection_number: unsafe extern "C" fn(*mut Display) -> c_int,
    }

    // SAFETY: Function pointers resolved from `libX11.so.6` live for the lifetime of the process.
    unsafe impl Send for X11Api {}
    unsafe impl Sync for X11Api {}

    static X11_API: OnceLock<Result<X11Api, String>> = OnceLock::new();
    static X11_ERROR_LOCK: Mutex<()> = Mutex::new(());
    static X11_TRAPPED_ERROR: AtomicU8 = AtomicU8::new(0);
    static ACTIVE_TRAP_DISPLAY: AtomicPtr<Display> = AtomicPtr::new(null_mut());
    static PREV_X11_ERROR_HANDLER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

    unsafe extern "C" fn trap_x11_error(dpy: *mut Display, err: *mut XErrorEvent) -> c_int {
        let active = ACTIVE_TRAP_DISPLAY.load(Ordering::Acquire);
        if !active.is_null() && dpy == active {
            if !err.is_null() {
                let code = unsafe { (*err).error_code };
                // Preserve the first non-zero error (especially `BadAccess = 10`).
                let _ = X11_TRAPPED_ERROR.compare_exchange(
                    0,
                    code,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
            return 0;
        }
        let prev_ptr = PREV_X11_ERROR_HANDLER.load(Ordering::Acquire);
        if !prev_ptr.is_null() && prev_ptr != (trap_x11_error as *mut c_void) {
            #[allow(clippy::missing_transmute_annotations)]
            let prev_fn: XErrorHandlerFn = unsafe { std::mem::transmute(prev_ptr) };
            return unsafe { prev_fn(dpy, err) };
        }
        0
    }

    fn load_x11_api() -> Result<&'static X11Api, GlobalShortcutError> {
        let res = X11_API.get_or_init(|| unsafe {
            let mut handle = dlopen(c"libX11.so.6".as_ptr(), RTLD_LAZY);
            if handle.is_null() {
                handle = dlopen(c"libX11.so".as_ptr(), RTLD_LAZY);
            }
            if handle.is_null() {
                return Err("libX11.so.6 unavailable".to_string());
            }

            macro_rules! sym {
                ($name:literal) => {{
                    let ptr = dlsym(handle, concat!($name, "\0").as_ptr() as *const c_char);
                    if ptr.is_null() {
                        return Err(format!("missing X11 symbol {}", $name));
                    }
                    #[allow(clippy::missing_transmute_annotations)]
                    std::mem::transmute(ptr)
                }};
            }

            Ok(X11Api {
                x_open_display: sym!("XOpenDisplay"),
                x_close_display: sym!("XCloseDisplay"),
                x_default_root_window: sym!("XDefaultRootWindow"),
                x_keysym_to_keycode: sym!("XKeysymToKeycode"),
                x_grab_key: sym!("XGrabKey"),
                x_ungrab_key: sym!("XUngrabKey"),
                x_pending: sym!("XPending"),
                x_next_event: sym!("XNextEvent"),
                x_peek_event: sym!("XPeekEvent"),
                x_sync: sym!("XSync"),
                x_set_error_handler: sym!("XSetErrorHandler"),
                x_connection_number: sym!("XConnectionNumber"),
            })
        });

        res.as_ref()
            .map_err(|msg| GlobalShortcutError::BackendUnavailable(msg.clone()))
    }

    fn with_x11_error_trap(api: &X11Api, dpy: *mut Display, f: impl FnOnce()) -> u8 {
        struct TrapRestore<'a> {
            api: &'a X11Api,
            prev: XErrorHandler,
        }

        impl Drop for TrapRestore<'_> {
            fn drop(&mut self) {
                ACTIVE_TRAP_DISPLAY.store(null_mut(), Ordering::Release);
                unsafe {
                    (self.api.x_set_error_handler)(self.prev);
                }
                PREV_X11_ERROR_HANDLER.store(null_mut(), Ordering::Release);
            }
        }

        let _guard = lock(&X11_ERROR_LOCK);
        X11_TRAPPED_ERROR.store(0, Ordering::SeqCst);
        ACTIVE_TRAP_DISPLAY.store(dpy, Ordering::Release);
        PREV_X11_ERROR_HANDLER.store(null_mut(), Ordering::Release);
        unsafe {
            let prev = (api.x_set_error_handler)(Some(trap_x11_error));
            let prev_ptr = prev.map_or(null_mut(), |func| func as *mut c_void);
            PREV_X11_ERROR_HANDLER.store(prev_ptr, Ordering::Release);
            let _restore = TrapRestore { api, prev };
            f();
            (api.x_sync)(dpy, 0);
            X11_TRAPPED_ERROR.load(Ordering::SeqCst)
        }
    }

    fn set_nonblocking_cloexec(fd: c_int) {
        unsafe {
            let _ = fcntl(fd, F_SETFD, FD_CLOEXEC);
            let flags = fcntl(fd, F_GETFL);
            if flags >= 0 {
                let _ = fcntl(fd, F_SETFL, flags | O_NONBLOCK);
            }
        }
    }

    enum Cmd {
        Register(Shortcut, mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        Unregister(Shortcut, mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        UnregisterAll(mpsc::SyncSender<Result<(), GlobalShortcutError>>),
        Shutdown,
    }

    pub(super) struct LinuxX11Backend {
        wake_write_fd: c_int,
        cmd_tx: mpsc::Sender<Cmd>,
        thread: Option<JoinHandle<()>>,
    }

    impl LinuxX11Backend {
        pub fn start(
            event_tx: mpsc::Sender<(u32, ShortcutState)>,
        ) -> Result<Self, GlobalShortcutError> {
            let api = load_x11_api()?;

            let mut fds = [0 as c_int; 2];
            if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
                return Err(GlobalShortcutError::PlatformFailure(
                    "pipe() failed for X11 wakeup channel".into(),
                ));
            }
            let (read_fd, write_fd) = (fds[0], fds[1]);
            set_nonblocking_cloexec(read_fd);
            set_nonblocking_cloexec(write_fd);

            let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
            let (ready_tx, ready_rx) =
                mpsc::sync_channel::<Result<(), GlobalShortcutError>>(1);

            let thread = match thread::Builder::new()
                .name("automater-hotkey-x11".into())
                .spawn(move || x11_loop(api, read_fd, cmd_rx, ready_tx, event_tx))
            {
                Ok(handle) => handle,
                Err(err) => {
                    unsafe {
                        let _ = close(read_fd);
                        let _ = close(write_fd);
                    }
                    return Err(GlobalShortcutError::PlatformFailure(format!(
                        "spawn X11 hotkey thread: {err}"
                    )));
                }
            };

            match ready_rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    wake_write_fd: write_fd,
                    cmd_tx,
                    thread: Some(thread),
                }),
                Ok(Err(err)) => {
                    let _ = thread.join();
                    unsafe {
                        let _ = close(write_fd);
                    }
                    Err(err)
                }
                Err(_) => {
                    let _ = thread.join();
                    unsafe {
                        let _ = close(write_fd);
                    }
                    Err(GlobalShortcutError::BackendUnavailable(
                        "X11 hotkey thread terminated during startup".into(),
                    ))
                }
            }
        }

        fn wake(&self) {
            let byte: u8 = 1;
            unsafe {
                let _ = write(self.wake_write_fd, &byte as *const u8 as *const c_void, 1);
            }
        }

        fn send_sync(
            &self,
            make_cmd: impl FnOnce(mpsc::SyncSender<Result<(), GlobalShortcutError>>) -> Cmd,
        ) -> Result<(), GlobalShortcutError> {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.cmd_tx.send(make_cmd(reply_tx)).map_err(|_| {
                GlobalShortcutError::BackendUnavailable("X11 hotkey thread stopped".into())
            })?;
            self.wake();
            reply_rx.recv().map_err(|_| {
                GlobalShortcutError::BackendUnavailable("X11 hotkey thread dropped reply".into())
            })?
        }
    }

    impl PlatformBackend for LinuxX11Backend {
        fn register(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            self.send_sync(|reply| Cmd::Register(shortcut, reply))
        }

        fn unregister(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            self.send_sync(|reply| Cmd::Unregister(shortcut, reply))
        }

        fn unregister_all(&mut self) -> Result<(), GlobalShortcutError> {
            self.send_sync(Cmd::UnregisterAll)
        }
    }

    impl Drop for LinuxX11Backend {
        fn drop(&mut self) {
            let _ = self.cmd_tx.send(Cmd::Shutdown);
            self.wake();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            unsafe {
                let _ = close(self.wake_write_fd);
            }
        }
    }

    #[derive(Clone, Copy)]
    struct GrabEntry {
        shortcut: Shortcut,
        keycode: u8,
        mods_mask: c_uint,
    }

    fn ungrab_entry(api: &X11Api, dpy: *mut Display, root: c_ulong, entry: GrabEntry) {
        let _ = with_x11_error_trap(api, dpy, || {
            for mask in x11_keymap::lock_combinations(entry.mods_mask) {
                unsafe {
                    (api.x_ungrab_key)(dpy, c_int::from(entry.keycode), mask, root);
                }
            }
        });
    }

    fn x11_loop(
        api: &'static X11Api,
        read_fd: c_int,
        cmd_rx: mpsc::Receiver<Cmd>,
        ready_tx: mpsc::SyncSender<Result<(), GlobalShortcutError>>,
        event_tx: mpsc::Sender<(u32, ShortcutState)>,
    ) {
        let dpy = unsafe { (api.x_open_display)(null()) };
        if dpy.is_null() {
            unsafe {
                let _ = close(read_fd);
            }
            let _ = ready_tx.send(Err(GlobalShortcutError::BackendUnavailable(
                "X11 display unavailable".into(),
            )));
            return;
        }

        let root = unsafe { (api.x_default_root_window)(dpy) };
        let x11_fd = unsafe { (api.x_connection_number)(dpy) };
        if ready_tx.send(Ok(())).is_err() {
            unsafe {
                (api.x_close_display)(dpy);
                let _ = close(read_fd);
            }
            return;
        }

        let mut by_id: HashMap<u32, GrabEntry> = HashMap::new();
        let mut by_key_mods: HashMap<(u8, c_uint), u32> = HashMap::new();
        // Tracks which shortcut ID is currently pressed per X11 keycode so releasing
        // a modifier slightly before releasing the trigger key still emits `Released`,
        // and repeated `KeyPress` events while held are deduplicated.
        let mut active_by_keycode: HashMap<u8, u32> = HashMap::new();

        loop {
            // 1. Drain pending control commands.
            let mut should_quit = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    Cmd::Register(shortcut, reply) => {
                        let res = (|| {
                            let keysym = x11_keymap::code_to_x11_keysym(shortcut.key)
                                .ok_or(GlobalShortcutError::UnsupportedKey(shortcut.key))?;
                            let keycode = unsafe { (api.x_keysym_to_keycode)(dpy, keysym) };
                            if keycode == 0 {
                                return Err(GlobalShortcutError::UnsupportedKey(shortcut.key));
                            }
                            let mods_mask = x11_keymap::mods_to_x11_mask(shortcut.mods);
                            if by_key_mods.contains_key(&(keycode, mods_mask)) {
                                return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
                            }

                            let err = with_x11_error_trap(api, dpy, || {
                                for mask in x11_keymap::lock_combinations(mods_mask) {
                                    unsafe {
                                        (api.x_grab_key)(
                                            dpy,
                                            c_int::from(keycode),
                                            mask,
                                            root,
                                            1, // owner_events = True
                                            GRAB_MODE_ASYNC,
                                            GRAB_MODE_ASYNC,
                                        );
                                    }
                                }
                            });

                            let entry = GrabEntry {
                                shortcut,
                                keycode,
                                mods_mask,
                            };
                            if err != 0 {
                                ungrab_entry(api, dpy, root, entry);
                                if err == BAD_ACCESS {
                                    return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
                                }
                                return Err(GlobalShortcutError::PlatformFailure(format!(
                                    "XGrabKey failed with X11 error code {err}"
                                )));
                            }

                            let sid = shortcut.id();
                            by_id.insert(sid, entry);
                            by_key_mods.insert((keycode, mods_mask), sid);
                            Ok(())
                        })();
                        let _ = reply.send(res);
                    }
                    Cmd::Unregister(shortcut, reply) => {
                        let sid = shortcut.id();
                        if let Some(entry) = by_id.remove(&sid) {
                            by_key_mods.remove(&(entry.keycode, entry.mods_mask));
                            if active_by_keycode.get(&entry.keycode) == Some(&sid) {
                                active_by_keycode.remove(&entry.keycode);
                            }
                            ungrab_entry(api, dpy, root, entry);
                        }
                        let _ = reply.send(Ok(()));
                    }
                    Cmd::UnregisterAll(reply) => {
                        for (_, entry) in by_id.drain() {
                            ungrab_entry(api, dpy, root, entry);
                        }
                        by_key_mods.clear();
                        active_by_keycode.clear();
                        let _ = reply.send(Ok(()));
                    }
                    Cmd::Shutdown => {
                        should_quit = true;
                        break;
                    }
                }
            }

            if should_quit {
                break;
            }

            // 2. Drain all queued X11 events BEFORE calling `poll()`, because Xlib
            //    buffers events in user space after reading from the socket.
            while unsafe { (api.x_pending)(dpy) } > 0 {
                let mut ev = XEvent { pad: [0; 24] };
                unsafe {
                    (api.x_next_event)(dpy, &mut ev);
                }
                let ev_type = unsafe { ev.type_ };
                if ev_type == KEY_PRESS {
                    let xkey = unsafe { ev.xkey };
                    let keycode = xkey.keycode as u8;
                    if active_by_keycode.contains_key(&keycode) {
                        continue;
                    }
                    let clean_mods = xkey.state & x11_keymap::RELEVANT_MODS_MASK;
                    if let Some(&sid) = by_key_mods.get(&(keycode, clean_mods)) {
                        if let Some(entry) = by_id.get(&sid) {
                            active_by_keycode.insert(keycode, entry.shortcut.id());
                            let _ = event_tx.send((entry.shortcut.id(), ShortcutState::Pressed));
                        }
                    }
                } else if ev_type == KEY_RELEASE {
                    let xkey = unsafe { ev.xkey };
                    let keycode = xkey.keycode as u8;

                    // Suppress X11 auto-repeat pairs (`KeyRelease` immediately followed by
                    // `KeyPress` of the same keycode and timestamp).
                    if unsafe { (api.x_pending)(dpy) } > 0 {
                        let mut next_ev = XEvent { pad: [0; 24] };
                        unsafe {
                            (api.x_peek_event)(dpy, &mut next_ev);
                        }
                        if unsafe { next_ev.type_ } == KEY_PRESS {
                            let next_key = unsafe { next_ev.xkey };
                            if next_key.keycode == xkey.keycode
                                && next_key.time.wrapping_sub(xkey.time) < 5
                            {
                                // Consume the paired synthetic KeyPress and ignore both edges.
                                unsafe {
                                    (api.x_next_event)(dpy, &mut next_ev);
                                }
                                continue;
                            }
                        }
                    }

                    let matched_sid = active_by_keycode.remove(&keycode).or_else(|| {
                        let clean_mods = xkey.state & x11_keymap::RELEVANT_MODS_MASK;
                        by_key_mods.get(&(keycode, clean_mods)).copied()
                    });
                    if let Some(sid) = matched_sid {
                        let _ = event_tx.send((sid, ShortcutState::Released));
                    }
                }
            }

            // 3. Block until either the X11 socket or our wakeup pipe becomes readable.
            let mut pollfds = [
                PollFd {
                    fd: x11_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: read_fd,
                    events: POLLIN,
                    revents: 0,
                },
            ];
            let ready = unsafe { poll(pollfds.as_mut_ptr(), 2, -1) };
            if ready > 0 && (pollfds[1].revents & POLLIN) != 0 {
                let mut drain = [0u8; 64];
                while unsafe { read(read_fd, drain.as_mut_ptr() as *mut c_void, drain.len()) } > 0
                {
                }
            }
        }

        for (_, entry) in by_id.drain() {
            ungrab_entry(api, dpy, root, entry);
        }
        unsafe {
            (api.x_close_display)(dpy);
            let _ = close(read_fd);
        }
    }

    #[cfg(test)]
    pub(super) fn probe_x11_symbols_and_null_display() -> Result<(), GlobalShortcutError> {
        let api = load_x11_api()?;
        // Verify calling `XOpenDisplay` on a malformed display name returns null immediately without network I/O.
        let dpy = unsafe { (api.x_open_display)(c"invalid::display".as_ptr()) };
        if !dpy.is_null() {
            unsafe {
                (api.x_close_display)(dpy);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn test_x11_error_trap_filters_by_display_and_forwards_others() {
        static FORWARDED_CODE: AtomicU8 = AtomicU8::new(0);
        static FORWARDED_DPY: AtomicPtr<Display> = AtomicPtr::new(null_mut());

        unsafe extern "C" fn prev_handler(dpy: *mut Display, err: *mut XErrorEvent) -> c_int {
            FORWARDED_DPY.store(dpy, Ordering::SeqCst);
            if !err.is_null() {
                FORWARDED_CODE.store(unsafe { (*err).error_code }, Ordering::SeqCst);
            }
            42
        }

        let _guard = lock(&X11_ERROR_LOCK);
        let mut fake_hotkey_dpy: usize = 0;
        let mut fake_gtk_dpy: usize = 0;
        let hotkey_dpy = (&mut fake_hotkey_dpy as *mut usize).cast::<Display>();
        let gtk_dpy = (&mut fake_gtk_dpy as *mut usize).cast::<Display>();

        X11_TRAPPED_ERROR.store(0, Ordering::SeqCst);
        FORWARDED_CODE.store(0, Ordering::SeqCst);
        FORWARDED_DPY.store(null_mut(), Ordering::SeqCst);
        ACTIVE_TRAP_DISPLAY.store(hotkey_dpy, Ordering::Release);
        PREV_X11_ERROR_HANDLER.store(prev_handler as *mut c_void, Ordering::Release);

        let mut gtk_ev = XErrorEvent {
            type_: 0,
            display: gtk_dpy,
            resourceid: 0,
            serial: 1,
            error_code: 3, // BadWindow on unrelated GTK/GDK display
            request_code: 0,
            minor_code: 0,
        };
        let rc_other = unsafe { trap_x11_error(gtk_dpy, &mut gtk_ev) };
        assert_eq!(rc_other, 42);
        assert_eq!(FORWARDED_DPY.load(Ordering::SeqCst), gtk_dpy);
        assert_eq!(FORWARDED_CODE.load(Ordering::SeqCst), 3);
        assert_eq!(X11_TRAPPED_ERROR.load(Ordering::SeqCst), 0);

        let mut hotkey_ev = XErrorEvent {
            type_: 0,
            display: hotkey_dpy,
            resourceid: 0,
            serial: 2,
            error_code: BAD_ACCESS,
            request_code: 0,
            minor_code: 0,
        };
        let rc_self = unsafe { trap_x11_error(hotkey_dpy, &mut hotkey_ev) };
        assert_eq!(rc_self, 0);
        assert_eq!(X11_TRAPPED_ERROR.load(Ordering::SeqCst), BAD_ACCESS);
        // Unrelated previous handler must NOT have been invoked for our hotkey display.
        assert_eq!(FORWARDED_CODE.load(Ordering::SeqCst), 3);

        ACTIVE_TRAP_DISPLAY.store(null_mut(), Ordering::Release);
        PREV_X11_ERROR_HANDLER.store(null_mut(), Ordering::Release);
        X11_TRAPPED_ERROR.store(0, Ordering::SeqCst);
    }
}

// ============================================================================
// macOS Backend (Carbon `RegisterEventHotKey` + `kEventClassKeyboard`)
// ============================================================================

#[cfg(target_os = "macos")]
mod macos_backend {
    use super::{lock, macos_keymap, GlobalShortcutError, PlatformBackend};
    use crate::shortcut::{Shortcut, ShortcutState};
    use std::collections::HashMap;
    use std::ffi::{c_int, c_ulong, c_void};
    use std::mem::size_of;
    use std::panic::{self, AssertUnwindSafe};
    use std::ptr::{addr_of_mut, null_mut};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;

    type OSStatus = i32;
    type EventTargetRef = *mut c_void;
    type EventHandlerRef = *mut c_void;
    type EventHandlerCallRef = *mut c_void;
    type EventRef = *mut c_void;
    type EventHotKeyRef = *mut c_void;

    type EventHandlerUPP = Option<
        unsafe extern "C" fn(
            in_handler_call_ref: EventHandlerCallRef,
            in_event: EventRef,
            in_user_data: *mut c_void,
        ) -> OSStatus,
    >;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventTypeSpec {
        event_class: u32,
        event_kind: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct EventHotKeyID {
        signature: u32,
        id: u32,
    }

    const NO_ERR: OSStatus = 0;
    const EVENT_NOT_HANDLED_ERR: OSStatus = -9874;
    const EVENT_HOT_KEY_EXISTS_ERR: OSStatus = -9878;

    const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
    const K_EVENT_HOT_KEY_RELEASED: u32 = 6;
    const K_EVENT_PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
    const TYPE_EVENT_HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");

    // libSystem / Grand Central Dispatch symbols linked into every macOS process.
    extern "C" {
        fn pthread_main_np() -> c_int;
        static mut _dispatch_main_q: c_void;
        fn dispatch_sync_f(
            queue: *mut c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
        fn dispatch_async_f(
            queue: *mut c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    #[inline]
    fn dispatch_get_main_queue() -> *mut c_void {
        addr_of_mut!(_dispatch_main_q)
    }

    #[inline]
    pub(super) fn is_main_thread() -> bool {
        unsafe { pthread_main_np() != 0 }
    }

    /// Executes `f` synchronously on the macOS main queue/thread.
    ///
    /// Runs inline when already on the main thread (avoiding libdispatch self-deadlock),
    /// and otherwise marshals onto `_dispatch_main_q` via `dispatch_sync_f`, safely
    /// catching and re-throwing any Rust panic across the C FFI boundary.
    pub(super) fn run_on_main_sync<F, R>(f: F) -> R
    where
        F: FnOnce() -> R + Send,
        R: Send,
    {
        if is_main_thread() {
            return f();
        }

        struct SyncCall<F, R> {
            func: Option<F>,
            result: Option<thread::Result<R>>,
        }

        extern "C" fn sync_trampoline<F, R>(ctx: *mut c_void)
        where
            F: FnOnce() -> R + Send,
            R: Send,
        {
            if ctx.is_null() {
                return;
            }
            // SAFETY: `dispatch_sync_f` blocks the caller until this trampoline returns,
            // guaranteeing exclusive access to the caller's stack-allocated `SyncCall`.
            let call = unsafe { &mut *(ctx as *mut SyncCall<F, R>) };
            if let Some(func) = call.func.take() {
                call.result = Some(panic::catch_unwind(AssertUnwindSafe(func)));
            }
        }

        let mut call = SyncCall {
            func: Some(f),
            result: None,
        };
        unsafe {
            dispatch_sync_f(
                dispatch_get_main_queue(),
                (&mut call as *mut SyncCall<F, R>).cast::<c_void>(),
                sync_trampoline::<F, R>,
            );
        }

        match call
            .result
            .expect("macOS main queue synchronous dispatch did not execute")
        {
            Ok(value) => value,
            Err(payload) => panic::resume_unwind(payload),
        }
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn GetApplicationEventTarget() -> EventTargetRef;
        fn InstallEventHandler(
            in_target: EventTargetRef,
            in_handler: EventHandlerUPP,
            in_num_types: c_ulong,
            in_list: *const EventTypeSpec,
            in_user_data: *mut c_void,
            out_ref: *mut EventHandlerRef,
        ) -> OSStatus;
        fn RemoveEventHandler(in_handler_ref: EventHandlerRef) -> OSStatus;
        fn RegisterEventHotKey(
            in_hot_key_code: u32,
            in_hot_key_modifiers: u32,
            in_hot_key_id: EventHotKeyID,
            in_target: EventTargetRef,
            in_options: u32,
            out_ref: *mut EventHotKeyRef,
        ) -> OSStatus;
        fn UnregisterEventHotKey(in_hot_key: EventHotKeyRef) -> OSStatus;
        fn GetEventParameter(
            in_event: EventRef,
            in_name: u32,
            in_desired_type: u32,
            out_actual_type: *mut u32,
            in_buffer_size: c_ulong,
            out_actual_size: *mut c_ulong,
            out_data: *mut c_void,
        ) -> OSStatus;
        fn GetEventKind(in_event: EventRef) -> u32;
    }

    static NEXT_SIGNATURE: AtomicU32 = AtomicU32::new(1);

    type SharedEventTx = Arc<Mutex<Option<mpsc::Sender<(u32, ShortcutState)>>>>;

    struct CallbackContext {
        signature: u32,
        event_tx: SharedEventTx,
    }

    struct SendPtr(*mut c_void);
    // SAFETY: Carbon hotkey/handler/target refs are only passed to HIToolbox APIs on the
    // macOS main queue/thread and serialized under `ManagerInner.runtime`'s mutex.
    unsafe impl Send for SendPtr {}

    impl SendPtr {
        #[inline]
        fn as_raw(&self) -> *mut c_void {
            self.0
        }
    }

    struct SendCtxPtr(*mut CallbackContext);
    // SAFETY: `CallbackContext` is freed strictly on the macOS main queue/thread after
    // `RemoveEventHandler` completes, ensuring no concurrent `carbon_hotkey_handler` exists.
    unsafe impl Send for SendCtxPtr {}

    struct CarbonCleanup {
        hotkeys: Vec<SendPtr>,
        handler_ref: SendPtr,
        ctx_ptr: SendCtxPtr,
    }

    impl CarbonCleanup {
        /// Must only be invoked on the macOS main thread/queue.
        unsafe fn execute_on_main(self) {
            for hk_ref in self.hotkeys {
                if !hk_ref.0.is_null() {
                    let _ = UnregisterEventHotKey(hk_ref.0);
                }
            }
            if !self.handler_ref.0.is_null() {
                let _ = RemoveEventHandler(self.handler_ref.0);
            }
            if !self.ctx_ptr.0.is_null() {
                drop(Box::from_raw(self.ctx_ptr.0));
            }
        }
    }

    extern "C" fn carbon_cleanup_trampoline(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        let cleanup = unsafe { Box::from_raw(ctx as *mut CarbonCleanup) };
        let _ = panic::catch_unwind(AssertUnwindSafe(move || unsafe {
            cleanup.execute_on_main();
        }));
    }

    unsafe extern "C" fn carbon_hotkey_handler(
        _call_ref: EventHandlerCallRef,
        event: EventRef,
        user_data: *mut c_void,
    ) -> OSStatus {
        if event.is_null() || user_data.is_null() {
            return EVENT_NOT_HANDLED_ERR;
        }
        let ctx = unsafe { &*(user_data as *const CallbackContext) };
        let mut hk_id = EventHotKeyID::default();
        let status = unsafe {
            GetEventParameter(
                event,
                K_EVENT_PARAM_DIRECT_OBJECT,
                TYPE_EVENT_HOT_KEY_ID,
                null_mut(),
                size_of::<EventHotKeyID>() as c_ulong,
                null_mut(),
                &mut hk_id as *mut EventHotKeyID as *mut c_void,
            )
        };
        if status != NO_ERR || hk_id.signature != ctx.signature {
            return EVENT_NOT_HANDLED_ERR;
        }

        let state = match unsafe { GetEventKind(event) } {
            K_EVENT_HOT_KEY_PRESSED => ShortcutState::Pressed,
            K_EVENT_HOT_KEY_RELEASED => ShortcutState::Released,
            _ => return EVENT_NOT_HANDLED_ERR,
        };
        if let Some(tx) = lock(&ctx.event_tx).as_ref() {
            let _ = tx.send((hk_id.id, state));
        }
        NO_ERR
    }

    pub(super) struct CarbonBackend {
        signature: u32,
        target: SendPtr,
        handler_ref: SendPtr,
        ctx_ptr: SendCtxPtr,
        event_tx: SharedEventTx,
        registered: HashMap<u32, SendPtr>,
    }

    impl CarbonBackend {
        pub fn start(
            event_tx: mpsc::Sender<(u32, ShortcutState)>,
        ) -> Result<Self, GlobalShortcutError> {
            let seq = NEXT_SIGNATURE.fetch_add(1, Ordering::Relaxed) & 0xFFFF;
            let signature = 0x414D_0000 | seq; // 'AM\0\0' | seq
            let shared_tx: SharedEventTx = Arc::new(Mutex::new(Some(event_tx)));
            let ctx_ptr = SendCtxPtr(Box::into_raw(Box::new(CallbackContext {
                signature,
                event_tx: Arc::clone(&shared_tx),
            })));

            let (target, handler_ref, ctx_ptr) = run_on_main_sync(move || {
                let target = unsafe { GetApplicationEventTarget() };
                if target.is_null() {
                    unsafe {
                        drop(Box::from_raw(ctx_ptr.0));
                    }
                    return Err(GlobalShortcutError::BackendUnavailable(
                        "Carbon GetApplicationEventTarget returned null".into(),
                    ));
                }

                let specs = [
                    EventTypeSpec {
                        event_class: K_EVENT_CLASS_KEYBOARD,
                        event_kind: K_EVENT_HOT_KEY_PRESSED,
                    },
                    EventTypeSpec {
                        event_class: K_EVENT_CLASS_KEYBOARD,
                        event_kind: K_EVENT_HOT_KEY_RELEASED,
                    },
                ];

                let mut handler_ref: EventHandlerRef = null_mut();
                let status = unsafe {
                    InstallEventHandler(
                        target,
                        Some(carbon_hotkey_handler),
                        specs.len() as c_ulong,
                        specs.as_ptr(),
                        ctx_ptr.0 as *mut c_void,
                        &mut handler_ref,
                    )
                };
                if status != NO_ERR || handler_ref.is_null() {
                    unsafe {
                        drop(Box::from_raw(ctx_ptr.0));
                    }
                    return Err(GlobalShortcutError::BackendUnavailable(format!(
                        "Carbon InstallEventHandler failed (OSStatus {status})"
                    )));
                }

                Ok((SendPtr(target), SendPtr(handler_ref), ctx_ptr))
            })?;

            Ok(Self {
                signature,
                target,
                handler_ref,
                ctx_ptr,
                event_tx: shared_tx,
                registered: HashMap::new(),
            })
        }
    }

    impl PlatformBackend for CarbonBackend {
        fn register(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            let vk = macos_keymap::code_to_carbon_vk(shortcut.key)
                .ok_or(GlobalShortcutError::UnsupportedKey(shortcut.key))?;
            let mods = macos_keymap::mods_to_carbon_flags(shortcut.mods);
            let sid = shortcut.id();
            let hk_id = EventHotKeyID {
                signature: self.signature,
                id: sid,
            };
            let target = SendPtr(self.target.0);
            let hk_ref = run_on_main_sync(move || {
                let mut hk_ref: EventHotKeyRef = null_mut();
                let status = unsafe {
                    RegisterEventHotKey(vk, mods, hk_id, target.as_raw(), 0, &mut hk_ref)
                };
                if status == EVENT_HOT_KEY_EXISTS_ERR {
                    return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
                }
                if status != NO_ERR || hk_ref.is_null() {
                    return Err(GlobalShortcutError::PlatformFailure(format!(
                        "Carbon RegisterEventHotKey failed (OSStatus {status})"
                    )));
                }
                Ok(SendPtr(hk_ref))
            })?;
            self.registered.insert(sid, hk_ref);
            Ok(())
        }

        fn unregister(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            if let Some(hk_ref) = self.registered.remove(&shortcut.id()) {
                run_on_main_sync(move || unsafe {
                    let _ = UnregisterEventHotKey(hk_ref.as_raw());
                });
            }
            Ok(())
        }

        fn unregister_all(&mut self) -> Result<(), GlobalShortcutError> {
            let refs: Vec<SendPtr> = self.registered.drain().map(|(_, hk)| hk).collect();
            if !refs.is_empty() {
                run_on_main_sync(move || {
                    for hk_ref in refs {
                        unsafe {
                            let _ = UnregisterEventHotKey(hk_ref.0);
                        }
                    }
                });
            }
            Ok(())
        }
    }

    impl Drop for CarbonBackend {
        fn drop(&mut self) {
            // Release the event channel immediately so the dispatcher thread can exit
            // without waiting on the macOS main queue if dropped off-main-thread.
            *lock(&self.event_tx) = None;

            let cleanup = CarbonCleanup {
                hotkeys: self.registered.drain().map(|(_, hk)| hk).collect(),
                handler_ref: SendPtr(std::mem::replace(&mut self.handler_ref.0, null_mut())),
                ctx_ptr: SendCtxPtr(std::mem::replace(&mut self.ctx_ptr.0, null_mut())),
            };
            if cleanup.hotkeys.is_empty()
                && cleanup.handler_ref.0.is_null()
                && cleanup.ctx_ptr.0.is_null()
            {
                return;
            }
            if is_main_thread() {
                unsafe {
                    cleanup.execute_on_main();
                }
            } else {
                // Marshal cleanup asynchronously onto the main queue so it runs strictly
                // after any in-flight `carbon_hotkey_handler`, preventing both deadlock
                // and use-after-free of `ctx_ptr`.
                let cleanup_ptr = Box::into_raw(Box::new(cleanup)).cast::<c_void>();
                unsafe {
                    dispatch_async_f(
                        dispatch_get_main_queue(),
                        cleanup_ptr,
                        carbon_cleanup_trampoline,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcut::Modifiers;
    use std::collections::HashSet;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[derive(Default)]
    struct MockBackendShared {
        registered: Mutex<HashSet<u32>>,
        os_taken: Mutex<HashSet<u32>>,
        event_tx: Mutex<Option<mpsc::Sender<(u32, ShortcutState)>>>,
        started_count: AtomicUsize,
    }

    impl MockBackendShared {
        fn emit(&self, shortcut: Shortcut, state: ShortcutState) {
            if let Some(tx) = lock(&self.event_tx).as_ref() {
                tx.send((shortcut.id(), state)).expect("send mock event");
            }
        }
    }

    struct MockBackend {
        shared: Arc<MockBackendShared>,
    }

    impl Drop for MockBackend {
        fn drop(&mut self) {
            lock(&self.shared.registered).clear();
            *lock(&self.shared.event_tx) = None;
        }
    }

    impl PlatformBackend for MockBackend {
        fn register(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            if shortcut.key == Code::Fn {
                return Err(GlobalShortcutError::UnsupportedKey(Code::Fn));
            }
            if lock(&self.shared.os_taken).contains(&shortcut.id()) {
                return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
            }
            if !lock(&self.shared.registered).insert(shortcut.id()) {
                return Err(GlobalShortcutError::AlreadyRegistered(shortcut));
            }
            Ok(())
        }

        fn unregister(&mut self, shortcut: Shortcut) -> Result<(), GlobalShortcutError> {
            lock(&self.shared.registered).remove(&shortcut.id());
            Ok(())
        }

        fn unregister_all(&mut self) -> Result<(), GlobalShortcutError> {
            lock(&self.shared.registered).clear();
            Ok(())
        }
    }

    fn mock_manager(
        global_handler: Option<HandlerFn>,
    ) -> (GlobalShortcutManager, Arc<MockBackendShared>) {
        let shared = Arc::new(MockBackendShared::default());
        let shared_for_factory = Arc::clone(&shared);
        let mgr = GlobalShortcutManager::with_test_backend(
            global_handler,
            Box::new(move |tx| {
                shared_for_factory
                    .started_count
                    .fetch_add(1, Ordering::SeqCst);
                *lock(&shared_for_factory.event_tx) = Some(tx);
                Ok(Box::new(MockBackend {
                    shared: Arc::clone(&shared_for_factory),
                }))
            }),
        );
        (mgr, shared)
    }

    #[test]
    fn backend_starts_lazily_only_on_first_register_or_on_shortcut() {
        let (mgr, shared) = mock_manager(None);
        assert_eq!(shared.started_count.load(Ordering::SeqCst), 0);
        assert!(!mgr.is_registered("Ctrl+Alt+Space"));
        assert!(!mgr.is_registered("not-a-valid-shortcut++"));
        assert_eq!(mgr.unregister("Ctrl+Alt+Space"), Ok(()));
        assert_eq!(mgr.unregister_all(), Ok(()));
        // Invalid parse fails before touching backend too:
        assert!(matches!(
            mgr.register("Ctrl+Super"),
            Err(GlobalShortcutError::Parse(_))
        ));
        assert_eq!(shared.started_count.load(Ordering::SeqCst), 0);

        // First valid registration starts the backend exactly once.
        mgr.register("Ctrl+Alt+Space").unwrap();
        assert_eq!(shared.started_count.load(Ordering::SeqCst), 1);
        mgr.register("Ctrl+Shift+K").unwrap();
        assert_eq!(shared.started_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn tracks_registration_conflicts_and_unregistration_cleanly() {
        let (mgr, shared) = mock_manager(None);
        let space = Shortcut::from_str("Ctrl+Alt+Space").unwrap();

        mgr.register("Ctrl+Alt+Space").unwrap();
        assert!(mgr.is_registered(space));
        assert!(mgr.is_registered("control+alt+space"));
        assert!(lock(&shared.registered).contains(&space.id()));

        // Duplicate registration via different alias or via `on_shortcut` conflicts.
        let dup1 = mgr.register("control+alt+space").unwrap_err();
        assert_eq!(dup1, GlobalShortcutError::AlreadyRegistered(space));
        assert!(dup1
            .to_string()
            .to_ascii_lowercase()
            .contains("already registered"));

        let dup2 = mgr
            .on_shortcut(space, |_sc, _ev| {})
            .unwrap_err();
        assert_eq!(dup2, GlobalShortcutError::AlreadyRegistered(space));

        // OS-level conflict from another process rolls back cleanly without marking registered.
        let f9 = Shortcut::from_str("Win+F9").unwrap();
        lock(&shared.os_taken).insert(f9.id());
        let os_conflict = mgr.register("Super+F9").unwrap_err();
        assert_eq!(os_conflict, GlobalShortcutError::AlreadyRegistered(f9));
        assert!(!mgr.is_registered(f9));

        // Unsupported key rolls back cleanly too.
        assert_eq!(
            mgr.register("Ctrl+Fn"),
            Err(GlobalShortcutError::UnsupportedKey(Code::Fn))
        );
        assert!(!mgr.is_registered("Ctrl+Fn"));

        // Unregister frees the slot for re-registration.
        mgr.unregister("Alt+Control+Space").unwrap();
        assert!(!mgr.is_registered(space));
        assert!(!lock(&shared.registered).contains(&space.id()));

        mgr.register(space).unwrap();
        mgr.register("Ctrl+Shift+L").unwrap();
        assert!(mgr.is_registered(space));
        assert!(mgr.is_registered("Ctrl+Shift+L"));

        mgr.unregister_all().unwrap();
        assert!(!mgr.is_registered(space));
        assert!(!mgr.is_registered("Ctrl+Shift+L"));
        assert!(lock(&shared.registered).is_empty());
    }

    #[test]
    fn register_multiple_rolls_back_on_conflict() {
        let (mgr, _shared) = mock_manager(None);
        mgr.register("Ctrl+Shift+2").unwrap();

        let res = mgr.register_multiple(["Ctrl+Shift+1", "Ctrl+Shift+2", "Ctrl+Shift+3"]);
        assert!(matches!(res, Err(GlobalShortcutError::AlreadyRegistered(_))));
        assert!(!mgr.is_registered("Ctrl+Shift+1"));
        assert!(mgr.is_registered("Ctrl+Shift+2"));
        assert!(!mgr.is_registered("Ctrl+Shift+3"));
    }

    #[test]
    fn dispatches_global_and_per_shortcut_handlers_independently_and_allows_reentrant_calls() {
        let (global_tx, global_rx) = mpsc::channel::<(Shortcut, ShortcutEvent)>();
        let (per_tx, per_rx) = mpsc::channel::<(Shortcut, ShortcutEvent)>();

        let (mgr, shared) = mock_manager(Some(Arc::new(move |sc, ev| {
            let _ = global_tx.send((sc, ev));
        })));

        let voice_sc = Shortcut::from_str("Ctrl+Alt+Space").unwrap();
        let cam_sc = Shortcut::from_str("Ctrl+Shift+L").unwrap();

        mgr.register(voice_sc).unwrap();

        // Re-entrant manager call inside per-shortcut callback must never deadlock!
        let mgr_in_cb = mgr.clone();
        mgr.on_shortcut(cam_sc, move |sc, ev| {
            assert!(mgr_in_cb.is_registered(sc));
            if ev.state == ShortcutState::Released {
                mgr_in_cb.unregister(sc).unwrap();
            }
            let _ = per_tx.send((sc, ev));
        })
        .unwrap();

        shared.emit(voice_sc, ShortcutState::Pressed);
        shared.emit(voice_sc, ShortcutState::Released);
        shared.emit(cam_sc, ShortcutState::Pressed);
        shared.emit(cam_sc, ShortcutState::Released);

        let g1 = global_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let g2 = global_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(g1, (voice_sc, ShortcutEvent { id: voice_sc.id(), state: ShortcutState::Pressed }));
        assert_eq!(g2, (voice_sc, ShortcutEvent { id: voice_sc.id(), state: ShortcutState::Released }));
        assert_eq!(g1.1.id(), voice_sc.id());

        let p1 = per_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let p2 = per_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(p1, (cam_sc, ShortcutEvent { id: cam_sc.id(), state: ShortcutState::Pressed }));
        assert_eq!(p2, (cam_sc, ShortcutEvent { id: cam_sc.id(), state: ShortcutState::Released }));

        // Global handler did NOT receive per-shortcut `cam_sc` events:
        assert!(global_rx.try_recv().is_err());
        // And the re-entrant `unregister` inside `cam_sc`'s `Released` handler unregistered it:
        assert!(!mgr.is_registered(cam_sc));
    }

    #[test]
    fn cross_platform_keymaps_cover_all_mini_and_standard_keys() {
        let names = [
            "Backquote", "Backslash", "BracketLeft", "BracketRight", "Pause", "Comma", "Equal",
            "Minus", "Period", "Quote", "Semicolon", "Slash", "Backspace", "CapsLock", "Enter",
            "Space", "Tab", "Delete", "End", "Home", "Insert", "PageDown", "PageUp",
            "PrintScreen", "ScrollLock", "ArrowDown", "ArrowLeft", "ArrowRight", "ArrowUp",
            "NumLock", "NumpadAdd", "NumpadDecimal", "NumpadDivide", "NumpadEnter", "NumpadEqual",
            "NumpadMultiply", "NumpadSubtract", "Escape", "AudioVolumeDown", "AudioVolumeUp",
            "AudioVolumeMute", "MediaPlay", "MediaPause", "MediaPlayPause", "MediaStop",
            "MediaTrackNext", "MediaTrackPrev",
        ];
        for name in names {
            let sc = Shortcut::from_str(&format!("Ctrl+Alt+{name}")).unwrap();
            assert!(
                win_keymap::code_to_win_vk(sc.key).is_some(),
                "missing Win32 VK for {name}"
            );
            assert!(
                x11_keymap::code_to_x11_keysym(sc.key).is_some(),
                "missing X11 KeySym for {name}"
            );
        }
        assert_eq!(win_keymap::code_to_win_vk(Code::Fn), None);
        assert_eq!(x11_keymap::code_to_x11_keysym(Code::Fn), None);
        assert_eq!(macos_keymap::code_to_carbon_vk(Code::Fn), None);

        assert_eq!(
            win_keymap::mods_to_win_flags(Modifiers::CONTROL | Modifiers::ALT),
            win_keymap::MOD_NOREPEAT | win_keymap::MOD_CONTROL | win_keymap::MOD_ALT
        );
        assert_eq!(
            x11_keymap::mods_to_x11_mask(
                Modifiers::SHIFT | Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER
            ),
            x11_keymap::RELEVANT_MODS_MASK
        );
        assert_eq!(
            x11_keymap::RELEVANT_MODS_MASK,
            x11_keymap::SHIFT_MASK
                | x11_keymap::CONTROL_MASK
                | x11_keymap::MOD1_MASK
                | x11_keymap::MOD4_MASK
        );
        assert_eq!(
            x11_keymap::lock_combinations(x11_keymap::CONTROL_MASK),
            [
                x11_keymap::CONTROL_MASK,
                x11_keymap::CONTROL_MASK | x11_keymap::LOCK_MASK,
                x11_keymap::CONTROL_MASK | x11_keymap::MOD2_MASK,
                x11_keymap::CONTROL_MASK | x11_keymap::LOCK_MASK | x11_keymap::MOD2_MASK,
            ]
        );
        assert_eq!(
            macos_keymap::mods_to_carbon_flags(
                Modifiers::SUPER | Modifiers::SHIFT | Modifiers::ALT | Modifiers::CONTROL
            ),
            macos_keymap::CMD_KEY
                | macos_keymap::SHIFT_KEY
                | macos_keymap::OPTION_KEY
                | macos_keymap::CONTROL_KEY
        );
        assert_eq!(macos_keymap::code_to_carbon_vk(Code::Space), Some(0x31));
        assert_eq!(macos_keymap::code_to_carbon_vk(Code::F9), Some(0x65));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_x11_dynamic_symbols_resolve_and_nonexistent_display_fails_gracefully() {
        // Either libX11.so.6 loads all 12 symbols and handles an unreachable display
        // without aborting, or returns a clean BackendUnavailable error if libX11 is absent.
        match linux_backend::probe_x11_symbols_and_null_display() {
            Ok(()) => {}
            Err(GlobalShortcutError::BackendUnavailable(_)) => {}
            Err(other) => panic!("unexpected error probing X11 symbols: {other}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_x11_error_trap_preserves_other_display_handlers() {
        linux_backend::test_x11_error_trap_filters_by_display_and_forwards_others();
    }
}
