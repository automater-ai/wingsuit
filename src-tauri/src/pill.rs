// SPDX-License-Identifier: MPL-2.0
//! The Windows dictation pill for hotkey takes, while Settings has it on.
//! Lite's arbiter (`dictation_hud.rs`) is the pattern and its messages are
//! the copy: "Listening…" with the live words, "Transcribing…", then a result
//! that hides after 3 s ("Pasted"), or stays until clicked when nothing was
//! pasted; a cancel hides it at once.
//!
//! [`Driver`] follows the take's state on every platform (so tests run it
//! with a fake pill); only [`native`] talks to the pill itself, through
//! `automater_dictation::native_hud` and Mini's `HudHost`.
// Off Windows only the tests drive it.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::{
    dictation::{Notify, TakeView},
    state::DictationPhase,
};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tauri::AppHandle;

const STARTING: &str = "Starting microphone…";
const LISTENING: &str = "Listening…";
const TRANSCRIBING: &str = "Transcribing…";
const PASTED: &str = "Pasted";
const NOT_PASTED: &str = "Saved in Voice · not pasted";
const NO_SPEECH: &str = "No speech detected";
const NOT_STARTED: &str = "Could not start dictation";
const FAILED: &str = "Something went wrong.";
/// Lite's result flash.
const HIDE_AFTER: Duration = Duration::from_secs(3);
/// A hovered pill waits for the pointer to leave.
const HOVER_RECHECK: Duration = Duration::from_millis(350);

/// What the driver asks of the pill.
pub trait Pill: Clone + Send + 'static {
    /// False when the pill is off or failed: then there is none this take.
    fn show_listening(&self, message: &str) -> bool;
    fn live(&self, text: &str, committed: usize);
    fn transcribing(&self, message: &str);
    fn finished(&self, ok: bool, message: &str);
    fn hide(&self);
    fn hovered(&self) -> bool;
}

/// Follows one take. `hides` counts takes and result flashes, so a hide
/// that was scheduled before a newer take began does nothing.
pub struct Driver<P: Pill> {
    pill: P,
    hides: Arc<AtomicU64>,
    hide_after: Duration,
    phase: DictationPhase,
    shown: bool,
}

impl<P: Pill> Driver<P> {
    pub fn new(pill: P, hides: Arc<AtomicU64>) -> Self {
        Self { pill, hides, hide_after: HIDE_AFTER, phase: DictationPhase::Idle, shown: false }
    }

    pub fn observe(&mut self, view: &TakeView) {
        let (was, now) = (self.phase, view.phase);
        self.phase = now;
        match now {
            DictationPhase::Listening if was != now => {
                self.hides.fetch_add(1, Ordering::SeqCst);
                self.shown = self.pill.show_listening(LISTENING);
            }
            DictationPhase::Listening if self.shown => {
                let text = match (view.live_text.is_empty(), view.live_tentative.is_empty()) {
                    (_, true) => view.live_text.clone(),
                    (true, false) => view.live_tentative.clone(),
                    (false, false) => format!("{} {}", view.live_text, view.live_tentative),
                };
                self.pill.live(&text, view.live_text.len());
            }
            DictationPhase::Transcribing if was != now && self.shown => self.pill.transcribing(TRANSCRIBING),
            DictationPhase::Result if was != now && self.shown => {
                let take = view.last_result.as_ref();
                if let Some(take) = take {
                    self.pill.live(&take.text, take.text.len());
                }
                if take.is_some_and(|take| take.inserted) {
                    self.pill.finished(true, PASTED);
                    self.schedule_hide();
                } else {
                    self.pill.finished(false, NOT_PASTED);
                }
            }
            DictationPhase::Idle if was == DictationPhase::Transcribing && self.shown => {
                self.pill.finished(false, NO_SPEECH);
            }
            DictationPhase::Idle if was == DictationPhase::Listening && self.shown => {
                self.pill.hide();
                self.shown = false;
            }
            DictationPhase::Error if was != now => {
                if self.shown {
                    self.pill.finished(false, FAILED);
                } else if self.pill.show_listening(STARTING) {
                    // A press that could not start: Lite shows why the same way.
                    self.shown = true;
                    self.pill.finished(false, NOT_STARTED);
                }
            }
            _ => {}
        }
    }

    fn schedule_hide(&self) {
        let token = self.hides.fetch_add(1, Ordering::SeqCst) + 1;
        let (pill, hides, delay) = (self.pill.clone(), Arc::clone(&self.hides), self.hide_after);
        let _ = thread::Builder::new().name("mini-pill-hide".into()).spawn(move || {
            thread::sleep(delay);
            while pill.hovered() && hides.load(Ordering::SeqCst) == token {
                thread::sleep(HOVER_RECHECK);
            }
            if hides.load(Ordering::SeqCst) == token {
                pill.hide();
            }
        });
    }
}

