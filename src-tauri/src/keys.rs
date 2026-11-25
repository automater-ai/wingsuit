// SPDX-License-Identifier: MPL-2.0
// Ported from Automater Lite's Windows key listener.
//! The Windows hotkey listener: a low-level keyboard hook that only watches
//! keys. It never swallows, sends or waits on a key, so Mini hears its
//! hotkey whatever other apps have registered.
//!
//! The hook procedure records each real key edge in atomics, snapshots the
//! keys held and hands the snapshot to a dispatcher thread through a bounded
//! queue. When the queue is full or busy it asks for a resync instead of
//! waiting, and the dispatcher reads the snapshot on its next idle tick, so a
//! lost release still ends the chord. Everything here but [`native`] is plain
//! code, compiled and tested on every OS; [`native`] is the hook thread with
//! its message pump, the hook procedure, the dispatcher and stop.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender},
        Mutex,
    },
    time::Duration,
};
use crate::hotkey::Combination;
use tauri_plugin_global_shortcut::{Code, Modifiers, ShortcutState};

/// `KBDLLHOOKSTRUCT.flags`: a synthetic event (`SendInput`), and the
/// extended-key bit that tells the right Ctrl and Alt from the left.
pub const LLKHF_INJECTED: u32 = 0x10;
const LLKHF_EXTENDED: u32 = 0x01;
const EDGE_CHANNEL_CAPACITY: usize = 64;
const EDGE_RECOVERY_INTERVAL: Duration = Duration::from_millis(25);

const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;

/// `RegisterHotKey`'s modifier flags, for the shared check.
const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;
const MOD_NOREPEAT: u32 = 0x4000;
/// `ERROR_HOTKEY_ALREADY_REGISTERED` (1409) as the `HRESULT` the `windows`
/// crate reports it as.
const HOTKEY_ALREADY_REGISTERED: i32 = 0x8007_0581_u32 as i32;

/// The hotkey as the hook sees it: the modifiers that must be down (either
/// side) and the one key that fires it, none for a chord of modifiers only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub vk: Option<u32>,
}

impl Chord {
    /// A parsed `settings.hotkey`; `None` when its key has no virtual key.
    pub fn of(combination: Combination) -> Option<Self> {
        let (mods, vk) = match combination {
            Combination::Key(shortcut) => (shortcut.mods, Some(virtual_key(shortcut.key)?)),
            Combination::Modifiers(mods) => (mods, None),
        };
        Some(Self {
            ctrl: mods.contains(Modifiers::CONTROL),
            alt: mods.contains(Modifiers::ALT),
            shift: mods.contains(Modifiers::SHIFT),
            win: mods.contains(Modifiers::SUPER),
            vk,
        })
    }

    fn modifiers_only(&self) -> bool {
        self.vk.is_none()
    }

    fn is_relevant_vk(&self, vk: u32) -> bool {
        self.vk == Some(vk) || self.is_required_modifier(vk)
    }

    fn is_required_modifier(&self, vk: u32) -> bool {
        (self.ctrl && is_ctrl(vk))
            || (self.alt && is_alt(vk))
            || (self.shift && is_shift(vk))
            || (self.win && matches!(vk, VK_LWIN | VK_RWIN))
    }

    fn modifiers_pressed(&self, keys: &PressedKeys) -> bool {
        (!self.ctrl || keys.any_pressed(&[VK_LCONTROL, VK_RCONTROL]))
            && (!self.alt || keys.any_pressed(&[VK_LMENU, VK_RMENU]))
            && (!self.shift || keys.any_pressed(&[VK_LSHIFT, VK_RSHIFT]))
            && (!self.win || keys.any_pressed(&[VK_LWIN, VK_RWIN]))
    }

    /// `RegisterHotKey`'s modifiers (with `MOD_NOREPEAT`) and key; `None`
    /// for a chord of modifiers only, which it cannot represent.
    pub fn register_args(&self) -> Option<(u32, u32)> {
        let flag = |on: bool, flag: u32| if on { flag } else { 0 };
        let modifiers = MOD_NOREPEAT
            | flag(self.ctrl, MOD_CONTROL)
            | flag(self.alt, MOD_ALT)
            | flag(self.shift, MOD_SHIFT)
            | flag(self.win, MOD_WIN);
        Some((modifiers, self.vk?))
    }
}

/// The virtual key of every key `hotkey::parse` accepts, as the plugin's
/// Windows registrar maps it, except `NumpadEqual` (the plugin's `VK_E` is
/// a slip; Windows names that key `VK_OEM_NEC_EQUAL`).
pub fn virtual_key(code: Code) -> Option<u32> {
    use Code::*;
    Some(match code {
        KeyA => 0x41, KeyB => 0x42, KeyC => 0x43, KeyD => 0x44, KeyE => 0x45, KeyF => 0x46,
        KeyG => 0x47, KeyH => 0x48, KeyI => 0x49, KeyJ => 0x4A, KeyK => 0x4B, KeyL => 0x4C,
        KeyM => 0x4D, KeyN => 0x4E, KeyO => 0x4F, KeyP => 0x50, KeyQ => 0x51, KeyR => 0x52,
        KeyS => 0x53, KeyT => 0x54, KeyU => 0x55, KeyV => 0x56, KeyW => 0x57, KeyX => 0x58,
        KeyY => 0x59, KeyZ => 0x5A,
        Digit0 => 0x30, Digit1 => 0x31, Digit2 => 0x32, Digit3 => 0x33, Digit4 => 0x34,
        Digit5 => 0x35, Digit6 => 0x36, Digit7 => 0x37, Digit8 => 0x38, Digit9 => 0x39,
        Semicolon => 0xBA, Equal => 0xBB, Comma => 0xBC, Minus => 0xBD, Period => 0xBE,
        Slash => 0xBF, Backquote => 0xC0, BracketLeft => 0xDB, Backslash => 0xDC,
        BracketRight => 0xDD, Quote => 0xDE,
        Backspace => 0x08, Tab => 0x09, Enter => 0x0D, Pause => 0x13, CapsLock => 0x14,
        Escape => 0x1B, Space => 0x20, PageUp => 0x21, PageDown => 0x22, End => 0x23,
        Home => 0x24, ArrowLeft => 0x25, ArrowUp => 0x26, ArrowRight => 0x27, ArrowDown => 0x28,
        PrintScreen => 0x2C, Insert => 0x2D, Delete => 0x2E,
        F1 => 0x70, F2 => 0x71, F3 => 0x72, F4 => 0x73, F5 => 0x74, F6 => 0x75,
        F7 => 0x76, F8 => 0x77, F9 => 0x78, F10 => 0x79, F11 => 0x7A, F12 => 0x7B,
        F13 => 0x7C, F14 => 0x7D, F15 => 0x7E, F16 => 0x7F, F17 => 0x80, F18 => 0x81,
        F19 => 0x82, F20 => 0x83, F21 => 0x84, F22 => 0x85, F23 => 0x86, F24 => 0x87,
        Numpad0 => 0x60, Numpad1 => 0x61, Numpad2 => 0x62, Numpad3 => 0x63, Numpad4 => 0x64,
        Numpad5 => 0x65, Numpad6 => 0x66, Numpad7 => 0x67, Numpad8 => 0x68, Numpad9 => 0x69,
        NumpadMultiply => 0x6A, NumpadAdd => 0x6B, NumpadSubtract => 0x6D,
        NumpadDecimal => 0x6E, NumpadDivide => 0x6F, NumpadEnter => 0x0D, NumpadEqual => 0x92,
        NumLock => 0x90, ScrollLock => 0x91,
        AudioVolumeMute => 0xAD, AudioVolumeDown => 0xAE, AudioVolumeUp => 0xAF,
        MediaTrackNext => 0xB0, MediaTrackPrevious => 0xB1, MediaStop => 0xB2,
        MediaPlayPause => 0xB3, MediaPlay => 0xFA, MediaPause => 0x13,
        _ => return None,
    })
}

