// SPDX-License-Identifier: MPL-2.0
//! The global dictation hotkey. Mini follows Lite's listener rule
//! (`bootstrap_voice_listener` and its owner monitor): it holds
//! `dictation-owner.lock` while the hotkey is armed, arms only while the seat
//! is free or already its own, and the 2 s owner poll disarms it when another
//! live app owns the seat ([`crate::state::MiniHost::poll_seat`]).
//!
//! Windows hears the hotkey through Lite's low-level key listener
//! ([`NativeRegistrar`], [`crate::keys`]), which only watches keys, so another
//! app registering the same combination cannot shut Mini out, and it hears
//! a chord of modifiers only (`Ctrl+Win`); macOS and Linux register a key
//! chord through `automater-hotkey` ([`PluginRegistrar`]).
//! Either way a handler only records the key change and hands it to one
//! worker thread, which starts and stops takes in the order the keys arrived.
//! The plugin calls its handler on the event-loop thread and registering
//! waits for that thread, so nothing that the event-loop thread also locks is
//! held across it.

use crate::{
    keys, paste,
    settings::HotkeyMode,
    state::{DictationPhase, HotkeyState},
};
use std::{
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};
use automater_hotkey::{GlobalShortcutManager, Modifiers, Shortcut, ShortcutState};

/// The lock's `takeoverReason` while Mini's hotkey holds the seat.
pub const ARM_REASON: &str = "hotkey";
/// Lite's reason for the user's explicit Take over (`voice_dictation_owner_takeover`).
pub const TAKE_OVER_REASON: &str = "manual-takeover";
/// A combination the system refused is tried again this often, not every poll.
const RETRY: Duration = Duration::from_secs(30);
/// While armed, whether another app holds the combination is asked again
/// this often (and at every arm and change).
const SHARED_CHECK: Duration = Duration::from_secs(30);

/// `settings.hotkey`: a key with its modifiers, or, on Windows, a chord of
/// modifiers only (`Ctrl+Super`), which only the key listener can hear.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Combination {
    Key(Shortcut),
    Modifiers(Modifiers),
}

impl Combination {
    /// For logs and tests, in the plugin's spelling.
    pub fn into_string(self) -> String {
        match self {
            Self::Key(shortcut) => shortcut.into_string(),
            Self::Modifiers(mods) => [
                (Modifiers::SHIFT, "shift"),
                (Modifiers::CONTROL, "control"),
                (Modifiers::ALT, "alt"),
                (Modifiers::SUPER, "super"),
            ]
            .into_iter()
            .filter(|(modifier, _)| mods.contains(*modifier))
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
            .join("+"),
        }
    }
}

/// `settings.hotkey` as a [`Combination`] (`Win` and `Meta` name Super).
pub fn parse(hotkey: &str) -> Result<Combination, String> {
    parse_for(hotkey, cfg!(windows))
}

/// [`parse`] as it answers on Windows or elsewhere. Only Windows hears a
/// chord of modifiers only (the plugin cannot register one), and Windows
/// hears a key only through its virtual key: otherwise `invalid_hotkey`.
pub(crate) fn parse_for(hotkey: &str, windows: bool) -> Result<Combination, String> {
    let invalid = || "invalid_hotkey".to_string();
    let modifiers: Option<Vec<Modifiers>> = hotkey.split('+').map(modifier).collect();
    if let Some(modifiers) = modifiers {
        // Lite's recorder rule: two modifiers or more, one of them Ctrl, Alt
        // or Win (Shift alone never counts).
        let mods = modifiers.into_iter().fold(Modifiers::empty(), |all, one| all | one);
        let groups = [Modifiers::CONTROL, Modifiers::ALT, Modifiers::SHIFT, Modifiers::SUPER]
            .into_iter()
            .filter(|group| mods.contains(*group))
            .count();
        let real = mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER);
        return if windows && groups >= 2 && real { Ok(Combination::Modifiers(mods)) } else { Err(invalid()) };
    }
    let parts: Vec<&str> = hotkey
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "win" | "meta" => "Super",
            _ => part.trim(),
        })
        .collect();
    let shortcut = Shortcut::from_str(&parts.join("+")).map_err(|_| invalid())?;
    if windows && keys::virtual_key(shortcut.key).is_none() {
        return Err(invalid());
    }
    Ok(Combination::Key(shortcut))
}