/// A hotkey take's `notify`, with the pill following it when this is
/// Windows and Settings has the pill on.
pub fn follow(app: &AppHandle, notify: Notify) -> Notify {
    #[cfg(windows)]
    {
        use tauri::Manager;
        if app.state::<crate::state::MiniHost>().current_settings().hud_enabled {
            return native::follow(app, notify);
        }
    }
    let _ = app;
    notify
}

/// App exit: closes the pill's window and thread.
pub fn shutdown() {
    #[cfg(windows)]
    automater_dictation::native_hud::shutdown();
}

#[cfg(windows)]
mod native {
    use super::{Driver, Pill};
    use crate::{dictation::Notify, state::MiniHost};
    use automater_dictation::native_hud::{self as hud, HudAction, HudHost, HudPhase};
    use std::{
        path::PathBuf,
        sync::{atomic::AtomicU64, Arc, Mutex, OnceLock, PoisonError},
    };
    use tauri::{AppHandle, Manager};

    /// Mini's answers to the pill: its buttons, the live level, the style dir.
    struct MiniHud(AppHandle);

    impl HudHost for MiniHud {
        fn on_action(&self, action: HudAction, phase: HudPhase) {
            // Asked on the pill's render thread: answer off it.
            let app = self.0.clone();
            let _ = std::thread::Builder::new().name("mini-pill-action".into()).spawn(move || {
                let host = app.state::<MiniHost>();
                match (action, phase) {
                    (HudAction::OpenApp, _) => crate::tray::show_window(&app),
                    (HudAction::Stop, HudPhase::Listening) => host.stop_take(),
                    (HudAction::Cancel, HudPhase::Listening) => host.cancel_take(),
                    // Nothing to stop while the words are worked out (the window's buttons are off too).
                    (_, HudPhase::Transcribing) => {}
                    _ => hud::hide(),
                }
            });
        }

        fn level(&self) -> f32 {
            crate::capture::level()
        }

        fn style_dir(&self) -> Option<PathBuf> {
            self.0.path().app_data_dir().ok()
        }
    }