/// Physical state at each queued edge, independent of dispatch latency.
#[derive(Clone, Copy)]
pub struct PressedKeys {
    pressed: [bool; 256],
}

impl PressedKeys {
    const NONE: Self = Self { pressed: [false; 256] };

    /// The keys as they are when the listener starts (`is_down` asks the
    /// system), so a modifier already held counts. Side-specific seeds
    /// match the normalized hook edges.
    pub fn sample(chord: &Chord, is_down: impl Fn(u32) -> bool) -> Self {
        let mut keys = Self::NONE;
        let modifiers = [VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];
        for vk in modifiers.into_iter().chain(chord.vk) {
            keys.set(vk, is_down(vk));
        }
        keys
    }

    fn set(&mut self, vk: u32, down: bool) {
        if let Some(pressed) = self.pressed.get_mut(vk as usize) {
            *pressed = down;
        }
    }

    pub fn pressed(&self, vk: u32) -> bool {
        self.pressed.get(vk as usize).copied().unwrap_or(false)
    }

    fn any_pressed(&self, keys: &[u32]) -> bool {
        keys.iter().any(|vk| self.pressed(*vk))
    }
}

/// One key edge as the dispatcher sees it, with the keys held right after
/// it and the window that was in front when the hook saw it.
#[derive(Clone, Copy)]
pub struct KeyEdge {
    pub vk: u32,
    pub down: bool,
    pub injected: bool,
    pub window: isize,
    pub keys: PressedKeys,
    /// Read from the snapshot because an earlier edge was lost.
    pub resynced: bool,
    sequence: u64,
}

/// The hook thread is the only writer. Atomic snapshots stay readable even
/// when the hook procedure cannot take its delivery slot or the queue is full.
pub struct HookPhysicalState {
    keys: [AtomicBool; 256],
    sequence: AtomicU64,
    vk: AtomicU32,
    down: AtomicBool,
    window: AtomicIsize,
    resync_pending: AtomicBool,
}

impl HookPhysicalState {
    pub const fn new() -> Self {
        Self {
            keys: [const { AtomicBool::new(false) }; 256],
            sequence: AtomicU64::new(0),
            vk: AtomicU32::new(0),
            down: AtomicBool::new(false),
            window: AtomicIsize::new(0),
            resync_pending: AtomicBool::new(false),
        }
    }

    /// Only after the old hook thread and dispatcher have joined.
    pub fn reset(&self, initial: PressedKeys) {
        for (key, down) in self.keys.iter().zip(initial.pressed) {
            key.store(down, Ordering::SeqCst);
        }
        self.sequence.store(0, Ordering::SeqCst);
        self.resync_pending.store(false, Ordering::SeqCst);
    }

    /// An odd sequence means a write is under way.
    fn record(&self, vk: u32, down: bool, window: isize) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        if let Some(key) = self.keys.get(vk as usize) {
            key.store(down, Ordering::SeqCst);
        }
        self.vk.store(vk, Ordering::SeqCst);
        self.down.store(down, Ordering::SeqCst);
        self.window.store(window, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    fn snapshot(&self) -> Option<KeyEdge> {
        // Bounded retries: if the hook thread is writing, dispatch waits for
        // its next recovery tick rather than blocking the hook procedure.
        for _ in 0..3 {
            let sequence = self.sequence.load(Ordering::SeqCst);
            if sequence == 0 || sequence & 1 != 0 {
                continue;
            }
            let mut keys = PressedKeys::NONE;
            for (pressed, key) in keys.pressed.iter_mut().zip(&self.keys) {
                *pressed = key.load(Ordering::SeqCst);
            }
            let edge = KeyEdge {
                vk: self.vk.load(Ordering::SeqCst),
                down: self.down.load(Ordering::SeqCst),
                injected: false,
                window: self.window.load(Ordering::SeqCst),
                keys,
                resynced: false,
                sequence,
            };
            if self.sequence.load(Ordering::SeqCst) == sequence {
                return Some(edge);
            }
        }
        None
    }

    fn request_resync(&self) {
        self.resync_pending.store(true, Ordering::SeqCst);
    }

    fn take_pending_snapshot(&self) -> Option<KeyEdge> {
        if !self.resync_pending.swap(false, Ordering::SeqCst) {
            return None;
        }
        let Some(mut edge) = self.snapshot() else {
            self.resync_pending.store(true, Ordering::SeqCst);
            return None;
        };
        edge.resynced = true;
        Some(edge)
    }
}

/// What the hook procedure delivers to: the queue and the chord it watches.
pub struct HookCallbackState {
    pub sender: SyncSender<KeyEdge>,
    pub chord: Chord,
}

/// The hook procedure's whole job: record the edge, then hand a snapshot to
/// the dispatcher without ever waiting (`try_lock`, `try_send`).
pub fn record_and_deliver_edge(
    physical: &HookPhysicalState,
    delivery: &Mutex<Option<HookCallbackState>>,
    vk: u32,
    down: bool,
    window: isize,
) {
    // Record before try_lock so contention cannot silently lose a release.
    physical.record(vk, down, window);
    match delivery.try_lock() {
        Ok(slot) => {
            if let Some(state) = slot.as_ref() {
                if state.chord.is_relevant_vk(vk) || is_modifier(vk) {
                    if let Some(mut edge) = physical.snapshot() {
                        edge.resynced = physical.resync_pending.load(Ordering::SeqCst);
                        if state.sender.try_send(edge).is_err() {
                            physical.request_resync();
                        }
                    } else {
                        physical.request_resync();
                    }
                }
            }
        }
        Err(_) => physical.request_resync(),
    }
}

/// The next edge for the reducer: from the queue, or, after a quiet
/// [`EDGE_RECOVERY_INTERVAL`], the snapshot a lost edge asked for. An edge
/// older than one already delivered is skipped. `Err` once the hook is gone.
pub fn next_edge(
    receiver: &Receiver<KeyEdge>,
    physical: &HookPhysicalState,
    delivered_sequence: &mut u64,
) -> Result<Option<KeyEdge>, RecvTimeoutError> {
    loop {
        let edge = match receiver.recv_timeout(EDGE_RECOVERY_INTERVAL) {
            Ok(edge) => Some(edge),
            Err(RecvTimeoutError::Timeout) => physical.take_pending_snapshot(),
            Err(error) => return Err(error),
        };
        let Some(edge) = edge else { return Ok(None) };
        if edge.sequence <= *delivered_sequence {
            continue;
        }
        *delivered_sequence = edge.sequence;
        return Ok(Some(edge));
    }
}

/// Turns key edges into the chord going down and coming up. A key chord
/// starts on its key's press with the modifiers held; a chord of modifiers
/// only starts when its last modifier goes down with the others held. Either
/// ends when one of its keys goes up; other keys change nothing.
pub struct Reducer {
    chord: Chord,
    active: bool,
    /// The keys as the last edge left them, so autorepeat (or a key held
    /// since before the listener started) never starts a take.
    last: PressedKeys,
}

impl Reducer {
    pub fn new(chord: Chord, initial: &PressedKeys) -> Self {
        Self { chord, active: false, last: *initial }
    }

