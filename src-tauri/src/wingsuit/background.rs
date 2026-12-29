// SPDX-License-Identifier: MPL-2.0
//! Background on Windows: an order works inside another app and leaves the mouse, the
//! keyboard and the window in front to the person.
//!
//! `automater_os_control` carries out the steps. Here is what they mean for an order: that it
//! ends at a step only Drive can do, and that nothing crosses over to Drive or to another app.
//! On other systems Background uses the real mouse. The one app that it works in is the matter
//! of `one_app`, on all of them.

use super::{block_on_safe, lock, MiniWingsuit};
use crate::{own_hand::OwnHand, paste::Target};
use automater_os_control::BackgroundApp;
#[cfg(any(windows, test))]
use automater_os_control::{LocalDesktopTarget, PlatformDriver};
use automater_std::err::Result;
use automater_wingsuit_core::{
    Command, ExecutionMode, SemanticTree, TaskReport, WingsuitEngine, WingsuitSeatArbiter, WingsuitTarget,
};
use std::sync::{Arc, MutexGuard, TryLockError};

/// What a model cannot know from the mode's name alone.
pub(super) const HINT: &str = "Background leaves the mouse and the keyboard to the user. \
    Only these work: press #N, type #N \"text\" (into an empty field), scroll, open. \
    Everything else that clicks or types fails and ends the request: say that it needs Drive. \
    The listed elements belong to the target app, which can be behind other windows. \
    The screenshot shows only this app, with black around it. What you open takes its place.";

/// True where a step in `mode` leaves mouse and keyboard alone.
pub fn is_quiet(mode: ExecutionMode) -> bool {
    cfg!(windows) && mode == ExecutionMode::Background
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Clone)]
pub(super) struct Background {
    pub(super) target: Arc<dyn WingsuitTarget>,
    pub(super) app: Arc<BackgroundApp>,
    /// Tells the program that a window belongs to.
    pub(super) owner: fn(u64) -> Option<Target>,
}

impl Background {
    /// `None` where Background uses the real mouse and keyboard.
    #[cfg(all(windows, not(test)))]
    pub(super) fn of_this_system(seat: &Arc<WingsuitSeatArbiter>, hand: &Arc<OwnHand>) -> Option<Self> {
        let app = Arc::<BackgroundApp>::default();
        let driver = automater_os_control::NativePlatformDriver::for_background(Arc::clone(seat), Arc::clone(&app));
        Some(Self::new(driver, app, |window| crate::paste::target_of(window as isize), hand))
    }

    #[cfg(not(all(windows, not(test))))]
    pub(super) fn of_this_system(_: &Arc<WingsuitSeatArbiter>, _: &Arc<OwnHand>) -> Option<Self> {
        None
    }

    /// `driver` takes the steps in `app`.
    #[cfg(any(windows, test))]
    fn new(
        driver: impl PlatformDriver + 'static,
        app: Arc<BackgroundApp>,
        owner: fn(u64) -> Option<Target>,
        hand: &Arc<OwnHand>,
    ) -> Self {
        Self { target: hand.on(Arc::new(LocalDesktopTarget::new("mini-background", driver))), app, owner }
    }

    /// An order that came to a step which did not work is not done, and the reason is its
    /// answer. Nobody is asked about a step that only Drive can do. `Some`: the question that
    /// is open, as the step for one control and its name in words. Whatever is at the place of
    /// that control by the time of the yes, only this one is pressed.
    pub(super) fn own_up(&self, report: &mut TaskReport) -> Option<(Command, String)> {
        let failed = report.steps.iter().filter_map(|step| step.result.as_ref()).find(|result| !result.ok);
        let asked = report.awaiting_confirmation.as_ref().map(|command| self.app.control_for(command));
        let why = match (failed, asked) {
            (Some(result), _) => result.message.clone(),
            (None, Some(Err(why))) => why.to_string(),
            (None, asked) => {
                let control = asked?.ok()??;
                let name = match control.label.as_str() {
                    "" => format!("the {}", control.role),
                    label => format!("“{label}”"),
                };
                return Some((Command::PressElement { ref_id: control.ref_id }, format!("Press {name}")));
            }
        };
        report.spoken_replies = vec![why];
        report.awaiting_confirmation = None;
        report.completed = false;
        None
    }
}

impl MiniWingsuit {
    /// `Some` if `mode` leaves mouse and keyboard alone.
    pub(super) fn quiet(&self, mode: ExecutionMode) -> Option<&Background> {
        self.background.as_ref().filter(|_| mode == ExecutionMode::Background)
    }

    /// The target that works right now, or did last.
    pub(super) fn busy_target(&self) -> Arc<dyn WingsuitTarget> {
        lock(&self.worked_in).clone().unwrap_or_else(|| Arc::clone(&self.local_target))
    }