    /// One host per process: the pill's style cache and render thread keep
    /// the first one they see (Lite's rule).
    fn host(app: &AppHandle) -> &'static Arc<dyn HudHost> {
        static HOST: OnceLock<Arc<dyn HudHost>> = OnceLock::new();
        HOST.get_or_init(|| Arc::new(MiniHud(app.clone())))
    }

    #[derive(Clone)]
    struct NativePill(AppHandle);

    impl Pill for NativePill {
        fn show_listening(&self, message: &str) -> bool {
            hud::try_show_listening(host(&self.0), message)
        }

        fn live(&self, text: &str, committed: usize) {
            hud::note_partial_transcript(text, committed);
        }

        fn transcribing(&self, message: &str) {
            hud::set_transcribing(message);
        }

        fn finished(&self, ok: bool, message: &str) {
            hud::set_finished(ok, message);
        }

        fn hide(&self) {
            hud::hide();
        }

        fn hovered(&self) -> bool {
            hud::is_hovered()
        }
    }

    pub fn follow(app: &AppHandle, notify: Notify) -> Notify {
        static HIDES: OnceLock<Arc<AtomicU64>> = OnceLock::new();
        let hides = Arc::clone(HIDES.get_or_init(Default::default));
        let driver = Mutex::new(Driver::new(NativePill(app.clone()), hides));
        let app = app.clone();
        Arc::new(move || {
            notify();
            let view = app.state::<MiniHost>().dictation.view();
            driver.lock().unwrap_or_else(PoisonError::into_inner).observe(&view);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Take;
    use std::{
        sync::{atomic::AtomicBool, Mutex},
        time::Instant,
    };

    #[derive(Clone, Default)]
    struct FakePill {
        calls: Arc<Mutex<Vec<String>>>,
        off: bool,
        hovered: Arc<AtomicBool>,
    }

    impl FakePill {
        fn record(&self, call: String) {
            self.calls.lock().expect("calls").push(call);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl Pill for FakePill {
        fn show_listening(&self, message: &str) -> bool {
            self.record(format!("show {message}"));
            !self.off
        }

        fn live(&self, text: &str, committed: usize) {
            self.record(format!("live {text} /{committed}"));
        }

        fn transcribing(&self, message: &str) {
            self.record(format!("transcribing {message}"));
        }

        fn finished(&self, ok: bool, message: &str) {
            self.record(format!("finished {ok} {message}"));
        }

        fn hide(&self) {
            self.record("hide".into());
        }

        fn hovered(&self) -> bool {
            self.hovered.load(Ordering::SeqCst)
        }
    }

    fn view(phase: DictationPhase, live: (&str, &str), result: Option<(&str, bool)>) -> TakeView {
        TakeView {
            phase,
            live_text: live.0.into(),
            live_tentative: live.1.into(),
            last_result: result.map(|(text, inserted)| Take {
                id: "take-1".into(),
                text: text.into(),
                at: "2026-11-11T10:00:00Z".into(),
                ts: None,
                engine: "local".into(),
                model: "parakeet-tdt-0.6b-v3".into(),
                inserted,
                duration_ms: None,
                kept: None,
                raw_text: None,
                dictionary_text: None,
                snippet_triggered: None,
                snippet_warning: None,
                lens: None,
                routed_to_pad: None,
            }),
            ..TakeView::default()
        }
    }

    fn driver(pill: &FakePill) -> Driver<FakePill> {
        let mut driver = Driver::new(pill.clone(), Arc::default());
        driver.hide_after = Duration::from_millis(30);
        driver
    }

    fn wait_for_hide(pill: &FakePill) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pill.calls().contains(&"hide".to_string()) {
            assert!(Instant::now() < deadline, "no hide: {:?}", pill.calls());
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_pasted_take_shows_listening_live_words_transcribing_then_a_flash_that_hides() {
        use DictationPhase::*;
        let pill = FakePill::default();
        let mut driver = driver(&pill);
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Listening, ("", "hello"), None));
        driver.observe(&view(Listening, ("hello", "world"), None));
        driver.observe(&view(Transcribing, ("hello", "world"), None));
        driver.observe(&view(Result, ("", ""), Some(("hello world.", true))));
        assert_eq!(
            pill.calls(),
            [
                "show Listening…",
                "live hello /0",
                "live hello world /5",
                "transcribing Transcribing…",
                "live hello world. /12",
                "finished true Pasted",
            ]
        );
        wait_for_hide(&pill);
    }

    #[test]
    fn nothing_pasted_or_nothing_heard_stays_until_clicked_and_a_cancel_hides_at_once() {
        use DictationPhase::*;
        let pill = FakePill::default();
        let mut driver = driver(&pill);
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Transcribing, ("", ""), None));
        driver.observe(&view(Result, ("", ""), Some(("hello", false))));
        assert_eq!(pill.calls().last().map(String::as_str), Some("finished false Saved in Voice · not pasted"));
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Transcribing, ("", ""), None));
        driver.observe(&view(Idle, ("", ""), None));
        assert_eq!(pill.calls().last().map(String::as_str), Some("finished false No speech detected"));
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Idle, ("", ""), None));
        assert_eq!(pill.calls().last().map(String::as_str), Some("hide"));
        thread::sleep(Duration::from_millis(80));
        assert_eq!(pill.calls().iter().filter(|call| *call == "hide").count(), 1, "no flash hid anything else");
    }

    #[test]
    fn a_refused_press_and_a_failed_take_say_so_and_an_off_pill_shows_nothing() {
        use DictationPhase::*;
        let pill = FakePill::default();
        driver(&pill).observe(&view(Error, ("", ""), None));
        assert_eq!(pill.calls(), ["show Starting microphone…", "finished false Could not start dictation"]);

        let pill = FakePill::default();
        let mut failed = driver(&pill);
        failed.observe(&view(Listening, ("", ""), None));
        failed.observe(&view(Error, ("", ""), None));
        assert_eq!(pill.calls().last().map(String::as_str), Some("finished false Something went wrong."));

        let off = FakePill { off: true, ..FakePill::default() };
        let mut quiet = driver(&off);
        for phase in [Listening, Listening, Transcribing, Result, Idle] {
            quiet.observe(&view(phase, ("hi", ""), Some(("hi", true))));
        }
        assert_eq!(off.calls(), ["show Listening…"], "an off pill is asked once, then left alone");
    }

    #[test]
    fn a_hovered_flash_waits_and_a_new_take_cancels_the_pending_hide() {
        use DictationPhase::*;
        let pill = FakePill::default();
        pill.hovered.store(true, Ordering::SeqCst);
        let mut driver = driver(&pill);
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Transcribing, ("", ""), None));
        driver.observe(&view(Result, ("", ""), Some(("hi", true))));
        thread::sleep(Duration::from_millis(100));
        assert!(!pill.calls().contains(&"hide".to_string()), "hovered: still shown");
        pill.hovered.store(false, Ordering::SeqCst);
        wait_for_hide(&pill);

        let pill = FakePill::default();
        let mut driver = super::Driver::new(pill.clone(), Arc::default());
        driver.hide_after = Duration::from_millis(60);
        driver.observe(&view(Listening, ("", ""), None));
        driver.observe(&view(Result, ("", ""), Some(("hi", true))));
        driver.observe(&view(Listening, ("", ""), None));
        thread::sleep(Duration::from_millis(150));
        assert!(!pill.calls().contains(&"hide".to_string()), "the next take keeps its pill");
    }
}