    pub fn key(&mut self, edge: &KeyEdge) -> Option<ShortcutState> {
        // Synthetic input (Mini's own paste among it) never starts or ends a take.
        if edge.injected {
            return None;
        }
        // Each snapshot carries the full physical state, so a later edge
        // also repairs one the queue lost.
        let keys = &edge.keys;
        let last = std::mem::replace(&mut self.last, *keys);
        let held = self.chord.modifiers_pressed(keys) && self.chord.vk.is_none_or(|vk| keys.pressed(vk));
        if self.active && !held {
            self.active = false;
            return Some(ShortcutState::Released);
        }
        let trigger = if self.chord.modifiers_only() {
            self.chord.is_required_modifier(edge.vk)
        } else {
            self.chord.vk == Some(edge.vk)
        };
        // After a lost edge the key's last state is unknown: a press counts.
        let repeat = last.pressed(edge.vk) && !edge.resynced;
        if !self.active && held && edge.down && trigger && !repeat {
            self.active = true;
            return Some(ShortcutState::Pressed);
        }
        None
    }
}

/// With Win in the chord, the press masks the Start menu (a `vkE8` tap)
/// before the take starts, so letting go of Win does not open it.
pub fn masks_start_menu(chord: &Chord, state: ShortcutState) -> bool {
    chord.win && state == ShortcutState::Pressed
}

/// The shared check's answer: `RegisterHotKey` failing with
/// `ERROR_HOTKEY_ALREADY_REGISTERED` means another app holds the
/// combination; success or any other error means it does not.
pub fn probe_says_shared(error: Option<i32>) -> bool {
    error == Some(HOTKEY_ALREADY_REGISTERED)
}

fn is_ctrl(vk: u32) -> bool {
    matches!(vk, VK_CONTROL | VK_LCONTROL | VK_RCONTROL)
}

fn is_alt(vk: u32) -> bool {
    matches!(vk, VK_MENU | VK_LMENU | VK_RMENU)
}

fn is_shift(vk: u32) -> bool {
    matches!(vk, VK_SHIFT | VK_LSHIFT | VK_RSHIFT)
}

fn is_modifier(vk: u32) -> bool {
    is_ctrl(vk) || is_alt(vk) || is_shift(vk) || matches!(vk, VK_LWIN | VK_RWIN)
}

/// The hook reports Ctrl, Alt and Shift by side only through the extended
/// bit and the scan code.
pub fn normalize_modifier_vk(vk: u32, scan_code: u32, flags: u32) -> u32 {
    match vk {
        VK_CONTROL if flags & LLKHF_EXTENDED != 0 => VK_RCONTROL,
        VK_CONTROL => VK_LCONTROL,
        VK_MENU if flags & LLKHF_EXTENDED != 0 => VK_RMENU,
        VK_MENU => VK_LMENU,
        VK_SHIFT if scan_code & 0xff == 0x36 => VK_RSHIFT,
        VK_SHIFT => VK_LSHIFT,
        _ => vk,
    }
}

/// The hook thread, the hook procedure, the dispatcher and stop.
#[cfg(windows)]
pub mod native {
    use super::{
        masks_start_menu, next_edge, normalize_modifier_vk, probe_says_shared, record_and_deliver_edge, Chord,
        HookCallbackState, HookPhysicalState, KeyEdge, PressedKeys, Reducer, EDGE_CHANNEL_CAPACITY, LLKHF_INJECTED,
    };
    use crate::{hotkey::KeyEvent, paste};
    use std::{
        sync::{mpsc, Mutex, PoisonError},
        thread::{self, JoinHandle},
    };
    use tauri_plugin_global_shortcut::ShortcutState;
    use windows::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS, INPUT, INPUT_0,
                INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
            },
            WindowsAndMessaging::{
                CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, PeekMessageW, PostThreadMessageW,
                SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE,
                WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER,
            },
        },
    };

    /// The shared check's id (a thread's own hotkey, unregistered at once).
    const PROBE_ID: i32 = 0x4D49;

    static HOOK_CALLBACK_STATE: Mutex<Option<HookCallbackState>> = Mutex::new(None);
    static HOOK_PHYSICAL_STATE: HookPhysicalState = HookPhysicalState::new();

    /// A running hook. One per process: the caller stops the old one first.
    pub struct Listener {
        pump_id: u32,
        pump: JoinHandle<()>,
        dispatch: JoinHandle<()>,
    }

    impl Listener {
        /// Installs the hook on its own thread, then starts the dispatcher,
        /// which sends Mini's key events to `keys`.
        pub fn start(chord: Chord, keys: mpsc::Sender<KeyEvent>) -> Result<Self, String> {
            let (edge_tx, edge_rx) = mpsc::sync_channel(EDGE_CHANNEL_CAPACITY);
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            let initial = PressedKeys::sample(&chord, |vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
            HOOK_PHYSICAL_STATE.reset(initial);
            let pump = thread::Builder::new()
                .name("mini-key-hook".into())
                .spawn(move || pump(chord, edge_tx, ready_tx))
                .map_err(|error| format!("spawn the hook thread: {error}"))?;
            // The thread only installs the hook, so this wait is short; it
            // ends early if the thread ends without an answer.
            let pump_id = match ready_rx.recv() {
                Ok(Ok(id)) => id,
                Ok(Err(error)) => {
                    let _ = pump.join();
                    return Err(error);
                }
                Err(_) => {
                    let _ = pump.join();
                    return Err("the hook thread ended before it was ready".into());
                }
            };
            match thread::Builder::new()
                .name("mini-key-dispatch".into())
                .spawn(move || dispatch(edge_rx, chord, initial, keys))
            {
                Ok(dispatch) => Ok(Self { pump_id, pump, dispatch }),
                Err(error) => {
                    quit(pump_id);
                    let _ = pump.join();
                    Err(format!("spawn the dispatcher: {error}"))
                }
            }
        }

        /// Ends the message pump (the hook comes off with it), whose queue
        /// sender goes too, so the dispatcher ends after the last edge.
        pub fn stop(self) {
            quit(self.pump_id);
            let _ = self.pump.join();
            let _ = self.dispatch.join();
        }
    }

    fn quit(pump_id: u32) {
        let _ = unsafe { PostThreadMessageW(pump_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }

    fn set_callback_state(state: Option<HookCallbackState>) {
        *HOOK_CALLBACK_STATE.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    /// The hook thread: install, pump messages until `WM_QUIT`, uninstall.
    fn pump(chord: Chord, sender: mpsc::SyncSender<KeyEdge>, ready: mpsc::SyncSender<Result<u32, String>>) {
        // PostThreadMessage needs this thread to own a queue first.
        let mut message = MSG::default();
        let _ = unsafe { PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE) };
        set_callback_state(Some(HookCallbackState { sender, chord }));
        let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) } {
            Ok(hook) => hook,
            Err(error) => {
                set_callback_state(None);
                let _ = ready.send(Err(format!("SetWindowsHookExW(WH_KEYBOARD_LL): {error}")));
                return;
            }
        };
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        set_callback_state(None);
    }

    /// Never blocks, never sends input, never swallows a key: records a
    /// real edge with the window in front, and passes every key on.
    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
            let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            // Injected input (Mini's own paste among it) is not a key press.
            if key.flags.0 & LLKHF_INJECTED == 0 {
                let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk = normalize_modifier_vk(key.vkCode, key.scanCode, key.flags.0);
                let window = unsafe { GetForegroundWindow() }.0 as isize;
                record_and_deliver_edge(&HOOK_PHYSICAL_STATE, &HOOK_CALLBACK_STATE, vk, down, window);
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Edges to Mini's key events, in order; the window's process is looked
    /// up here, off the hook thread.
    fn dispatch(receiver: mpsc::Receiver<KeyEdge>, chord: Chord, initial: PressedKeys, keys: mpsc::Sender<KeyEvent>) {
        let mut reducer = Reducer::new(chord, &initial);
        let mut delivered = 0;
        while let Ok(edge) = next_edge(&receiver, &HOOK_PHYSICAL_STATE, &mut delivered) {
            let Some(edge) = edge else { continue };
            let Some(state) = reducer.key(&edge) else { continue };
            // While Win is still held, before the take starts.
            if masks_start_menu(&chord, state) {
                inject_menu_mask();
            }
            let target = (state == ShortcutState::Pressed).then(|| paste::target_of(edge.window)).flatten();
            if keys.send(KeyEvent { state, target }).is_err() {
                return;
            }
        }
    }

    fn inject_menu_mask() {
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xE8), // Unassigned vkE8, AutoHotkey's menu mask.
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
        if unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } != 2 {
            eprintln!("[mini] hotkey: the Start menu mask was not sent");
        }
    }

    /// The shared check: registers the combination for an instant with no
    /// window and unregisters it on the same thread. A chord of modifiers
    /// only cannot be registered, so it is never asked about.
    pub fn registered_elsewhere(chord: &Chord) -> bool {
        let Some((modifiers, vk)) = chord.register_args() else { return false };
        let answer = unsafe { RegisterHotKey(None, PROBE_ID, HOT_KEY_MODIFIERS(modifiers), vk) };
        if answer.is_ok() {
            let _ = unsafe { UnregisterHotKey(None, PROBE_ID) };
        }
        probe_says_shared(answer.err().map(|error| error.code().0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::{parse, parse_for};
    use std::sync::mpsc;
    use ShortcutState::{Pressed, Released};

    fn chord(hotkey: &str) -> Chord {
        Chord::of(parse_for(hotkey, true).expect("hotkey")).expect("chord")
    }

    fn edge(vk: u32, down: bool, held: &[u32]) -> KeyEdge {
        let mut keys = PressedKeys::NONE;
        for vk in held {
            keys.set(*vk, true);
        }
        KeyEdge { vk, down, injected: false, window: 0, keys, resynced: false, sequence: 0 }
    }

    fn events(hotkey: &str, edges: &[KeyEdge]) -> Vec<ShortcutState> {
        let mut reducer = Reducer::new(chord(hotkey), &PressedKeys::NONE);
        edges.iter().filter_map(|edge| reducer.key(edge)).collect()
    }

    const SPACE: u32 = 0x20;
    const F8: u32 = 0x77;

    #[test]
    fn every_key_the_settings_accept_has_a_virtual_key() {
        let names = [
            "Backquote", "`", "Backslash", "\\", "BracketLeft", "[", "BracketRight", "]", "Pause", "PauseBreak",
            "Comma", ",", "Equal", "=", "Minus", "-", "Period", ".", "Quote", "'", "Semicolon", ";", "Slash", "/",
            "Backspace", "CapsLock", "Enter", "Space", "Tab", "Delete", "End", "Home", "Insert", "PageDown",
            "PageUp", "PrintScreen", "ScrollLock", "Down", "Left", "Right", "Up", "ArrowDown", "NumLock",
            "NumpadAdd", "NumpadDecimal", "NumpadDivide", "NumpadEnter", "NumpadEqual", "NumpadMultiply",
            "NumpadSubtract", "Escape", "AudioVolumeDown", "AudioVolumeUp", "AudioVolumeMute", "MediaPlay",
            "MediaPause", "MediaPlayPause", "MediaStop", "MediaTrackNext", "MediaTrackPrev",
        ];
        let digits = (0..=9).map(|n| n.to_string()).chain((0..=9).map(|n| format!("Numpad{n}")));
        let letters = ('A'..='Z').map(String::from);
        let functions = (1..=24).map(|n| format!("F{n}"));
        let all: Vec<String> = names.iter().map(|name| name.to_string()).chain(digits).chain(letters).chain(functions).collect();
        assert_eq!(all.len(), 60 + 20 + 26 + 24);
        for name in &all {
            let hotkey = format!("Ctrl+Alt+{name}");
            let shortcut = parse(&hotkey).unwrap_or_else(|_| panic!("{hotkey} parses"));
            assert!(Chord::of(shortcut).is_some(), "{hotkey} has no virtual key");
        }
        assert_eq!(chord("Ctrl+Alt+Space"), Chord { ctrl: true, alt: true, shift: false, win: false, vk: Some(SPACE) });
        assert_eq!(chord("Win+Shift+F9"), Chord { ctrl: false, alt: false, shift: true, win: true, vk: Some(0x78) });
        assert_eq!(chord("Ctrl+Shift+D").vk, Some(0x44));
        assert_eq!(chord("Alt+NumpadEqual").vk, Some(0x92));
        assert_eq!(chord("Alt+Win"), Chord { ctrl: false, alt: true, shift: false, win: true, vk: None });
        assert_eq!(virtual_key(Code::Fn), None);
    }

    #[test]
    fn the_shared_check_registers_the_same_combination_without_repeat() {
        assert_eq!(chord("Ctrl+Alt+Space").register_args(), Some((0x4000 | 0x2 | 0x1, SPACE)));
        assert_eq!(chord("Win+Shift+F9").register_args(), Some((0x4000 | 0x8 | 0x4, 0x78)));
        // `RegisterHotKey` cannot hold a chord of modifiers only: no check.
        assert_eq!(chord("Ctrl+Win").register_args(), None);
    }

    #[test]
    fn only_already_registered_means_another_app_shares_the_hotkey() {
        assert!(probe_says_shared(Some(0x8007_0581_u32 as i32)), "ERROR_HOTKEY_ALREADY_REGISTERED");
        assert!(!probe_says_shared(None), "the system let Mini register it: nobody else has it");
        assert!(!probe_says_shared(Some(0x8007_0057_u32 as i32)), "ERROR_INVALID_PARAMETER");
        assert!(!probe_says_shared(Some(0x8007_0005_u32 as i32)), "ERROR_ACCESS_DENIED");
    }

    #[test]
    fn a_win_chord_masks_the_start_menu_on_its_press_only() {
        assert!(masks_start_menu(&chord("Win+F9"), Pressed));
        assert!(!masks_start_menu(&chord("Win+F9"), Released));
        assert!(!masks_start_menu(&chord("Ctrl+Alt+Space"), Pressed));
        assert!(masks_start_menu(&chord("Ctrl+Win"), Pressed));
        assert!(masks_start_menu(&chord("Alt+Win"), Pressed));
        assert!(!masks_start_menu(&chord("Alt+Win"), Released));
        assert!(!masks_start_menu(&chord("Ctrl+Alt"), Pressed));
    }

    #[test]
    fn queued_snapshots_preserve_press_and_release_in_both_orders() {
        for (first, second) in [(VK_LCONTROL, VK_LMENU), (VK_RMENU, VK_RCONTROL)] {
            // All edges can be drained after the physical keys were released;
            // no dispatch-time system state is read.
            let queued = [
                edge(first, true, &[first]),
                edge(second, true, &[first, second]),
                edge(SPACE, true, &[first, second, SPACE]),
                edge(first, false, &[second, SPACE]),
                edge(SPACE, false, &[second]),
                edge(second, false, &[]),
            ];
            assert_eq!(events("Ctrl+Alt+Space", &queued), [Pressed, Released]);
        }
    }

    #[test]
    fn a_modifier_already_held_when_the_listener_starts_counts() {
        let held = PressedKeys::sample(&chord("Ctrl+Alt+Space"), |vk| matches!(vk, VK_RCONTROL | VK_LMENU));
        assert!(held.pressed(VK_RCONTROL) && held.pressed(VK_LMENU) && !held.pressed(SPACE));
        let mut reducer = Reducer::new(chord("Ctrl+Alt+Space"), &held);
        assert_eq!(reducer.key(&edge(SPACE, true, &[VK_RCONTROL, VK_LMENU, SPACE])), Some(Pressed));
        assert_eq!(reducer.key(&edge(SPACE, false, &[VK_RCONTROL, VK_LMENU])), Some(Released));
    }

    #[test]
    fn a_chord_held_through_the_start_waits_for_a_fresh_press() {
        // Recording a new hotkey in Settings restarts the listener while the
        // keys are still down: their autorepeat must not start a take.
        let space = chord("Ctrl+Alt+Space");
        let held = PressedKeys::sample(&space, |vk| matches!(vk, VK_LCONTROL | VK_LMENU | SPACE));
        let mut reducer = Reducer::new(space, &held);
        assert_eq!(reducer.key(&edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE])), None);
        assert_eq!(reducer.key(&edge(SPACE, false, &[VK_LCONTROL, VK_LMENU])), None);
        assert_eq!(reducer.key(&edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE])), Some(Pressed));
    }

    #[test]
    fn releasing_one_control_side_keeps_the_other_side_held() {
        let mut reducer = Reducer::new(chord("Ctrl+Alt+Space"), &PressedKeys::NONE);
        assert_eq!(reducer.key(&edge(SPACE, true, &[VK_LCONTROL, VK_RCONTROL, VK_LMENU, SPACE])), Some(Pressed));
        assert_eq!(reducer.key(&edge(VK_LCONTROL, false, &[VK_RCONTROL, VK_LMENU, SPACE])), None);
        assert_eq!(reducer.key(&edge(VK_RCONTROL, false, &[VK_LMENU, SPACE])), Some(Released));
    }

    #[test]
    fn autorepeat_never_starts_another_take_before_release() {
        assert_eq!(
            events("Ctrl+Alt+Space", &[
                edge(VK_LCONTROL, true, &[VK_LCONTROL]),
                edge(VK_LMENU, true, &[VK_LCONTROL, VK_LMENU]),
                edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                edge(VK_LCONTROL, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                edge(SPACE, false, &[VK_LCONTROL, VK_LMENU]),
                edge(VK_LCONTROL, false, &[VK_LMENU]),
            ]),
            [Pressed, Released]
        );
        // Let go of a modifier and press it again with the key still down:
        // the key's autorepeat is not a new press.
        assert_eq!(
            events("Ctrl+Alt+Space", &[
                edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                edge(VK_LMENU, false, &[VK_LCONTROL, SPACE]),
                edge(VK_LMENU, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
            ]),
            [Pressed, Released]
        );
    }

    #[test]
    fn the_chord_ends_when_its_key_or_a_modifier_goes_up() {
        assert_eq!(
            events("Ctrl+F8", &[
                edge(VK_LCONTROL, true, &[VK_LCONTROL]),
                edge(F8, true, &[VK_LCONTROL, F8]),
                edge(VK_LCONTROL, false, &[F8]),
            ]),
            [Pressed, Released]
        );
        // The key alone, or the key before its modifier, is no chord.
        assert!(events("Ctrl+F8", &[edge(F8, true, &[F8]), edge(VK_LCONTROL, true, &[VK_LCONTROL, F8])]).is_empty());
    }

    #[test]
    fn injected_keys_never_start_or_end_a_take() {
        let mut synthetic = edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]);
        synthetic.injected = true;
        assert!(events("Ctrl+Alt+Space", &[synthetic]).is_empty());
        let mut synthetic_release = edge(VK_LCONTROL, false, &[VK_LMENU, SPACE]);
        synthetic_release.injected = true;
        let mut reducer = Reducer::new(chord("Ctrl+Alt+Space"), &PressedKeys::NONE);
        assert_eq!(reducer.key(&edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE])), Some(Pressed));
        assert_eq!(reducer.key(&synthetic_release), None);
        assert_eq!(reducer.key(&edge(SPACE, false, &[VK_LCONTROL, VK_LMENU])), Some(Released));
    }

    #[test]
    fn a_resync_snapshot_ends_a_chord_after_a_dropped_release() {
        let mut recovered = edge(0x41, true, &[VK_LCONTROL, 0x41]);
        recovered.resynced = true;
        assert_eq!(
            events("Ctrl+Alt+Space", &[
                edge(SPACE, true, &[VK_LCONTROL, VK_LMENU, SPACE]),
                recovered,
                edge(VK_LCONTROL, false, &[0x41]),
            ]),
            [Pressed, Released]
        );
    }

    #[test]
    fn a_press_after_a_lost_release_still_counts() {
        let run = |resynced: bool| {
            let mut reducer = Reducer::new(chord("Alt+Space"), &PressedKeys::NONE);
            assert_eq!(reducer.key(&edge(SPACE, true, &[VK_LMENU, SPACE])), Some(Pressed));
            assert_eq!(reducer.key(&edge(VK_LMENU, false, &[SPACE])), Some(Released));
            assert_eq!(reducer.key(&edge(VK_LMENU, true, &[VK_LMENU, SPACE])), None);
            // Space's release was lost; the next Space down says so.
            let mut press = edge(SPACE, true, &[VK_LMENU, SPACE]);
            press.resynced = resynced;
            reducer.key(&press)
        };
        assert_eq!(run(false), None, "nothing lost: this is Space's autorepeat");
        assert_eq!(run(true), Some(Pressed));
    }

    // Chords of modifiers only, as Lite's listener hears them.

    const WIN: u32 = VK_LWIN;

    #[test]
    fn queued_modifier_snapshots_preserve_press_and_release_in_both_orders() {
        for (first, second) in [(VK_LCONTROL, VK_LWIN), (VK_RWIN, VK_RCONTROL)] {
            let queued = [
                edge(first, true, &[first]),
                edge(second, true, &[first, second]),
                edge(first, false, &[second]),
                edge(second, false, &[]),
            ];
            assert_eq!(events("Ctrl+Super", &queued), [Pressed, Released]);
        }
    }

    #[test]
    fn a_modifier_held_when_the_listener_starts_is_part_of_the_chord() {
        let ctrl_win = chord("Ctrl+Super");
        let held = PressedKeys::sample(&ctrl_win, |vk| vk == VK_RCONTROL);
        let mut reducer = Reducer::new(ctrl_win, &held);
        assert_eq!(reducer.key(&edge(WIN, true, &[VK_RCONTROL, WIN])), Some(Pressed));
        assert_eq!(reducer.key(&edge(WIN, false, &[VK_RCONTROL])), Some(Released));
    }

    #[test]
    fn a_modifier_chord_held_through_the_start_waits_for_a_fresh_press() {
        let ctrl_win = chord("Ctrl+Super");
        let held = PressedKeys::sample(&ctrl_win, |vk| matches!(vk, VK_LCONTROL | WIN));
        let mut reducer = Reducer::new(ctrl_win, &held);
        assert_eq!(reducer.key(&edge(WIN, true, &[VK_LCONTROL, WIN])), None, "Win's autorepeat");
        assert_eq!(reducer.key(&edge(VK_LCONTROL, true, &[VK_LCONTROL, WIN])), None, "Ctrl's autorepeat");
        assert_eq!(reducer.key(&edge(WIN, false, &[VK_LCONTROL])), None);
        assert_eq!(reducer.key(&edge(WIN, true, &[VK_LCONTROL, WIN])), Some(Pressed));
    }

    #[test]
    fn releasing_one_control_side_keeps_a_modifier_chord_held() {
        let mut reducer = Reducer::new(chord("Ctrl+Super"), &PressedKeys::NONE);
        assert_eq!(reducer.key(&edge(WIN, true, &[VK_LCONTROL, VK_RCONTROL, WIN])), Some(Pressed));
        assert_eq!(reducer.key(&edge(VK_LCONTROL, false, &[VK_RCONTROL, WIN])), None);
        assert_eq!(reducer.key(&edge(VK_RCONTROL, false, &[WIN])), Some(Released));
    }

    #[test]
    fn modifier_autorepeat_never_starts_another_take_before_release() {
        assert_eq!(
            events("Ctrl+Super", &[
                edge(VK_LCONTROL, true, &[VK_LCONTROL]),
                edge(WIN, true, &[VK_LCONTROL, WIN]),
                edge(WIN, true, &[VK_LCONTROL, WIN]),
                edge(VK_LCONTROL, true, &[VK_LCONTROL, WIN]),
                edge(WIN, false, &[VK_LCONTROL]),
                edge(VK_LCONTROL, false, &[]),
            ]),
            [Pressed, Released]
        );
        // Win's autorepeat after Ctrl let go is no new press; Ctrl again is.
        assert_eq!(
            events("Ctrl+Super", &[
                edge(WIN, true, &[VK_LCONTROL, WIN]),
                edge(VK_LCONTROL, false, &[WIN]),
                edge(WIN, true, &[WIN]),
                edge(VK_LCONTROL, true, &[VK_LCONTROL, WIN]),
            ]),
            [Pressed, Released, Pressed]
        );
    }

    #[test]
    fn a_resync_snapshot_ends_a_modifier_chord_after_a_dropped_release() {
        let mut recovered = edge(0x41, true, &[VK_LCONTROL, 0x41]);
        recovered.resynced = true;
        assert_eq!(
            events("Ctrl+Super", &[edge(WIN, true, &[VK_LCONTROL, WIN]), recovered, edge(VK_LCONTROL, false, &[0x41])]),
            [Pressed, Released]
        );
    }

    /// The takes a run of edges makes in `mode`: Mini's press rule over the
    /// reducer, with a take listening from its start to its stop.
    fn takes(mode: crate::settings::HotkeyMode, hotkey: &str, edges: &[KeyEdge]) -> Vec<crate::hotkey::Press> {
        use crate::{hotkey::{press_action, Press}, state::DictationPhase};
        let mut reducer = Reducer::new(chord(hotkey), &PressedKeys::NONE);
        let mut phase = DictationPhase::Idle;
        let mut presses = Vec::new();
        for state in edges.iter().filter_map(|edge| reducer.key(edge)) {
            if let Some(press) = press_action(mode, state, phase) {
                phase = if press == Press::Start { DictationPhase::Listening } else { DictationPhase::Idle };
                presses.push(press);
            }
        }
        presses
    }

    #[test]
    fn win_alt_starts_and_ends_a_take_in_toggle_and_hold() {
        use crate::{hotkey::Press::{Start, Stop}, settings::HotkeyMode::{Hold, Toggle}};
        let alt = VK_LMENU;
        // Either order; the last of the two to go down starts it.
        let press = |first: u32, second: u32| [edge(first, true, &[first]), edge(second, true, &[alt, WIN])];
        let release = |first: u32, second: u32| [edge(first, false, &[second]), edge(second, false, &[])];
        for (first, second) in [(alt, WIN), (WIN, alt)] {
            let once: Vec<KeyEdge> = press(first, second).into_iter().chain(release(second, first)).collect();
            assert_eq!(takes(Hold, "Alt+Win", &once), [Start, Stop], "Hold: down starts, the first key up stops");
            assert_eq!(takes(Toggle, "Alt+Win", &once), [Start], "Toggle: letting go does not stop");
            let twice: Vec<KeyEdge> = once.iter().chain(&once).copied().collect();
            assert_eq!(takes(Toggle, "Alt+Win", &twice), [Start, Stop], "Toggle: the next chord stops");
        }
        // Holding on to Alt+Win: Win's autorepeat changes nothing.
        let held = [edge(alt, true, &[alt]), edge(WIN, true, &[alt, WIN]), edge(WIN, true, &[alt, WIN]), edge(WIN, true, &[alt, WIN])];
        assert_eq!(takes(Hold, "Alt+Win", &held), [Start]);
        assert_eq!(takes(Toggle, "Alt+Win", &held), [Start]);
    }

    #[test]
    fn shift_added_mid_chord_changes_nothing() {
        let shift = VK_LSHIFT;
        assert_eq!(
            events("Ctrl+Super", &[
                edge(VK_LCONTROL, true, &[VK_LCONTROL]),
                edge(WIN, true, &[VK_LCONTROL, WIN]),
                edge(shift, true, &[VK_LCONTROL, WIN, shift]),
                edge(shift, false, &[VK_LCONTROL, WIN]),
                edge(shift, true, &[VK_LCONTROL, WIN, shift]),
                edge(WIN, false, &[VK_LCONTROL, shift]),
            ]),
            [Pressed, Released]
        );
        // Shift down first: the chord still needs only Ctrl and Win.
        assert_eq!(
            events("Ctrl+Super", &[edge(shift, true, &[shift]), edge(VK_LCONTROL, true, &[shift, VK_LCONTROL]), edge(WIN, true, &[shift, VK_LCONTROL, WIN])]),
            [Pressed]
        );
        // Shift is not part of Ctrl+Win: pressing it never starts the chord.
        assert!(events("Ctrl+Super", &[edge(VK_LCONTROL, true, &[VK_LCONTROL]), edge(shift, true, &[VK_LCONTROL, shift])]).is_empty());
    }

    #[test]
    fn another_key_during_a_modifier_chord_changes_nothing() {
        let a = 0x41;
        assert_eq!(
            events("Ctrl+Super", &[
                edge(WIN, true, &[VK_LCONTROL, WIN]),
                edge(a, true, &[VK_LCONTROL, WIN, a]),
                edge(a, false, &[VK_LCONTROL, WIN]),
                edge(WIN, false, &[VK_LCONTROL]),
            ]),
            [Pressed, Released]
        );
        // The hook does not even queue it.
        let (sender, receiver) = mpsc::sync_channel(8);
        let delivery = Mutex::new(Some(HookCallbackState { sender, chord: chord("Ctrl+Super") }));
        let physical = HookPhysicalState::new();
        for (vk, down) in [(VK_LCONTROL, true), (WIN, true), (a, true), (a, false)] {
            record_and_deliver_edge(&physical, &delivery, vk, down, 0);
        }
        assert_eq!(receiver.try_iter().map(|edge| edge.vk).collect::<Vec<_>>(), [VK_LCONTROL, WIN]);
    }

    #[test]
    fn an_injected_modifier_never_starts_or_ends_a_take() {
        let injected = |vk, down, held: &[u32]| KeyEdge { injected: true, ..edge(vk, down, held) };
        assert!(events("Alt+Win", &[edge(VK_LMENU, true, &[VK_LMENU]), injected(WIN, true, &[VK_LMENU, WIN])]).is_empty());
        let mut reducer = Reducer::new(chord("Alt+Win"), &PressedKeys::NONE);
        assert_eq!(reducer.key(&edge(WIN, true, &[VK_LMENU, WIN])), Some(Pressed));
        assert_eq!(reducer.key(&injected(VK_LMENU, false, &[WIN])), None);
        assert_eq!(reducer.key(&injected(WIN, false, &[])), None);
        assert_eq!(reducer.key(&edge(WIN, false, &[VK_LMENU])), Some(Released));
    }

    #[test]
    fn a_dropped_last_release_of_a_modifier_chord_recovers_after_a_full_queue() {
        let (sender, receiver) = mpsc::sync_channel(2);
        let delivery = Mutex::new(Some(HookCallbackState { sender, chord: chord("Ctrl+Super") }));
        let physical = HookPhysicalState::new();
        record_and_deliver_edge(&physical, &delivery, VK_LCONTROL, true, 0);
        record_and_deliver_edge(&physical, &delivery, WIN, true, 0);
        // The queue is full. This is the last physical event in the test.
        record_and_deliver_edge(&physical, &delivery, WIN, false, 0);
        let mut reducer = Reducer::new(chord("Ctrl+Super"), &PressedKeys::NONE);
        let mut delivered = 0;
        let mut fired = Vec::new();
        for _ in 0..3 {
            let edge = next_edge(&receiver, &physical, &mut delivered).expect("open").expect("edge");
            fired.extend(reducer.key(&edge));
        }
        assert_eq!(fired, [Pressed, Released]);
    }

    fn delivery_fixture(capacity: usize) -> (HookPhysicalState, Mutex<Option<HookCallbackState>>, Receiver<KeyEdge>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let delivery = Mutex::new(Some(HookCallbackState { sender, chord: chord("Ctrl+Alt+Space") }));
        (HookPhysicalState::new(), delivery, receiver)
    }

    #[test]
    fn a_dropped_last_release_recovers_after_a_full_queue_without_another_key() {
        let (physical, delivery, receiver) = delivery_fixture(3);
        record_and_deliver_edge(&physical, &delivery, VK_LCONTROL, true, 0x1234);
        record_and_deliver_edge(&physical, &delivery, VK_LMENU, true, 0x1234);
        record_and_deliver_edge(&physical, &delivery, SPACE, true, 0x1234);
        // The queue is full. This is the last physical event in the test.
        record_and_deliver_edge(&physical, &delivery, SPACE, false, 0x5678);
        assert!(physical.resync_pending.load(Ordering::SeqCst));

        let mut reducer = Reducer::new(chord("Ctrl+Alt+Space"), &PressedKeys::NONE);
        let mut delivered = 0;
        let mut fired = Vec::new();
        for index in 0..4 {
            let edge = next_edge(&receiver, &physical, &mut delivered).expect("open").expect("edge");
            if index == 3 {
                assert!(edge.resynced);
                assert_eq!((edge.vk, edge.down), (SPACE, false));
                assert_eq!(edge.window, 0x5678, "the recovery keeps the captured window");
                assert!(!edge.keys.pressed(SPACE));
            }
            fired.extend(reducer.key(&edge));
        }
        assert_eq!(fired, [Pressed, Released]);
        assert!(next_edge(&receiver, &physical, &mut delivered).expect("open").is_none());
        assert!(!reducer.active);
    }

    #[test]
    fn delivery_lock_contention_preserves_the_final_release() {
        let (physical, delivery, receiver) = delivery_fixture(4);
        record_and_deliver_edge(&physical, &delivery, VK_LCONTROL, true, 0);
        record_and_deliver_edge(&physical, &delivery, VK_LMENU, true, 0);
        record_and_deliver_edge(&physical, &delivery, SPACE, true, 0);
        let held_slot = delivery.lock().expect("slot");
        record_and_deliver_edge(&physical, &delivery, SPACE, false, 0);
        drop(held_slot);

        let mut reducer = Reducer::new(chord("Ctrl+Alt+Space"), &PressedKeys::NONE);
        let mut delivered = 0;
        let mut fired = Vec::new();
        for _ in 0..4 {
            let edge = next_edge(&receiver, &physical, &mut delivered).expect("open").expect("edge");
            fired.extend(reducer.key(&edge));
        }
        assert_eq!(fired, [Pressed, Released]);
        assert!(!physical.snapshot().expect("snapshot").keys.pressed(SPACE));
    }

    #[test]
    fn a_queued_edge_older_than_a_recovery_snapshot_is_not_replayed() {
        let (physical, delivery, receiver) = delivery_fixture(4);
        record_and_deliver_edge(&physical, &delivery, VK_LCONTROL, true, 0);
        record_and_deliver_edge(&physical, &delivery, SPACE, true, 0);
        let stale = physical.snapshot().expect("snapshot");
        let mut delivered = 0;
        for _ in 0..2 {
            next_edge(&receiver, &physical, &mut delivered).expect("open").expect("edge");
        }
        let held_slot = delivery.lock().expect("slot");
        record_and_deliver_edge(&physical, &delivery, SPACE, false, 0);
        drop(held_slot);
        let recovered = next_edge(&receiver, &physical, &mut delivered).expect("open").expect("edge");
        assert!(recovered.resynced);
        let recovered_sequence = delivered;
        delivery.lock().expect("slot").as_ref().expect("state").sender.send(stale).expect("send");

        assert!(next_edge(&receiver, &physical, &mut delivered).expect("open").is_none());
        assert_eq!(delivered, recovered_sequence);
    }

    #[test]
    fn only_the_chords_keys_and_modifiers_are_queued_but_every_key_is_recorded() {
        let (physical, delivery, receiver) = delivery_fixture(8);
        record_and_deliver_edge(&physical, &delivery, 0x41, true, 0);
        record_and_deliver_edge(&physical, &delivery, VK_RSHIFT, true, 0);
        assert!(physical.snapshot().expect("snapshot").keys.pressed(0x41));
        let queued: Vec<u32> = receiver.try_iter().map(|edge| edge.vk).collect();
        assert_eq!(queued, [VK_RSHIFT]);
    }

    #[test]
    fn the_queue_ends_when_the_hook_is_gone() {
        let (physical, delivery, receiver) = delivery_fixture(4);
        record_and_deliver_edge(&physical, &delivery, SPACE, true, 0);
        *delivery.lock().expect("slot") = None;
        let mut delivered = 0;
        assert!(next_edge(&receiver, &physical, &mut delivered).expect("open").is_some(), "the last edge first");
        assert_eq!(next_edge(&receiver, &physical, &mut delivered).err(), Some(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn generic_modifier_codes_normalize_to_their_physical_side() {
        assert_eq!(normalize_modifier_vk(VK_CONTROL, 0x1d, 0), VK_LCONTROL);
        assert_eq!(normalize_modifier_vk(VK_CONTROL, 0x1d, LLKHF_EXTENDED), VK_RCONTROL);
        assert_eq!(normalize_modifier_vk(VK_MENU, 0x38, 0), VK_LMENU);
        assert_eq!(normalize_modifier_vk(VK_MENU, 0x38, LLKHF_EXTENDED), VK_RMENU);
        assert_eq!(normalize_modifier_vk(VK_SHIFT, 0x2a, 0), VK_LSHIFT);
        assert_eq!(normalize_modifier_vk(VK_SHIFT, 0x36, 0), VK_RSHIFT);
        assert_eq!(normalize_modifier_vk(VK_RCONTROL, 0x1d, 0), VK_RCONTROL);
        assert_eq!(normalize_modifier_vk(SPACE, 0x39, 0), SPACE);
    }
}