/// One part of a hotkey as a modifier, by the names the recorder writes.
fn modifier(part: &str) -> Option<Modifiers> {
    match part.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "alt" | "option" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "super" | "win" | "meta" | "cmd" | "command" => Some(Modifiers::SUPER),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Press {
    Start,
    Stop,
}

/// Toggle: a press starts a take and the next press stops it (a press while
/// the take is transcribing does nothing). Hold: press starts, release stops.
pub fn press_action(mode: HotkeyMode, key: ShortcutState, phase: DictationPhase) -> Option<Press> {
    match (mode, key) {
        (HotkeyMode::Toggle, ShortcutState::Pressed) => match phase {
            DictationPhase::Listening => Some(Press::Stop),
            DictationPhase::Transcribing => None,
            _ => Some(Press::Start),
        },
        (HotkeyMode::Toggle, ShortcutState::Released) => None,
        (HotkeyMode::Hold, ShortcutState::Pressed) => Some(Press::Start),
        (HotkeyMode::Hold, ShortcutState::Released) => Some(Press::Stop),
    }
}

/// What the handler hands the worker: the key change and, for a press, the
/// window that was in front (read before anything of Mini's can take focus).
pub struct KeyEvent {
    pub state: ShortcutState,
    pub target: Option<paste::Target>,
}

/// Registers Mini's one hotkey with the system. Tests bring a fake, so no
/// test registers a real global hotkey.
pub trait Registrar: Send + Sync {
    fn register(&self, combination: Combination) -> Result<(), String>;
    fn unregister(&self, combination: Combination);
    /// Whether another app has registered `combination` too, so both react
    /// (only a listener that hears it beside such an app can say yes).
    fn shared(&self, _combination: Combination) -> bool {
        false
    }
}

/// No registrar yet (the real one needs the running app).
pub struct NoRegistrar;

impl Registrar for NoRegistrar {
    fn register(&self, _combination: Combination) -> Result<(), String> {
        Err("no registrar".into())
    }

    fn unregister(&self, _combination: Combination) {}
}

/// The global shortcut manager, with a handler that queues every key change for the worker.
/// It cannot register a chord of modifiers only.
pub struct PluginRegistrar {
    pub manager: GlobalShortcutManager,
    pub keys: mpsc::Sender<KeyEvent>,
}

impl Registrar for PluginRegistrar {
    fn register(&self, combination: Combination) -> Result<(), String> {
        let Combination::Key(shortcut) = combination else {
            return Err("the global shortcut manager cannot register a chord of modifiers only".into());
        };
        let keys = self.keys.clone();
        self.manager
            .on_shortcut(shortcut, move |_shortcut, event| {
                let target = (event.state == ShortcutState::Pressed).then(paste::foreground).flatten();
                let _ = keys.send(KeyEvent { state: event.state, target });
            })
            .map_err(|error| error.to_string())
    }

    fn unregister(&self, combination: Combination) {
        let Combination::Key(shortcut) = combination else { return };
        if let Err(error) = self.manager.unregister(shortcut) {
            eprintln!("[mini] hotkey: unregister failed: {error}");
        }
    }
}

/// Windows: the key listener ([`crate::keys`]), which hears the combination
/// whatever other apps registered; the plugin for an arm where the hook
/// cannot be installed, except for a chord of modifiers only, which then
/// cannot be armed. One listener runs at a time, so a new combination
/// replaces the running one, and the old one comes back if the new one
/// cannot start at all.
#[cfg(windows)]
pub struct NativeRegistrar {
    plugin: PluginRegistrar,
    keys: mpsc::Sender<KeyEvent>,
    active: Mutex<Option<(Combination, Backend)>>,
}

#[cfg(windows)]
enum Backend {
    Hook(keys::native::Listener),
    Plugin,
}

#[cfg(windows)]
impl NativeRegistrar {
    pub fn new(plugin: PluginRegistrar, keys: mpsc::Sender<KeyEvent>) -> Self {
        Self { plugin, keys, active: Mutex::new(None) }
    }

    fn start(&self, combination: Combination) -> Result<Backend, String> {
        let chord = keys::Chord::of(combination).ok_or_else(|| "no virtual key".to_string());
        match chord.and_then(|chord| keys::native::Listener::start(chord, self.keys.clone())) {
            Ok(listener) => Ok(Backend::Hook(listener)),
            // Only the listener hears a chord of modifiers only.
            Err(error) if matches!(combination, Combination::Modifiers(_)) => Err(error),
            Err(error) => {
                eprintln!("[mini] hotkey: the key listener did not start ({error}); registering the combination instead");
                self.plugin.register(combination).map(|()| Backend::Plugin)
            }
        }
    }

    fn stop(&self, combination: Combination, backend: Backend) {
        match backend {
            Backend::Hook(listener) => listener.stop(),
            Backend::Plugin => self.plugin.unregister(combination),
        }
    }
}

#[cfg(windows)]
impl Registrar for NativeRegistrar {
    fn register(&self, combination: Combination) -> Result<(), String> {
        let mut active = lock(&self.active);
        let previous = active.take().map(|(old, backend)| {
            self.stop(old, backend);
            old
        });
        match self.start(combination) {
            Ok(backend) => {
                *active = Some((combination, backend));
                Ok(())
            }
            Err(error) => {
                // The caller keeps the old combination: put it back.
                *active = previous.and_then(|old| self.start(old).ok().map(|backend| (old, backend)));
                Err(error)
            }
        }
    }

    fn unregister(&self, combination: Combination) {
        let mut active = lock(&self.active);
        if active.as_ref().is_some_and(|(current, _)| *current == combination) {
            if let Some((old, backend)) = active.take() {
                self.stop(old, backend);
            }
        }
    }

    /// Asks the system only while the hook listens: with the plugin Mini
    /// holds the registration itself. A chord of modifiers only is never
    /// asked about (`RegisterHotKey` cannot hold one): `armed`.
    fn shared(&self, combination: Combination) -> bool {
        let hooked = matches!(&*lock(&self.active), Some((current, Backend::Hook(_))) if *current == combination);
        hooked && keys::Chord::of(combination).is_some_and(|chord| keys::native::registered_elsewhere(&chord))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The armed combination, if any.
pub struct Hotkey {
    pub registrar: Box<dyn Registrar>,
    current: Mutex<Option<Combination>>,
    /// Set while a hotkey is armed; a take ending keeps the seat while it is.
    pub armed: Arc<AtomicBool>,
    /// Set once shutdown begins so background seat-poll never re-registers a shortcut.
    shutting_down: AtomicBool,
    /// Set by `disarm()` so an in-flight registration racing with `disarm()` rolls back
    /// instead of committing a stale shortcut.
    disarmed: AtomicBool,
    /// Monotonic transition epoch bumped on every arm/rebind/disarm/shutdown so
    /// `self.current` is never held across OS registrar calls (which dispatch
    /// synchronously to the main thread on macOS).
    generation: AtomicU64,
    /// The combination the system last refused and when to try it again.
    refused: Mutex<Option<(Combination, Instant)>>,
    /// Set while armed when another app has registered the same combination.
    shared: AtomicBool,
    /// When [`Hotkey::shared`] was last asked of the system.
    asked: Mutex<Option<Instant>>,
}

impl Hotkey {
    pub fn new(registrar: Box<dyn Registrar>) -> Self {
        Self {
            registrar,
            current: Mutex::new(None),
            armed: Arc::new(AtomicBool::new(false)),
            shutting_down: AtomicBool::new(false),
            disarmed: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            refused: Mutex::new(None),
            shared: AtomicBool::new(false),
            asked: Mutex::new(None),
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Permanently disarms the hotkey for application teardown so background
    /// seat-poll threads never re-register shortcuts during exit.
    #[cfg_attr(not(any(feature = "private-updater", test)), allow(dead_code))]
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.disarm();
    }

    /// What the window says about the hotkey; `wanted` is the saved
    /// combination, so a refusal of an older one reads as standby.
    pub fn status(&self, wanted: Option<Combination>) -> HotkeyState {
        if self.is_armed() {
            return if self.shared.load(Ordering::SeqCst) { HotkeyState::Shared } else { HotkeyState::Armed };
        }
        match (*lock(&self.refused), wanted) {
            (Some((refused, _)), Some(wanted)) if refused == wanted => HotkeyState::Refused,
            _ => HotkeyState::Standby,
        }
    }

    /// False while `combination` waits out a refusal (the poll's retry pace).
    pub fn may_retry(&self, combination: Combination) -> bool {
        let refused = *lock(&self.refused);
        refused.is_none_or(|(refused, at)| refused != combination || Instant::now() >= at)
    }

    /// Registers `combination` in place of whatever was armed; the system's
    /// refusal answers `hotkey_unavailable` and leaves nothing armed.
    ///
    /// Never holds `self.current` across `self.registrar` calls so macOS main-thread
    /// Carbon dispatch can never AB-BA deadlock with `RunEvent::Exit` calling `disarm()`.
    pub fn arm(&self, combination: Combination) -> Result<(), String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("hotkey_unavailable".into());
        }
        let (old, my_gen) = {
            let mut current = lock(&self.current);
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err("hotkey_unavailable".into());
            }
            if *current == Some(combination) {
                return Ok(());
            }
            self.disarmed.store(false, Ordering::SeqCst);
            let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let old = current.take();
            if old.is_some() {
                self.armed.store(false, Ordering::SeqCst);
                self.shared.store(false, Ordering::SeqCst);
            }
            (old, my_gen)
        };

        if let Some(old) = old {
            self.registrar.unregister(old);
        }

        if self.shutting_down.load(Ordering::SeqCst)
            || self.disarmed.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != my_gen
        {
            return Err("hotkey_unavailable".into());
        }

        match self.registrar.register(combination) {
            Ok(()) => {
                let committed = {
                    let mut current = lock(&self.current);
                    if self.shutting_down.load(Ordering::SeqCst)
                        || self.disarmed.load(Ordering::SeqCst)
                        || self.generation.load(Ordering::SeqCst) != my_gen
                    {
                        false
                    } else {
                        *current = Some(combination);
                        *lock(&self.refused) = None;
                        self.armed.store(true, Ordering::SeqCst);
                        true
                    }
                };
                if !committed {
                    let still_same_armed = *lock(&self.current) == Some(combination);
                    if !still_same_armed {
                        self.registrar.unregister(combination);
                    }
                    return Err("hotkey_unavailable".into());
                }
                self.ask_shared_if_gen(combination, my_gen);
                Ok(())
            }
            Err(error) => {
                let current = lock(&self.current);
                if !self.shutting_down.load(Ordering::SeqCst)
                    && !self.disarmed.load(Ordering::SeqCst)
                    && self.generation.load(Ordering::SeqCst) == my_gen
                {
                    self.armed.store(false, Ordering::SeqCst);
                    self.shared.store(false, Ordering::SeqCst);
                    let mut refused = lock(&self.refused);
                    if (*refused).is_none_or(|(last, _)| last != combination) {
                        eprintln!("[mini] hotkey: {} was refused: {error}", combination.into_string());
                    }
                    *refused = Some((combination, Instant::now() + RETRY));
                }
                drop(current);
                Err("hotkey_unavailable".into())
            }
        }
    }

    /// Off while another app owns dictation: nothing is armed and nothing
    /// counts as refused, so a free seat tries the combination at once.
    ///
    /// Releases `self.current` before calling `self.registrar.unregister` so
    /// main-thread teardown can never AB-BA deadlock with background registration.
    pub fn disarm(&self) {
        self.disarmed.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        let old = {
            let mut current = lock(&self.current);
            let old = current.take();
            self.armed.store(false, Ordering::SeqCst);
            self.shared.store(false, Ordering::SeqCst);
            *lock(&self.asked) = None;
            *lock(&self.refused) = None;
            old
        };
        if let Some(old) = old {
            self.registrar.unregister(old);
        }
    }

    /// While armed, asks again whether another app holds the combination,
    /// at most every [`SHARED_CHECK`] (the 2 s poll calls this).
    pub fn recheck_shared(&self) {
        if self.shutting_down.load(Ordering::SeqCst) || self.disarmed.load(Ordering::SeqCst) {
            return;
        }
        let (combination, my_gen) = {
            let current = lock(&self.current);
            let Some(combination) = *current else { return };
            if lock(&self.asked).is_some_and(|at| at.elapsed() < SHARED_CHECK) {
                return;
            }
            (combination, self.generation.load(Ordering::SeqCst))
        };
        self.ask_shared_if_gen(combination, my_gen);
    }

    /// Queries the registrar without holding `self.current`, committing only if
    /// the armed state has not changed since `expected_gen`.
    fn ask_shared_if_gen(&self, combination: Combination, expected_gen: u64) {
        let is_shared = self.registrar.shared(combination);
        let current = lock(&self.current);
        if !self.shutting_down.load(Ordering::SeqCst)
            && !self.disarmed.load(Ordering::SeqCst)
            && self.generation.load(Ordering::SeqCst) == expected_gen
            && *current == Some(combination)
        {
            self.shared.store(is_shared, Ordering::SeqCst);
            *lock(&self.asked) = Some(Instant::now());
        }
    }

    /// A Settings change: the new combination replaces an armed one, or the
    /// old one stays (`hotkey_unavailable`). Nothing armed: nothing to do, the
    /// next arm uses the saved setting.
    pub fn rebind(&self, combination: Combination) -> Result<(), String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("hotkey_unavailable".into());
        }
        let (old, my_gen) = {
            let current = lock(&self.current);
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err("hotkey_unavailable".into());
            }
            let Some(old) = *current else { return Ok(()) };
            if old == combination {
                return Ok(());
            }
            let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
            (old, my_gen)
        };
        // The new one first (without holding `self.current`): if the system refuses it,
        // the old one never left.
        self.registrar.register(combination).map_err(|error| {
            eprintln!("[mini] hotkey: {} was refused: {error}", combination.into_string());
            "hotkey_unavailable".to_string()
        })?;
        let committed = {
            let mut current = lock(&self.current);
            if self.shutting_down.load(Ordering::SeqCst)
                || self.disarmed.load(Ordering::SeqCst)
                || self.generation.load(Ordering::SeqCst) != my_gen
                || *current != Some(old)
            {
                false
            } else {
                *current = Some(combination);
                true
            }
        };
        if !committed {
            let still_same_armed = *lock(&self.current) == Some(combination);
            if !still_same_armed {
                self.registrar.unregister(combination);
            }
            return Err("hotkey_unavailable".to_string());
        }
        let old_rearmed = *lock(&self.current) == Some(old);
        if !old_rearmed {
            self.registrar.unregister(old);
        }
        self.ask_shared_if_gen(combination, my_gen);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Records what would have been registered; refuses what it is told to,
    /// and says another app holds what is in `others` (each ask in `asked`).
    #[derive(Default)]
    pub(crate) struct FakeRegistrar {
        pub(crate) registered: Arc<Mutex<Vec<String>>>,
        pub(crate) attempts: Arc<Mutex<Vec<String>>>,
        pub(crate) refuse: Arc<Mutex<Vec<String>>>,
        pub(crate) others: Arc<Mutex<Vec<String>>>,
        pub(crate) asked: Arc<Mutex<Vec<String>>>,
    }

    impl Registrar for FakeRegistrar {
        fn register(&self, combination: Combination) -> Result<(), String> {
            let name = combination.into_string();
            lock(&self.attempts).push(name.clone());
            if lock(&self.refuse).contains(&name) {
                return Err("already registered".into());
            }
            lock(&self.registered).push(name);
            Ok(())
        }

        fn unregister(&self, combination: Combination) {
            let name = combination.into_string();
            lock(&self.registered).retain(|entry| *entry != name);
        }

        fn shared(&self, combination: Combination) -> bool {
            let name = combination.into_string();
            lock(&self.asked).push(name.clone());
            lock(&self.others).contains(&name)
        }
    }

    #[test]
    fn settings_hotkeys_parse_into_key_chords_on_every_os() {
        for windows in [true, false] {
            let names = |hotkey: &str| parse_for(hotkey, windows).map(Combination::into_string);
            assert_eq!(names("Ctrl+Alt+Space"), names("control+alt+space"));
            assert!(matches!(parse_for("Ctrl+Alt+Space", windows), Ok(Combination::Key(_))));
            assert_eq!(names("Win+F9"), names("Super+F9"));
            assert_eq!(names("Meta+F9"), names("Super+F9"));
            assert!(names("Ctrl+Shift+D").is_ok());
            for bad in ["", "Ctrl+", "Ctrl+Alt+Nope", "Space+Ctrl"] {
                assert_eq!(names(bad), Err("invalid_hotkey".to_string()), "{bad}");
            }
        }
    }

    #[test]
    fn modifier_chords_parse_on_windows_only_by_lites_recorder_rule() {
        let chord = |hotkey: &str| parse_for(hotkey, true);
        let mods = |hotkey: &str| match chord(hotkey) {
            Ok(Combination::Modifiers(mods)) => mods,
            other => panic!("{hotkey}: {other:?}"),
        };
        assert_eq!(mods("Ctrl+Super"), Modifiers::CONTROL | Modifiers::SUPER);
        assert_eq!(mods("Alt+Super"), Modifiers::ALT | Modifiers::SUPER);
        assert_eq!(mods("Ctrl+Win"), mods("ctrl+meta"));
        assert_eq!(mods("Ctrl+Alt"), Modifiers::CONTROL | Modifiers::ALT);
        assert_eq!(mods("Ctrl+Shift"), Modifiers::CONTROL | Modifiers::SHIFT);
        assert_eq!(mods("Shift+Super"), Modifiers::SHIFT | Modifiers::SUPER);
        assert_eq!(mods("Ctrl+Alt+Shift+Super"), Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT | Modifiers::SUPER);
        assert_eq!(chord("Ctrl+Super").map(Combination::into_string), Ok("control+super".to_string()));
        // One modifier, a modifier named twice, or Shift alone is no chord.
        for bad in ["Ctrl", "Win", "Shift", "Ctrl+Ctrl", "Shift+Shift", "Ctrl+Super+"] {
            assert_eq!(chord(bad), Err("invalid_hotkey".to_string()), "{bad}");
        }
        // macOS and Linux register through the plugin, which cannot hold one.
        for hotkey in ["Ctrl+Super", "Alt+Super", "Ctrl+Alt", "Ctrl+Win", "Ctrl+Shift"] {
            assert_eq!(parse_for(hotkey, false), Err("invalid_hotkey".to_string()), "{hotkey}");
        }
        assert_eq!(parse("Ctrl+Super").is_ok(), cfg!(windows));
    }

    #[test]
    fn toggle_presses_start_and_stop_and_hold_follows_the_key() {
        use DictationPhase::*;
        use ShortcutState::*;
        let toggle = |key, phase| press_action(HotkeyMode::Toggle, key, phase);
        let hold = |key, phase| press_action(HotkeyMode::Hold, key, phase);
        for phase in [Idle, Result, Error] {
            assert_eq!(toggle(Pressed, phase), Some(Press::Start));
        }
        assert_eq!(toggle(Pressed, Listening), Some(Press::Stop));
        assert_eq!(toggle(Pressed, Transcribing), None);
        assert_eq!(toggle(Released, Listening), None);
        assert_eq!(hold(Pressed, Idle), Some(Press::Start));
        assert_eq!(hold(Released, Listening), Some(Press::Stop));
    }

    #[test]
    fn a_refused_combination_leaves_nothing_armed_and_waits_before_a_retry() {
        let fake = FakeRegistrar::default();
        let (registered, refuse) = (Arc::clone(&fake.registered), Arc::clone(&fake.refuse));
        let hotkey = Hotkey::new(Box::new(fake));
        let space = parse("Ctrl+Alt+Space").expect("shortcut");
        let d = parse("Ctrl+Shift+D").expect("shortcut");
        refuse.lock().expect("refuse").push(space.into_string());
        assert_eq!(hotkey.arm(space), Err("hotkey_unavailable".into()));
        assert!(!hotkey.is_armed());
        assert!(!hotkey.may_retry(space), "a refusal is not retried at once");
        assert!(hotkey.may_retry(d), "another combination may be tried");
        refuse.lock().expect("refuse").clear();
        assert_eq!(hotkey.arm(space), Ok(()), "an explicit arm does not wait");
        assert!(hotkey.is_armed() && hotkey.may_retry(space));

        // A change applies at once; a refused change keeps the old one.
        assert_eq!(hotkey.rebind(d), Ok(()));
        assert_eq!(registered.lock().expect("registered").as_slice(), [d.into_string()]);
        refuse.lock().expect("refuse").push(space.into_string());
        assert_eq!(hotkey.rebind(space), Err("hotkey_unavailable".into()));
        assert_eq!(registered.lock().expect("registered").as_slice(), [d.into_string()]);
        assert!(hotkey.is_armed());
        hotkey.disarm();
        assert!(!hotkey.is_armed() && registered.lock().expect("registered").is_empty());
        assert_eq!(hotkey.rebind(space), Ok(()), "nothing armed: the setting waits for the next arm");
    }

    #[test]
    fn the_status_follows_arming_a_refusal_and_the_saved_combination() {
        let fake = FakeRegistrar::default();
        let refuse = Arc::clone(&fake.refuse);
        let hotkey = Hotkey::new(Box::new(fake));
        let space = parse("Ctrl+Alt+Space").expect("shortcut");
        let d = parse("Ctrl+Shift+D").expect("shortcut");
        assert_eq!(hotkey.status(Some(space)), HotkeyState::Standby, "nothing tried yet");
        refuse.lock().expect("refuse").push(space.into_string());
        assert!(hotkey.arm(space).is_err());
        assert_eq!(hotkey.status(Some(space)), HotkeyState::Refused);
        assert_eq!(hotkey.status(Some(d)), HotkeyState::Standby, "the refusal was of another combination");
        assert_eq!(hotkey.status(None), HotkeyState::Standby);
        hotkey.disarm();
        assert_eq!(hotkey.status(Some(space)), HotkeyState::Standby, "standing by forgets the refusal");
        assert!(hotkey.may_retry(space));
        assert_eq!(hotkey.arm(d), Ok(()));
        assert_eq!(hotkey.status(Some(d)), HotkeyState::Armed);
    }

    #[test]
    fn the_shared_check_runs_at_arm_and_change_then_every_30_seconds() {
        let fake = FakeRegistrar::default();
        let (others, asked) = (Arc::clone(&fake.others), Arc::clone(&fake.asked));
        let hotkey = Hotkey::new(Box::new(fake));
        let space = parse("Ctrl+Alt+Space").expect("shortcut");
        let d = parse("Ctrl+Shift+D").expect("shortcut");
        others.lock().expect("others").push(space.into_string());
        hotkey.recheck_shared();
        assert!(asked.lock().expect("asked").is_empty(), "nothing armed: nothing to ask");
        assert_eq!(hotkey.arm(space), Ok(()));
        assert_eq!(hotkey.status(Some(space)), HotkeyState::Shared);
        hotkey.recheck_shared();
        assert_eq!(asked.lock().expect("asked").len(), 1, "not again within 30 s");

        // The other app lets go; the next check, 30 s on, says so.
        others.lock().expect("others").clear();
        *lock(&hotkey.asked) = Instant::now().checked_sub(SHARED_CHECK);
        hotkey.recheck_shared();
        assert_eq!(asked.lock().expect("asked").len(), 2);
        assert_eq!(hotkey.status(Some(space)), HotkeyState::Armed);

        // A change asks about the new combination at once.
        others.lock().expect("others").push(d.into_string());
        assert_eq!(hotkey.rebind(d), Ok(()));
        assert_eq!(asked.lock().expect("asked").last(), Some(&d.into_string()));
        assert_eq!(hotkey.status(Some(d)), HotkeyState::Shared);
        hotkey.disarm();
        assert_eq!(hotkey.status(Some(d)), HotkeyState::Standby);
        hotkey.recheck_shared();
        assert_eq!(asked.lock().expect("asked").len(), 3);
    }

    struct BlockingRegistrar {
        block_target: String,
        entered_tx: Mutex<Option<mpsc::Sender<()>>>,
        release_rx: Mutex<Option<mpsc::Receiver<()>>>,
        registered: Arc<Mutex<Vec<String>>>,
        attempts: Arc<Mutex<Vec<String>>>,
    }

    impl Registrar for BlockingRegistrar {
        fn register(&self, combination: Combination) -> Result<(), String> {
            let name = combination.into_string();
            lock(&self.attempts).push(name.clone());
            if name == self.block_target {
                if let Some(tx) = lock(&self.entered_tx).take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = lock(&self.release_rx).take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            lock(&self.registered).push(name);
            Ok(())
        }

        fn unregister(&self, combination: Combination) {
            let name = combination.into_string();
            lock(&self.registered).retain(|entry| *entry != name);
        }
    }

    #[test]
    fn disarm_does_not_deadlock_while_register_blocks_and_rolls_back_stale_arm() {
        let space = parse("Ctrl+Alt+Space").expect("shortcut");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let registered = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let hotkey = Arc::new(Hotkey::new(Box::new(BlockingRegistrar {
            block_target: space.into_string(),
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            registered: Arc::clone(&registered),
            attempts: Arc::clone(&attempts),
        })));

        let bg = Arc::clone(&hotkey);
        let worker = std::thread::spawn(move || bg.arm(space));

        // Wait until the background seat-poll thread is blocked inside OS register().
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("background arm must enter registrar.register");

        // Simulating macOS RunEvent::Exit on the main thread: disarm() must complete
        // immediately without blocking on `self.current`!
        let disarm_start = Instant::now();
        hotkey.disarm();
        assert!(
            disarm_start.elapsed() < Duration::from_millis(200),
            "disarm() blocked while register() was in flight"
        );

        // Now allow the main-thread dispatch to finish; stale arm must roll back cleanly.
        release_tx.send(()).expect("release register");
        let arm_result = worker.join().expect("arm thread join");
        assert_eq!(arm_result, Err("hotkey_unavailable".into()));
        assert!(!hotkey.is_armed());
        assert!(
            registered.lock().expect("registered").is_empty(),
            "stale registration must be rolled back after concurrent disarm"
        );
    }

    #[test]
    fn shutdown_blocks_new_registrations_and_rolls_back_in_flight_rebind() {
        let space = parse("Ctrl+Alt+Space").expect("shortcut");
        let d = parse("Ctrl+Shift+D").expect("shortcut");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let registered = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let hotkey = Arc::new(Hotkey::new(Box::new(BlockingRegistrar {
            block_target: d.into_string(),
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            registered: Arc::clone(&registered),
            attempts: Arc::clone(&attempts),
        })));

        assert_eq!(hotkey.arm(space), Ok(()));
        assert!(hotkey.is_armed());

        let bg = Arc::clone(&hotkey);
        let worker = std::thread::spawn(move || bg.rebind(d));

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("background rebind must enter registrar.register");

        // Shutdown disarms immediately without waiting on in-flight register(d).
        hotkey.shutdown();
        assert!(!hotkey.is_armed());

        release_tx.send(()).expect("release rebind register");
        let rebind_result = worker.join().expect("rebind thread join");
        assert_eq!(rebind_result, Err("hotkey_unavailable".into()));
        assert!(!hotkey.is_armed());
        assert!(
            registered.lock().expect("registered").is_empty(),
            "both old and in-flight rebound shortcuts must be unregistered on shutdown"
        );

        // Seat-poll attempting to re-arm during shutdown must be rejected without calling registrar.
        let attempts_before = attempts.lock().expect("attempts").len();
        assert_eq!(hotkey.arm(space), Err("hotkey_unavailable".into()));
        assert_eq!(
            attempts.lock().expect("attempts").len(),
            attempts_before,
            "shutdown must prevent background seat-poll from invoking registrar.register"
        );
    }
}