    /// The engine, for steps in `target`. In Background, take it before a look at the app: a
    /// step is looked up in what was read last.
    pub(super) fn engine_for(&self, target: &Arc<dyn WingsuitTarget>) -> MutexGuard<'_, WingsuitEngine> {
        let mut engine = lock(&self.engine);
        self.take_over(&mut engine, target);
        engine
    }

    /// The undo list starts afresh when the steps go somewhere else from now on: real keys would
    /// undo something in the app in front instead of what Background did or what happened in
    /// another app, and Background cannot undo what real keys did.
    pub(super) fn take_over(&self, engine: &mut WingsuitEngine, target: &Arc<dyn WingsuitTarget>) {
        if !Arc::ptr_eq(&self.busy_target(), target) {
            engine.undo = Default::default();
            // Only real keys can let go of a key that live voice still holds in Drive.
            let _ = block_on_safe(engine.let_go(self.local_target.as_ref()));
            // The safety check goes by the last step, but a step in Background moves no pointer.
            engine.safety.pointer = self.local_target.pointer_position().ok().flatten();
        }
        *lock(&self.worked_in) = Some(Arc::clone(target));
    }

    /// Where live voice finds things: in the app that Control works in. While an order runs, only
    /// in what that order saw there last. Its next step counts on that.
    pub(super) fn look(&self, background: &Background, target: &Arc<dyn WingsuitTarget>) -> Result<SemanticTree> {
        let mut engine = match self.engine.try_lock() {
            Ok(engine) => engine,
            Err(TryLockError::Poisoned(crashed)) => crashed.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let is_here = Arc::ptr_eq(&self.busy_target(), target);
                let elements = if is_here { background.app.shown() } else { Vec::new() };
                return Ok(SemanticTree { elements, ..Default::default() });
            }
        };
        self.take_over(&mut engine, target);
        block_on_safe(target.query_semantic_tree())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        paste::ForegroundObservation,
        paths::tests::Scratch,
        wingsuit::TargetScopeKind,
    };
    use automater_os_control::RawFrame;
    use automater_wingsuit_core::{
        ActionResult, ActionVerification, BoxFuture, CaptureScope, FakeTarget, LivePhase, MouseButton, Rect,
        SemanticElement, SemanticTree, TargetCapabilities, TargetKind, VerificationState, VerifiedCommand,
    };
    use std::collections::HashMap;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Barrier, Mutex,
    };
    use std::time::{Duration, Instant};
    use ExecutionMode::{Background as Quiet, Drive, Guide};

    pub(in crate::wingsuit) const MAIL: Target = Target { window: 11, process_id: 55_511 };
    pub(in crate::wingsuit) const NOTES: Target = Target { window: 12, process_id: 55_512 };
    pub(in crate::wingsuit) const CHAT: Target = Target { window: 13, process_id: 55_513 };

    /// Every app looks like this: three buttons and two fields, one of them without a name.
    fn controls() -> SemanticTree {
        let control = |ref_id: u32, role: &str, label: &str| SemanticElement {
            ref_id,
            role: role.into(),
            label: label.into(),
            bounds: Rect { x: 100, y: 100 * ref_id as i32, width: 80, height: 20 },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        };
        let elements = vec![
            control(4, "button", "Save"),
            control(5, "button", "Send"),
            control(6, "textfield", "Name"),
            control(8, "button", "Drop zone"),
            control(9, "field", ""),
        ];
        SemanticTree { elements, ..Default::default() }
    }

    pub(in crate::wingsuit) fn press(ref_id: i32) -> Command {
        Command::Click { x: 140, y: 100 * ref_id + 10, button: MouseButton::Left, count: 1 }
    }

    /// Takes the steps that the real driver takes in Background.
    #[derive(Clone, Default)]
    struct App {
        place: Arc<BackgroundApp>,
        /// Has a real mouse and keyboard and takes every step, as in Drive.
        drives: bool,
        /// Another control took the place of the button "Send".
        send_is_gone: Arc<AtomicBool>,
        /// The next read waits here twice: once it has begun, and before it goes on.
        slow: Arc<Mutex<Option<Arc<Barrier>>>>,
        reads: Arc<AtomicUsize>,
        /// With the window that it was told to work in.
        steps: Arc<Mutex<Vec<(Option<u64>, Command)>>>,
        /// What it says to every step, if it takes none.
        refuses: Arc<Mutex<Option<&'static str>>>,
        /// The window that comes up once something was opened.
        comes: Arc<Mutex<Option<Target>>>,
    }

    impl App {
        fn steps(&self) -> Vec<Command> {
            lock(&self.steps).iter().map(|(_, step)| step.clone()).collect()
        }

        fn reads_slowly(&self) -> Arc<Barrier> {
            let slow = Arc::new(Barrier::new(2));
            *lock(&self.slow) = Some(Arc::clone(&slow));
            slow
        }
    }

    impl PlatformDriver for App {
        fn platform_name(&self) -> &'static str {
            "windows"
        }
        fn capabilities(&self) -> TargetCapabilities {
            Default::default()
        }
        fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
            Ok(self.steps().iter().rev().find_map(|step| match step {
                Command::Move { x, y } => Some((*x, *y)),
                _ => None,
            }))
        }
        fn capture_raw<'a>(&'a self, _: &'a CaptureScope) -> BoxFuture<'a, Result<Option<RawFrame>>> {
            Box::pin(async { Ok(None) })
        }
        fn look<'a>(&'a self, _: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
            Box::pin(async { Ok(SemanticTree { elements: self.place.shown(), ..Default::default() }) })
        }
        fn read_a11y_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                let slow = lock(&self.slow).take();
                if let Some(slow) = slow {
                    slow.wait();
                    slow.wait();
                }
                let mut tree = controls();
                if self.send_is_gone.load(Ordering::SeqCst) {
                    (tree.elements[1].ref_id, tree.elements[1].label) = (7, "Delete".into());
                }
                self.place.saw(&tree.elements);
                // The real one waits here for a new window.
                if self.place.window().is_none() {
                    self.place.set(lock(&self.comes).take().map(|app| app.window as u64));
                }
                Ok(tree)
            })
        }
        fn dispatch<'a>(&'a self, step: &'a VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
            Box::pin(async {
                let acts = step.command.is_mutating();
                let needs_drive = self.place.control_for(&step.command).err().filter(|_| !self.drives);
                let why = needs_drive.or(lock(&self.refuses).filter(|_| acts));
                if why.is_none() && acts {
                    lock(&self.steps).push((self.place.window(), step.command.clone()));
                }
                if matches!(step.command, Command::Open { .. }) {
                    self.place.set(None);
                }
                Ok(ActionResult {
                    ok: why.is_none(),
                    message: why.unwrap_or("ok").into(),
                    verification: ActionVerification { state: VerificationState::Verified, reason: "test".into() },
                    elapsed_ms: 0,
                })
            })
        }
        fn release_all_held_inputs<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// Sees and controls one app with the real mouse, one for each window.
    type Apps = Arc<Mutex<HashMap<isize, Arc<FakeTarget>>>>;

    pub(in crate::wingsuit) struct Stage {
        pub(in crate::wingsuit) ws: MiniWingsuit,
        app: App,
        apps: Apps,
        /// Where Drive moves the real mouse and types on the real keyboard.
        desktop: Arc<FakeTarget>,
        pub(in crate::wingsuit) front: Arc<Mutex<ForegroundObservation>>,
        pub(in crate::wingsuit) closed: Arc<Mutex<Vec<u32>>>,
        /// The window that comes up, and to the front, once something was opened.
        pub(in crate::wingsuit) comes: Arc<Mutex<Option<Target>>>,
        _dir: Scratch,
    }

    impl Stage {
        /// Mini in Background, with the mail app in front.
        pub(in crate::wingsuit) fn new() -> Self {
            Self::with(true)
        }

        /// The same where Background uses the real mouse.
        pub(in crate::wingsuit) fn real() -> Self {
            Self::with(false)
        }

        fn with(own_way: bool) -> Self {
            let dir = Scratch::new("wingsuit-background");
            let mut ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
            let (app, desktop) = (App::default(), FakeTarget::new("mini-local", TargetKind::LocalDesktop));
            desktop.set_tree(controls());
            ws.local_target = desktop.clone();
            let front = Arc::new(Mutex::new(ForegroundObservation::External(MAIL)));
            let (closed, apps) = (Arc::<Mutex<Vec<u32>>>::default(), Apps::default());
            let (gone, all) = (Arc::clone(&closed), Arc::clone(&apps));
            ws.target_alive = Box::new(move |app| !lock(&gone).contains(&app.pid));
            ws.reach = Arc::new(move |app| {
                let mut all = lock(&all);
                let target = all.entry(app.window).or_insert_with(|| {
                    let target = FakeTarget::new("mini-app", TargetKind::LocalDesktop);
                    target.set_tree(controls());
                    target
                });
                Arc::clone(target) as Arc<dyn WingsuitTarget>
            });
            let (seen, comes, opener) = (Arc::clone(&front), Arc::clone(&app.comes), Arc::clone(&desktop));
            ws.front = Arc::new(move || {
                // The own way finds the new window itself.
                let opened = || opener.executed_commands().iter().any(|step| matches!(step.command, Command::Open { .. }));
                if let Some(app) = (!own_way && opened()).then(|| lock(&comes).take()).flatten() {
                    *lock(&seen) = ForegroundObservation::External(app);
                }
                *lock(&seen)
            });
            if own_way {
                let owner = |window| [MAIL, NOTES, CHAT].into_iter().find(|app| app.window as u64 == window);
                ws.background = Some(Background::new(app.clone(), Arc::clone(&app.place), owner, &ws.hand));
            }
            ws.accept_disclosure().unwrap();
            ws.set_mode(Quiet).unwrap();
            let comes = Arc::clone(&app.comes);
            Self { ws, app, apps, desktop, front, closed, comes, _dir: dir }
        }

        /// The person works in this app. `true`: the page has something new to show.
        pub(in crate::wingsuit) fn uses(&self, app: Target) -> bool {
            *lock(&self.front) = ForegroundObservation::External(app);
            self.ws.saw_app(app)
        }

        /// Control works in this app from now on.
        fn picks(&self, app: Target) {
            self.ws.set_target(TargetScopeKind::PrivateApp, Some("app".into()), Some(app)).unwrap();
        }

        /// How many steps changed something in this app, whichever way they went.
        pub(in crate::wingsuit) fn steps_in(&self, app: Target) -> usize {
            let there = |(window, step): &&(Option<u64>, Command)| {
                *window == Some(app.window as u64) && !matches!(step, Command::Open { .. })
            };
            lock(&self.app.steps).iter().filter(there).count() + lock(&self.apps).get(&app.window).map_or(0, |app| steps(app))
        }

        pub(in crate::wingsuit) fn steps_on_the_desktop(&self) -> usize {
            steps(&self.desktop)
        }

        /// How often Background's own way has read an app.
        pub(in crate::wingsuit) fn reads(&self) -> usize {
            self.app.reads.load(Ordering::SeqCst)
        }

        /// The window that Control works in.
        pub(in crate::wingsuit) fn window(&self) -> Option<isize> {
            lock(&self.ws.inner).one_app.as_ref()?.app().map(|app| app.window)
        }

        fn last_answer(&self) -> (bool, Option<String>) {
            let last = &self.ws.snapshot().recent_tasks[0];
            (last.completed, last.answer.clone())
        }
    }

    #[test]
    fn background_never_uses_the_real_mouse_whatever_mini_looks_at() {
        for scope in [TargetScopeKind::Screen, TargetScopeKind::PrivateApp, TargetScopeKind::AiFleet] {
            let stage = Stage::new();
            stage.ws.set_target(scope, Some("notes".into()), Some(NOTES)).unwrap();
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            assert_eq!(stage.app.steps(), [press(4)], "{scope:?}");
            assert!(stage.desktop.executed_commands().is_empty(), "{scope:?}");
            assert!(lock(&stage.apps).values().all(|app| app.executed_commands().is_empty()), "{scope:?}");
        }
        let stage = Stage::new();
        stage.ws.set_mode(Drive).unwrap();
        assert!(stage.ws.run_utterance("press Save").unwrap().completed);
        assert!(stage.app.steps().is_empty());
        assert_eq!(stage.desktop.executed_commands()[0].command, press(4));
    }

    /// An app that is not in front takes long to answer.
    #[test]
    fn the_check_of_a_step_goes_by_what_background_has_read_already() {
        let stage = Stage::new();
        assert!(stage.ws.run_utterance("press Save").unwrap().completed);
        assert_eq!(stage.app.reads.load(Ordering::SeqCst), 1);
    }

    /// Windows puts its taskbar in front when somebody opens Mini from the tray.
    #[cfg(windows)]
    #[test]
    fn the_taskbar_and_the_desktop_are_never_the_app_you_used_last() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, FindWindowW, WINDOW_STYLE, WS_EX_TOOLWINDOW,
        };
        let stage = Stage::new();
        let works_in = |front: Target| {
            stage.ws.set_mode(Drive).unwrap();
            stage.uses(front);
            stage.ws.set_mode(Quiet).unwrap();
            stage.window()
        };
        assert_eq!(works_in(NOTES), Some(NOTES.window));
        for class in [w!("Shell_TrayWnd"), w!("Progman")] {
            let window = unsafe { FindWindowW(class, None) }.unwrap();
            assert_eq!(works_in(crate::paste::target_of(window.0 as isize).unwrap()), Some(NOTES.window));
        }
        // The small frame that the taskbar has too says nothing: apps with it are apps.
        let small = unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 9, 9, None, None, None, None)
        }
        .unwrap();
        assert_eq!(works_in(Target { window: small.0 as isize, ..CHAT }), Some(small.0 as isize));
        unsafe { DestroyWindow(small) }.unwrap();
    }

    #[test]
    fn a_step_that_did_not_work_ends_the_order_and_says_why() {
        const WHY: &str = "“Name” needs Drive: it already has text.";
        let stage = Stage::new();
        *lock(&stage.app.refuses) = Some(WHY);
        // The demo model types into the first field and then says that it did.
        let (item, report) = stage.ws.run_utterance_with_stream("Grace Hopper", || {}, |_, _| {}).unwrap();
        assert_eq!(report.steps.len(), 1, "{:?}", report.steps);
        assert!(!report.completed && !item.completed);
        assert_eq!(report.spoken_replies, [WHY]);
        assert_eq!(item.answer.as_deref(), Some(WHY));
        assert_eq!(stage.ws.snapshot().receipts[0].summary, WHY);
    }

    #[test]
    fn nobody_is_asked_about_a_step_that_only_drive_can_do() {
        let stage = Stage::new();
        let (_, mut report) = stage.ws.run_utterance_with_stream("press Send", || {}, |_, _| {}).unwrap();
        // A model wants to close the tab. Mini always asks about that.
        let close = Command::Press { chord: "ctrl+w".into() };
        report.awaiting_confirmation = Some(close.clone());
        assert_eq!(stage.ws.background.as_ref().unwrap().own_up(&mut report), None);
        assert!(report.awaiting_confirmation.is_none() && !report.completed);
        assert_eq!(report.spoken_replies, [stage.app.place.control_for(&close).unwrap_err()]);
    }

    /// Its keys would need Drive, and Control has a button for it.
    #[test]
    fn background_presses_no_keys_for_a_new_tab() {
        let stage = Stage::new();
        stage.ws.set_target(TargetScopeKind::PrivateApp, Some("chrome".into()), Some(MAIL)).unwrap();
        let (_, report) = stage.ws.run_utterance_with_stream("new tab", || {}, |_, _| {}).unwrap();
        assert!(!report.steps.iter().any(|step| matches!(step.command, Command::Press { .. })), "{:?}", report.steps);
    }

    #[test]
    fn a_risky_step_asks_in_background_too_and_says_why_it_failed() {
        const WHY: &str = "“Send” needs Drive: it only takes a real click.";
        let stage = Stage::new();
        assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
        assert!(stage.app.steps().is_empty());
        assert!(stage.ws.confirm_pending().unwrap());
        assert_eq!(stage.app.steps(), [Command::PressElement { ref_id: 5 }]);
        assert!(stage.last_answer().0);

        *lock(&stage.app.refuses) = Some(WHY);
        assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
        assert!(!stage.ws.confirm_pending().unwrap());
        assert_eq!(stage.last_answer(), (false, Some(WHY.into())));
        assert!(stage.desktop.executed_commands().is_empty());
    }

    /// Live voice reads the app again at any time, and "Delete" can be where "Send" was.
    #[test]
    fn a_yes_presses_the_control_that_was_asked_about_and_no_other() {
        let stage = Stage::new();
        stage.ws.run_utterance("press Send").unwrap();
        assert_eq!(stage.ws.snapshot().pending_confirm.as_deref(), Some("Press “Send”"));
        stage.app.send_is_gone.store(true, Ordering::SeqCst);
        assert!(stage.ws.find_live_target("Delete").0);
        stage.ws.confirm_pending().unwrap();
        assert_eq!(stage.app.steps(), [Command::PressElement { ref_id: 5 }]);
    }

    /// What this place shows later is not what the person said yes to.
    #[test]
    fn nobody_is_asked_about_a_click_beside_every_control() {
        let stage = Stage::new();
        let (_, mut report) = stage.ws.run_utterance_with_stream("press Send", || {}, |_, _| {}).unwrap();
        let beside = Command::Click { x: 1, y: 1, button: MouseButton::Left, count: 1 };
        report.steps[0].command = beside.clone();
        report.awaiting_confirmation = Some(beside);
        stage.ws.background.as_ref().unwrap().own_up(&mut report);
        assert_eq!(report.awaiting_confirmation, None);
        assert_eq!(report.spoken_replies, ["This step needs Drive: it uses the mouse."]);
        assert!(!report.completed);
    }

    /// Here the order sounds risky, not the button: the safety check does not tell its name.
    #[test]
    fn a_question_always_names_the_control() {
        let stage = Stage::new();
        assert!(stage.ws.run_utterance("press Drop zone").unwrap().awaiting_confirm.is_some());
        assert_eq!(stage.ws.snapshot().pending_confirm.as_deref(), Some("Press “Drop zone”"));
        assert!(stage.ws.confirm_pending().unwrap());
        assert_eq!(stage.app.steps(), [Command::PressElement { ref_id: 8 }]);
    }

    /// A model names a control by its number, and a field may have no name at all.
    #[test]
    fn a_question_never_shows_a_number() {
        let stage = Stage::new();
        let asks = |ref_id| {
            let (_, mut report) = stage.ws.run_utterance_with_stream("press Send", || {}, |_, _| {}).unwrap();
            report.awaiting_confirmation = Some(Command::PressElement { ref_id });
            stage.ws.background.as_ref().unwrap().own_up(&mut report)
        };
        let press = |ref_id| Command::PressElement { ref_id };
        assert_eq!(asks(5), Some((press(5), "Press “Send”".into())));
        assert_eq!(asks(9), Some((press(9), "Press the field".into())));
    }

    /// The list of recent orders forgets which one asked.
    #[test]
    fn a_question_knows_the_way_of_acting_it_was_asked_in() {
        for (asked, now) in [(Quiet, Drive), (Drive, Quiet)] {
            let stage = Stage::new();
            stage.ws.set_mode(asked).unwrap();
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            for _ in 0..30 {
                stage.ws.run_utterance("check my ais").unwrap();
            }
            assert!(stage.ws.snapshot().recent_tasks.iter().all(|task| task.awaiting_confirm.is_none()));
            stage.ws.set_mode(now).unwrap();
            assert!(!stage.ws.confirm_pending().unwrap());
            assert!(stage.app.steps().is_empty() && stage.desktop.executed_commands().is_empty());
        }
    }

    /// The step names a control by a number or a place that means something else there.
    #[test]
    fn a_question_is_void_once_the_way_of_acting_changed() {
        for (asked, now) in [(Quiet, Drive), (Drive, Quiet)] {
            let stage = Stage::new();
            stage.ws.set_mode(asked).unwrap();
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            stage.ws.set_mode(now).unwrap();
            assert!(!stage.ws.confirm_pending().unwrap());
            assert!(stage.app.steps().is_empty() && stage.desktop.executed_commands().is_empty());
            assert_eq!(stage.last_answer(), (false, Some("The mode changed. Please ask again.".into())));
        }
    }

    /// Gives these orders one after the other while the first of them is at its first step, as
    /// live voice can. They wait for it, and `then` hears how many wait by now. Tells of each
    /// one whether it was done.
    fn at_once(stage: &Stage, orders: &[&str], then: impl Fn(usize) + Sync) -> Vec<Result<bool, String>> {
        let waits = &Barrier::new(2);
        std::thread::scope(|scope| {
            let give = |order| {
                scope.spawn(move || {
                    let ready = || {
                        waits.wait();
                    };
                    stage.ws.run_utterance_with_stream(order, ready, |_, _| {})
                })
            };
            let waiting = Mutex::new(Vec::new());
            let first = stage.ws.run_utterance_with_stream(orders[0], || {}, |step, _| {
                let mut waiting = lock(&waiting);
                if step.result.is_some() && waiting.is_empty() {
                    for order in &orders[1..] {
                        waiting.push(give(*order));
                        waits.wait();
                        then(waiting.len());
                    }
                }
            });
            let others = waiting.into_inner().unwrap().into_iter().map(|order| order.join().unwrap());
            std::iter::once(first).chain(others).map(|end| end.map(|(item, _)| item.completed)).collect()
        })
    }

    fn write(text: &str) -> Command {
        Command::TypeElement { ref_id: 6, text: text.into() }
    }

    #[test]
    fn an_order_that_ends_at_a_failed_step_does_not_end_the_one_that_waits() {
        let stage = Stage::new();
        *lock(&stage.app.refuses) = Some("It did not work.");
        let ends = at_once(&stage, &["Grace Hopper", "Ada Lovelace"], |_| *lock(&stage.app.refuses) = None);
        assert_eq!(ends, [Ok(false), Ok(true)]);
        assert_eq!(stage.app.steps(), [write("Ada Lovelace")]);
    }

    /// "Press Save" goes without a model, and only those look at the flag.
    #[test]
    fn a_stop_ends_every_order_from_before_it_and_none_from_after_it() {
        let stage = Stage::new();
        let orders = ["Grace Hopper", "Ada Lovelace", "press Save", "Alan Turing"];
        let ends = at_once(&stage, &orders, |waiting| {
            if waiting == 2 {
                stage.ws.panic_stop();
            }
        });
        let never_began = Err("wingsuit_stopped".to_string());
        assert_eq!(ends, [Ok(false), never_began.clone(), never_began, Ok(true)]);
        assert_eq!(stage.app.steps(), [write("Grace Hopper"), write("Alan Turing")]);
        // What the first one wrote before the stop can still be taken back.
        let first = stage.ws.snapshot().recent_tasks.into_iter().find(|task| task.utterance == "Grace Hopper").unwrap();
        assert!(first.reversible);
        assert_eq!(first.answer.as_deref(), Some("Stopped."));
    }

    /// Whoever stops everything and asks for something else gets only that.
    #[test]
    fn a_stopped_order_leaves_the_next_one_alone() {
        let stage = Stage::new();
        let asks_next = || {
            stage.ws.panic_stop();
            stage.picks(CHAT);
            stage.ws.run_utterance("press Send").unwrap();
        };
        let end = stage.ws.run_utterance_with_stream("Grace Hopper", asks_next, |_, _| {});
        assert_eq!(end.unwrap_err(), "wingsuit_stopped");
        assert_eq!(stage.last_answer(), (false, Some("Stopped.".into())));
        assert_eq!(stage.window(), Some(CHAT.window));
        assert_eq!(stage.ws.snapshot().pending_confirm.as_deref(), Some("Press “Send”"));
        assert!(stage.app.steps().is_empty());
    }

    #[test]
    fn a_stopped_order_leaves_the_undo_list_alone() {
        let stage = Stage::new();
        let goes_on_in_drive = || {
            stage.ws.panic_stop();
            stage.ws.set_mode(Drive).unwrap();
            assert!(stage.ws.run_utterance("Ada Lovelace").unwrap().completed);
        };
        assert!(stage.ws.run_utterance_with_stream("Grace Hopper", goes_on_in_drive, |_, _| {}).is_err());
        assert!(stage.ws.undo_last().unwrap());
    }

    /// An order has the engine, so the yes has to wait. Nothing risky goes out after a stop.
    #[test]
    fn a_stop_ends_a_yes_that_waits_for_its_turn() {
        for mode in [Quiet, Drive] {
            let stage = Stage::new();
            stage.ws.set_mode(mode).unwrap();
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            let order = lock(&stage.ws.engine);
            std::thread::scope(|scope| {
                let yes = scope.spawn(|| stage.ws.confirm_pending());
                while stage.ws.snapshot().pending_confirm.is_some() {
                    std::thread::yield_now();
                }
                stage.ws.panic_stop();
                drop(order);
                assert_eq!(yes.join().unwrap(), Ok(false), "{mode:?}");
            });
            assert!(stage.app.steps().is_empty() && stage.desktop.executed_commands().is_empty(), "{mode:?}");
        }
    }

    /// In Drive it presses Ctrl+Z, and the person may have gone on to another app by then.
    #[test]
    fn a_stop_ends_an_undo_that_waits_for_its_turn() {
        for mode in [Quiet, Drive] {
            let stage = Stage::new();
            stage.ws.set_mode(mode).unwrap();
            assert!(stage.ws.run_utterance("Grace Hopper").unwrap().completed);
            let steps = || stage.app.steps().len() + stage.desktop.executed_commands().len();
            let (before, target) = (steps(), stage.ws.target_in(&lock(&stage.ws.inner)));
            let users = Arc::strong_count(&target);
            let order = lock(&stage.ws.engine);
            std::thread::scope(|scope| {
                let undo = scope.spawn(|| stage.ws.undo_last());
                while Arc::strong_count(&target) == users {
                    std::thread::yield_now();
                }
                stage.ws.panic_stop();
                drop(order);
                assert_eq!(undo.join().unwrap(), Ok(false), "{mode:?}");
            });
            assert_eq!(steps(), before, "{mode:?}");
            // It is still there for whoever asks again.
            assert_eq!(stage.ws.snapshot().undo_depth, 1);
            assert!(stage.ws.undo_last().unwrap());
        }
    }

    /// The order is about to write its question down when somebody presses Escape twice.
    #[test]
    fn no_question_comes_up_after_a_stop() {
        let stage = Stage::new();
        let at_its_step = Barrier::new(2);
        std::thread::scope(|scope| {
            let order = scope.spawn(|| {
                let wait = |_: &_, _| {
                    at_its_step.wait();
                    at_its_step.wait();
                };
                stage.ws.run_utterance_with_stream("press Send", || {}, wait).unwrap().0
            });
            at_its_step.wait();
            let mut escape = lock(&stage.ws.inner);
            at_its_step.wait();
            // The order comes to its end and wants to write.
            drop(lock(&stage.ws.engine));
            std::thread::sleep(Duration::from_millis(50));
            stage.ws.stop_orders();
            escape.pending_confirm = None;
            drop(escape);
            assert_eq!(order.join().unwrap().answer.as_deref(), Some("Stopped."));
        });
        assert_eq!(stage.ws.snapshot().pending_confirm, None);
    }

    #[test]
    fn a_stop_ends_the_step_of_live_voice_that_is_on_its_way() {
        let stage = Stage::new();
        let reads = stage.app.reads_slowly();
        std::thread::scope(|scope| {
            let step = scope.spawn(|| stage.ws.execute_live_command("press #4"));
            reads.wait();
            stage.ws.panic_stop();
            reads.wait();
            assert_eq!(step.join().unwrap().1, "Stopped.");
        });
        assert!(stage.app.steps().is_empty());
    }

    /// A step is looked up in what was read last: nobody else may read before it is done.
    #[test]
    fn live_voice_has_the_engine_from_its_look_at_the_app_on() {
        let looks: [fn(&MiniWingsuit) -> bool; 2] =
            [|ws| ws.execute_live_command("press #4").0, |ws| ws.find_live_target("Save").0];
        for look in looks {
            let stage = Stage::new();
            let reads = stage.app.reads_slowly();
            std::thread::scope(|scope| {
                let found = scope.spawn(|| look(&stage.ws));
                reads.wait();
                let free = stage.ws.engine.try_lock().is_ok();
                reads.wait();
                assert!(found.join().unwrap() && !free);
            });
        }
    }

    /// The next step of an order that runs counts on what this order saw.
    #[test]
    fn live_voice_finds_what_a_running_order_saw_and_reads_nothing_itself() {
        let stage = Stage::new();
        assert!(stage.ws.find_live_target("Send").0);
        let order = lock(&stage.ws.engine);
        stage.app.send_is_gone.store(true, Ordering::SeqCst);
        assert!(stage.ws.find_live_target("Send").0 && !stage.ws.find_live_target("Delete").0);
        drop(order);
        assert!(stage.ws.find_live_target("Delete").0 && !stage.ws.find_live_target("Send").0);
    }

    #[test]
    fn live_voice_still_looks_after_an_order_that_crashed() {
        let stage = Stage::new();
        let order = || {
            let _engine = lock(&stage.ws.engine);
            std::panic::resume_unwind(Box::new("crashed"));
        };
        assert!(std::thread::scope(|scope| scope.spawn(order).join()).is_err());
        assert!(stage.ws.find_live_target("Save").0);
    }

    #[test]
    fn a_step_that_was_allowed_in_drive_can_be_undone_there() {
        let stage = Stage::new();
        stage.ws.set_mode(Drive).unwrap();
        assert!(stage.ws.run_utterance("type send it").unwrap().awaiting_confirm.is_some());
        // Live voice works in Background in between.
        stage.ws.set_mode(Quiet).unwrap();
        assert!(stage.ws.execute_live_command("type #6 Grace").0);
        stage.ws.set_mode(Drive).unwrap();
        assert!(stage.ws.confirm_pending().unwrap());
        assert!(stage.ws.undo_last().unwrap());
        let last = stage.desktop.executed_commands().pop().map(|step| step.command);
        assert_eq!(last, Some(Command::Press { chord: "ctrl+z".into() }));
    }

    #[test]
    fn undo_never_crosses_between_background_and_drive() {
        let undo = Command::Press { chord: "ctrl+z".into() };
        let stage = Stage::new();
        let types = || assert!(stage.ws.run_utterance("Grace Hopper").unwrap().completed);
        types();
        assert_eq!(stage.ws.snapshot().undo_depth, 1);
        assert!(stage.ws.undo_last().unwrap());
        assert_eq!(stage.app.steps().last(), Some(&undo));

        // Real keys would undo something in the app in front.
        types();
        stage.ws.set_mode(Drive).unwrap();
        assert_eq!(stage.ws.snapshot().undo_depth, 0);
        assert!(!stage.ws.undo_last().unwrap());
        assert!(stage.desktop.executed_commands().is_empty());

        stage.ws.set_mode(Quiet).unwrap();
        types();
        stage.ws.set_mode(Drive).unwrap();
        stage.ws.run_utterance("scroll down").unwrap();
        assert_eq!(stage.ws.snapshot().undo_depth, 1);
        // Guide changes nothing, so the list stays.
        stage.ws.set_mode(Guide).unwrap();
        assert_eq!(stage.ws.snapshot().undo_depth, 1);

        stage.ws.set_mode(Quiet).unwrap();
        let before = stage.app.steps();
        assert!(!stage.ws.undo_last().unwrap());
        assert_eq!(stage.app.steps(), before);
    }

    /// On Windows, real input lets go of keys and mouse buttons. Background holds none, and
    /// the person may be holding one.
    #[test]
    fn no_way_to_stop_background_touches_the_real_keyboard() {
        const STOPS: [fn(&MiniWingsuit); 3] = [
            |ws| ws.panic_stop(),
            |ws| {
                ws.on_escape(false);
                ws.on_escape(false);
            },
            |ws| ws.shutdown(),
        ];
        for stop in STOPS {
            let stage = Stage::new();
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            let order = lock(&stage.ws.engine);
            stop(&stage.ws);
            drop(order);
            stop(&stage.ws);
            assert!(!stage.desktop.was_stopped() && stage.desktop.executed_commands().is_empty());
        }
    }

    #[test]
    fn a_key_that_live_voice_holds_in_drive_is_let_go_when_background_takes_over() {
        let stage = Stage::new();
        stage.ws.set_mode(Drive).unwrap();
        stage.ws.set_live_state(None, LivePhase::Listening, None);
        assert!(stage.ws.execute_live_command("hold shift").0);
        stage.ws.set_mode(Quiet).unwrap();
        assert!(stage.ws.run_utterance("press Save").unwrap().completed);
        let steps = stage.desktop.executed_commands();
        assert_eq!(steps.last().unwrap().command, Command::ReleaseKey { key: "shift".into() });
        assert_eq!(steps.len(), 2);
        assert!(!stage.desktop.was_stopped());
    }

    /// Mini in Drive, on the desktop that comes with the stage.
    fn drives() -> (Stage, App) {
        let mut stage = Stage::new();
        let desk = App { drives: true, ..App::default() };
        stage.ws.local_target = Arc::new(LocalDesktopTarget::new("mini-local", desk.clone()));
        stage.ws.set_mode(Drive).unwrap();
        (stage, desk)
    }

    /// "Hold mouse" presses what is under the pointer, so it is checked like a click there.
    #[test]
    fn a_press_in_background_does_not_move_the_pointer_for_the_safety_check() {
        let (stage, desk) = drives();
        assert!(stage.ws.execute_live_command("move 140 510").0, "to the button Send");
        stage.ws.set_mode(Quiet).unwrap();
        assert!(stage.ws.execute_live_command("press #4").0, "the button Save");
        stage.ws.set_mode(Drive).unwrap();
        let (ok, said, _) = stage.ws.execute_live_command("hold mouse");
        assert!(!ok && said.contains("Send"), "{said}");
        assert_eq!(desk.steps(), [Command::Move { x: 140, y: 510 }]);
    }

    /// Live voice holds Shift in Drive.
    fn holds_shift() -> (Stage, App) {
        let (stage, desk) = drives();
        stage.ws.set_live_state(None, LivePhase::Listening, None);
        assert!(stage.ws.execute_live_command("hold shift").0);
        (stage, desk)
    }

    /// Live voice ends in the middle of its last step, and then somebody else is faster.
    #[test]
    fn a_key_is_let_go_when_somebody_else_has_the_engine_by_then() {
        let (stage, desk) = holds_shift();
        let reads = desk.reads_slowly();
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(stage.ws.execute_live_command("press #4").0));
            reads.wait();
            stage.ws.set_live_state(None, LivePhase::Off, None);
            let after_the_step = lock(&stage.ws.inner);
            reads.wait();
            let _somebody = lock(&stage.ws.engine);
            drop(after_the_step);
            std::thread::sleep(Duration::from_millis(50));
        });
        assert_eq!(desk.steps().last(), Some(&Command::ReleaseKey { key: "shift".into() }));
    }

    /// Live voice has the engine while it looks, so its end cannot let go right then.
    #[test]
    fn a_key_is_let_go_when_live_voice_ends_in_the_middle_of_a_look() {
        let step: fn(&MiniWingsuit) = |ws| assert!(!ws.execute_live_command("click @\"Nothing\"").0);
        let find: fn(&MiniWingsuit) = |ws| assert!(ws.find_live_target("Save").0);
        for (mode, look) in [(Drive, step), (Quiet, find)] {
            let (stage, desk) = holds_shift();
            stage.ws.set_mode(mode).unwrap();
            let reads = if mode == Drive { &desk } else { &stage.app }.reads_slowly();
            std::thread::scope(|scope| {
                scope.spawn(|| look(&stage.ws));
                reads.wait();
                stage.ws.set_live_state(None, LivePhase::Off, None);
                reads.wait();
            });
            assert_eq!(desk.steps().last(), Some(&Command::ReleaseKey { key: "shift".into() }), "{mode:?}");
        }
    }

    #[test]
    fn live_voice_works_in_the_same_app_and_leaves_a_running_order_its_own() {
        let stage = Stage::new();
        let (ok, said, _) = stage.ws.execute_live_command("press #4");
        assert!(ok, "{said}");
        assert_eq!(stage.app.steps(), [Command::PressElement { ref_id: 4 }]);
        assert_eq!(stage.window(), Some(MAIL.window));
        let (ok, said, _) = stage.ws.execute_live_command("move 320 180");
        assert!(!ok && said.contains("needs Drive"), "{said}");
        assert!(stage.desktop.executed_commands().is_empty());

        let told = || stage.app.place.window().map(|window| window as isize);
        let order = lock(&stage.ws.engine);
        stage.picks(CHAT);
        // The order goes on in its app, and what it saw there is not in this one.
        assert!(!stage.ws.find_live_target("Save").0);
        assert_eq!(told(), Some(MAIL.window));
        drop(order);
        assert!(stage.ws.find_live_target("Save").0);
        assert_eq!(told(), Some(CHAT.window));
    }

    #[test]
    fn live_voice_looks_for_a_name_in_the_app_it_works_in() {
        let stage = Stage::new();
        // What Drive would see.
        stage.desktop.set_tree(SemanticTree::default());
        let (ok, said, _) = stage.ws.execute_live_command("click @\"Save\"");
        assert!(ok, "{said}");
        assert_eq!(stage.app.steps(), [press(4)]);
    }

    /// The person picks an app. This one takes every step and notes it.
    fn picks(stage: &Stage, app: Target) -> Arc<FakeTarget> {
        stage.picks(app);
        Arc::clone(&lock(&stage.apps)[&app.window])
    }

    /// How often this target was told to change something.
    fn steps(target: &FakeTarget) -> usize {
        target.executed_commands().iter().filter(|step| step.command.is_mutating()).count()
    }

    /// Mini in Drive, in an app that the person picked.
    fn drives_in(app: Target) -> (Stage, Arc<FakeTarget>) {
        let stage = Stage::new();
        stage.ws.set_mode(Drive).unwrap();
        let app = picks(&stage, app);
        (stage, app)
    }

    #[test]
    fn all_that_drive_does_goes_to_the_app_you_picked() {
        let ways: [(_, _, fn(&MiniWingsuit) -> bool); 6] = [
            ("an order", 1, |ws| ws.run_utterance("press Save").unwrap().completed),
            ("a scroll", 1, |ws| ws.run_utterance("scroll down").unwrap().completed),
            ("a yes", 1, |ws| {
                ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some() && ws.confirm_pending().unwrap()
            }),
            ("an undo", 2, |ws| ws.run_utterance("Grace Hopper").unwrap().completed && ws.undo_last().unwrap()),
            ("a step of live voice", 1, |ws| ws.execute_live_command("click @\"Save\"").0),
            ("a look of live voice", 0, |ws| ws.find_live_target("Save").0),
        ];
        for (name, acts, works) in ways {
            let (stage, app) = drives_in(NOTES);
            // What is in front is not what was picked.
            stage.desktop.set_tree(SemanticTree::default());
            assert!(works(&stage.ws), "{name}");
            assert_eq!((steps(&app), stage.desktop.executed_commands().len()), (acts, 0), "{name}");
        }
    }

    /// A step may be waiting for the app to come to the front.
    #[test]
    fn a_stop_reaches_whatever_the_order_works_in() {
        for picked in [true, false] {
            let (stage, app) = drives_in(NOTES);
            if !picked {
                stage.ws.set_target(TargetScopeKind::Screen, None, None).unwrap();
            }
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            let _order = lock(&stage.ws.engine);
            stage.ws.panic_stop();
            assert_eq!((app.was_stopped(), stage.desktop.was_stopped()), (picked, !picked));
        }
    }

    /// Its yes and its undo would go to another app.
    #[test]
    fn a_question_and_the_undo_list_end_when_you_pick_another_app() {
        let others: [fn(&Stage); 2] = [
            |stage| drop(picks(stage, CHAT)),
            |stage| stage.ws.set_target(TargetScopeKind::Screen, None, None).unwrap(),
        ];
        for picks_another in others {
            let (stage, notes) = drives_in(NOTES);
            assert!(stage.ws.run_utterance("Grace Hopper").unwrap().completed);
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            assert_eq!(stage.ws.snapshot().undo_depth, 1);
            picks_another(&stage);
            let now = stage.ws.snapshot();
            assert_eq!((now.pending_confirm, now.undo_depth), (None, 0));
            assert_eq!(now.recent_tasks[0].awaiting_confirm, None);
            assert!(!stage.ws.confirm_pending().unwrap() && !stage.ws.undo_last().unwrap());
            assert_eq!((steps(&notes), stage.desktop.executed_commands().len()), (1, 0));
        }
    }

    /// Nobody could tell any more which app the question is about.
    #[test]
    fn an_order_stays_in_its_app_and_asks_nothing_when_you_pick_another_one_meanwhile() {
        for (order, done) in [("press Save", true), ("press Send", false)] {
            let (stage, notes) = drives_in(NOTES);
            let chat = Mutex::new(None);
            let picks_another = || *lock(&chat) = Some(picks(&stage, CHAT));
            let (item, _) = stage.ws.run_utterance_with_stream(order, picks_another, |_, _| {}).unwrap();
            assert_eq!((item.completed, item.awaiting_confirm), (done, None), "{order}");
            assert_eq!(steps(&notes), usize::from(done), "{order}");
            assert!(lock(&chat).as_ref().unwrap().executed_commands().is_empty(), "{order}");
            assert!(stage.desktop.executed_commands().is_empty(), "{order}");
            let now = stage.ws.snapshot();
            assert_eq!((now.pending_confirm, now.undo_depth), (None, 0), "{order}");
            if !done {
                assert_eq!(item.answer.as_deref(), Some("The app changed. Please ask again."));
            }
        }
    }

    /// To Background every picked app is the same place. Back in Drive it is not.
    #[test]
    fn a_question_ends_when_you_pick_another_app_in_background() {
        for asked in [Drive, Quiet] {
            let (stage, notes) = drives_in(NOTES);
            stage.ws.set_mode(asked).unwrap();
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            stage.ws.set_mode(Quiet).unwrap();
            let chat = picks(&stage, CHAT);
            stage.ws.set_mode(asked).unwrap();
            let yes = stage.ws.confirm_pending().unwrap();
            assert_eq!((yes, stage.app.steps().len(), steps(&notes), steps(&chat)), (false, 0, 0, 0), "{asked:?}");
            assert_eq!(stage.ws.snapshot().recent_tasks[0].awaiting_confirm, None, "{asked:?}");
        }
    }

    #[test]
    fn an_order_in_background_asks_nothing_when_you_pick_another_app_meanwhile() {
        let stage = Stage::new();
        let picks_another = || drop(picks(&stage, CHAT));
        let (item, _) = stage.ws.run_utterance_with_stream("press Send", picks_another, |_, _| {}).unwrap();
        assert_eq!((item.completed, item.awaiting_confirm), (false, None));
        assert_eq!(item.answer.as_deref(), Some("The app changed. Please ask again."));
        assert_eq!(stage.ws.snapshot().pending_confirm, None);
    }

    /// The question is still about this app.
    #[test]
    fn a_question_stays_when_you_pick_the_same_app_again() {
        let (stage, _) = drives_in(NOTES);
        assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
        let notes = picks(&stage, NOTES);
        assert!(stage.ws.confirm_pending().unwrap());
        assert_eq!(steps(&notes), 1);
    }

    /// Nobody expects that anything but this app is sent anywhere.
    #[test]
    fn a_closed_app_is_never_replaced_by_the_whole_screen() {
        for mode in [Drive, Quiet] {
            let stage = Stage::new();
            stage.ws.set_mode(mode).unwrap();
            picks(&stage, NOTES);
            lock(&stage.closed).extend([NOTES.process_id, MAIL.process_id]);
            assert!(stage.ws.view().is_none(), "{mode:?}");
            assert_eq!(stage.ws.picked_app(), Err("wingsuit_app_target_unavailable".into()), "{mode:?}");
            assert!(stage.ws.resolve_live_mode().is_err(), "{mode:?}");
        }
    }

    /// An AI that waits is answered by the person, never by what Control does.
    #[test]
    fn an_answer_to_an_ai_does_not_count_while_background_acts_either() {
        use crate::answers::{tests::document, tests::sit, Outcome};
        let stage = Stage::new();
        let command = serde_json::json!({ "command": "rm -rf build" });
        let _hook = sit(&stage.ws.answers, document("Bash", command), Outcome::Taken);
        let ask_id = stage.ws.answers.waiting()[0].ask_id.clone();
        assert!(stage.ws.run_utterance("press Save").unwrap().completed);
        let item = stage.ws.answer_ask("claude:s-1", Some(&ask_id), "Approve").unwrap();
        assert!(!item.completed, "{:?}", item.answer);
        assert_eq!(stage.ws.answers.waiting().len(), 1, "it still waits");
    }

    /// Mini forgets after 15 seconds where to paste. The app used last counts for longer.
    #[test]
    fn mini_remembers_the_app_you_used_last_for_as_long_as_you_need() {
        let dir = Scratch::new("background-last-app");
        let shared = automater_dictation::owner_lock::SharedPaths { write_dir: dir.0.join("shared"), read_dirs: vec![] };
        let mut host = crate::state::MiniHost::new(dir.0.join("app-data"), shared, dir.0.join("models"), "0.1.0".into());
        let stage = Stage::new();
        stage.ws.set_mode(Drive).unwrap();
        host.wingsuit = Arc::new(stage.ws);
        let now = Instant::now();
        host.record_foreground(ForegroundObservation::External(NOTES), now);
        host.record_foreground(ForegroundObservation::SelfApp, now + Duration::from_secs(600));
        *lock(&stage.front) = ForegroundObservation::SelfApp;
        host.wingsuit.set_mode(Quiet).unwrap();
        assert_eq!(host.wingsuit.picked_app().unwrap().map(|app| app.window), Some(NOTES.window));
        // The page hears of it when Control goes on in another one.
        lock(&stage.closed).push(NOTES.process_id);
        host.record_foreground(ForegroundObservation::External(CHAT), now + Duration::from_secs(601));
        assert_eq!(host.wingsuit.picked_app().unwrap().map(|app| app.window), Some(CHAT.window));
        lock(&stage.closed).push(CHAT.process_id);
        assert!(host.record_foreground(ForegroundObservation::SelfApp, now + Duration::from_secs(602)));
    }
}
