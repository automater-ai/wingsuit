// SPDX-License-Identifier: MPL-2.0
//! The one app that Control works in: always in Background, and in Drive for whoever picked one
//! in an older look.
//!
//! Control sees this app alone and acts in it alone. What an order opens takes its place, since
//! the next step is meant for that. If nothing comes, the order does nothing more: in the app
//! from before, that step would be wrong.

use super::{background::Background, lock, BoundPrivateApp, Inner, MiniWingsuit, PendingConfirm, TargetScopeKind};
use crate::paste::{self, ForegroundObservation, Target};
use automater_std::{err::Result, runtime::sleep};
use automater_wingsuit_core::{
    ActionResult, ActionVerification, BoxFuture, CaptureScope, Command, ControlOwner, ExecutionMode, FrameEnvelope,
    InstantEngine, SemanticTree, TargetCapabilities, TargetKind, VerificationState, VerifiedCommand, WingsuitTarget,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// What is in front right now.
pub(super) type Front = Arc<dyn Fn() -> ForegroundObservation + Send + Sync>;
/// Sees one app and acts in it, with the real mouse and keyboard.
pub(super) type Reach = Arc<dyn Fn(&BoundPrivateApp) -> Arc<dyn WingsuitTarget> + Send + Sync>;
/// The other apps that the person used, the newest first.
pub(super) type LastApps = Arc<Mutex<Vec<BoundPrivateApp>>>;

/// How long something may take to open.
// ponytail: what takes longer, or shows a start picture first, is not followed. "Change" picks it.
const OPENS_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 1_000 } else { 8_000 });
/// From then on, an app that was open before counts as well if its name fits.
const WAS_OPEN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 1_500 });
/// How long "Change" waits for a click on another window.
const CHOOSING: Duration = Duration::from_secs(30);
// The person reads this. One line in the Control drawer holds about 46 characters.
const NO_APP: &str = "There is no app to work in. Open one first.";

pub(super) struct OneApp {
    /// `None`: there is no app, or what was opened did not come.
    now: Mutex<Option<(BoundPrivateApp, Arc<dyn WingsuitTarget>)>>,
    opening: AtomicBool,
    stopped: AtomicBool,
    /// Opens things. No app can do that.
    desktop: Arc<dyn WingsuitTarget>,
    /// Takes the steps in Background, where that has a way of its own.
    quiet: Option<Background>,
    reach: Reach,
    front: Front,
    last: LastApps,
}

impl OneApp {
    pub(super) fn app(&self) -> Option<BoundPrivateApp> {
        lock(&self.now).as_ref().map(|(app, _)| app.clone())
    }

    /// What takes the steps, for whoever has the engine.
    fn hands(&self) -> Option<Arc<dyn WingsuitTarget>> {
        let (app, target) = lock(&self.now).clone()?;
        Some(match &self.quiet {
            // This one is there for all apps.
            Some(quiet) => {
                quiet.app.set(Some(app.window as u64));
                Arc::clone(&quiet.target)
            }
            None => target,
        })
    }

    /// The same for what needs no app.
    fn any_hands(&self) -> Arc<dyn WingsuitTarget> {
        match (&self.quiet, &*lock(&self.now)) {
            (Some(quiet), _) => Arc::clone(&quiet.target),
            (None, Some((_, target))) => Arc::clone(target),
            (None, None) => Arc::clone(&self.desktop),
        }
    }

    async fn open(&self, what: &str, cmd: VerifiedCommand) -> Result<ActionResult> {
        self.stopped.store(false, Ordering::SeqCst);
        // What was there before does not come because of this.
        let mut known = Vec::from_iter(self.app());
        known.extend(lock(&self.last).first().cloned());
        if let ForegroundObservation::External(app) = (self.front)() {
            known.push(BoundPrivateApp::new(String::new(), app));
        }
        let opener = self.quiet.as_ref().map_or(&self.desktop, |quiet| &quiet.target);
        let done = opener.execute(cmd).await?;
        if done.ok {
            self.opening.store(true, Ordering::SeqCst);
            *lock(&self.now) = None;
            let came = self.what_came(what, &known).await;
            *lock(&self.now) = came.map(|app| {
                let target = (self.reach)(&app);
                (app, target)
            });
            self.opening.store(false, Ordering::SeqCst);
        }
        Ok(done)
    }

    /// The app that is there because `what` was opened.
    async fn what_came(&self, what: &str, known: &[BoundPrivateApp]) -> Option<BoundPrivateApp> {
        let since = Instant::now();
        let came = |app: &BoundPrivateApp| {
            let is_new = !known.iter().any(|known| known.is(app));
            if fits(what, &app.app_name) {
                is_new || since.elapsed() >= WAS_OPEN
            } else {
                // While Background leaves the mouse alone, the person can bring it up as well.
                is_new && self.quiet.is_none()
            }
        };
        let Some(quiet) = &self.quiet else {
            return self.comes_to_front(since + OPENS_WITHIN, came).await;
        };
        // A page may come up in a browser that is open already, and then no window is new.
        if is_address(what) {
            if let Some(app) = self.comes_to_front(since + 2 * WAS_OPEN, came).await {
                return Some(app);
            }
        }
        if self.stopped.load(Ordering::SeqCst) {
            return None;
        }
        // This waits for a new window.
        let _ = quiet.target.query_semantic_tree().await;
        match quiet.app.window().and_then(quiet.owner) {
            Some(app) => Some(BoundPrivateApp::seen(app)),
            None => self.comes_to_front(since, came).await,
        }
    }

    /// The app in front, once `came` says that it is the one. Looks at least once.
    async fn comes_to_front(&self, until: Instant, came: impl Fn(&BoundPrivateApp) -> bool) -> Option<BoundPrivateApp> {
        while !self.stopped.load(Ordering::SeqCst) {
            if let ForegroundObservation::External(app) = (self.front)() {
                let seen = BoundPrivateApp::seen(app);
                if paste::is_app_window(app) && came(&seen) {
                    return Some(seen);
                }
            }
            if Instant::now() >= until {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        None
    }
}

/// Opens in a browser. "notes.txt" does not.
fn is_address(what: &str) -> bool {
    what.starts_with("https://") || what.starts_with("http://")
}

/// Whether the program with this name can be what was opened: "Visual Studio Code" is "code".
fn fits(what: &str, name: &str) -> bool {
    let plain = |text: &str| text.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (asked, is) = (plain(what), plain(name));
    is_address(what) && InstantEngine::is_known_browser(Some(name))
        || asked.len().min(is.len()) >= 3 && (asked.contains(&is) || is.contains(&asked))
}

impl WingsuitTarget for OneApp {
    fn target_id(&self) -> &str {
        "mini-app"
    }

    fn target_kind(&self) -> TargetKind {
        TargetKind::LocalDesktop
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.any_hands().capabilities()
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        self.any_hands().pointer_position()
    }

    /// A picture of the app alone. Whoever asks need not know which one that is by now.
    fn capture_latest_frame<'a>(&'a self, scope: &'a CaptureScope) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        let now = lock(&self.now).clone();
        Box::pin(async move {
            match (scope, now) {
                (CaptureScope::PrivateApp { .. }, Some((app, target))) => {
                    let seen = target.capture_latest_frame(&app.scope()).await;
                    // Background's own way goes by the controls and can do without.
                    if self.quiet.is_some() { Ok(seen.unwrap_or(None)) } else { seen }
                }
                (CaptureScope::PrivateApp { .. }, None) => Ok(None),
                _ => self.any_hands().capture_latest_frame(scope).await,
            }
        })
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            match self.hands() {
                Some(hands) => hands.query_semantic_tree().await,
                None => Ok(SemanticTree::default()),
            }
        })
    }

    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            match self.hands() {
                Some(hands) => hands.look(places).await,
                None => Ok(SemanticTree::default()),
            }
        })
    }

    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        Box::pin(async move {
            match self.hands() {
                Some(hands) => hands.reach(places).await,
                None => Ok(None),
            }
        })
    }

    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            match (&cmd.command, self.hands()) {
                (Command::Open { target }, _) if cmd.mode.allows_mutation() => {
                    let what = target.clone();
                    self.open(&what, cmd).await
                }
                (_, Some(hands)) => hands.execute(cmd).await,
                (command, None) if !command.is_mutating() => self.desktop.execute(cmd).await,
                _ => Ok(ActionResult {
                    ok: false,
                    message: NO_APP.into(),
                    verification: ActionVerification { state: VerificationState::Unverified, reason: NO_APP.into() },
                    elapsed_ms: 0,
                }),
            }
        })
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.any_hands().set_control_owner(owner).await })
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        Box::pin(async move { self.any_hands().control_owner().await })
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        self.stopped.store(true, Ordering::SeqCst);
        Box::pin(async move { self.any_hands().stop_all().await })
    }
}

/// "Change" was pressed.
#[derive(Clone, Copy)]
pub(super) struct Choosing {
    until: Instant,
    /// Something else was in front since. A click on Mini alone need not change that, so without
    /// it nobody can tell whether the person chose the app that Control works in already.
    elsewhere: bool,
}

impl Inner {
    /// The app that Control works in, if it is one app.
    pub(super) fn app(&self) -> Option<BoundPrivateApp> {
        self.one_app.as_ref()?.app()
    }
}

impl MiniWingsuit {
    /// Where the steps go: into the one app, or to the whole desktop.
    pub(super) fn target_in(&self, g: &Inner) -> Arc<dyn WingsuitTarget> {
        match &g.one_app {
            Some(one) => Arc::clone(one) as Arc<dyn WingsuitTarget>,
            None => Arc::clone(&self.local_target),
        }
    }

    /// Another app was seen in front. `true`: the page has something new to show.
    pub fn saw_app(&self, app: Target) -> bool {
        if !paste::is_usable(&app) || !paste::is_app_window(app) {
            return self.saw_no_app();
        }
        let at = BoundPrivateApp::new(String::new(), app);
        let known = lock(&self.last_apps).iter().find(|known| known.is(&at)).cloned();
        let seen = known.unwrap_or_else(|| BoundPrivateApp::seen(app));
        if !(self.target_alive)(&seen) {
            return self.saw_no_app();
        }
        {
            let mut last = lock(&self.last_apps);
            last.retain(|known| !known.is(&seen));
            last.insert(0, seen.clone());
            last.truncate(8);
        }
        let mut g = lock(&self.inner);
        let is_there = g.app().is_some_and(|app| app.is(&seen));
        if g.choosing.is_some_and(|choosing| Instant::now() < choosing.until && (choosing.elsewhere || !is_there)) {
            g.choosing = None;
            self.change_app(&mut g, Some(seen));
            return true;
        }
        self.keep_an_app(&mut g)
    }

    /// The same when Mini itself or nothing is in front. In Background, the app used last takes
    /// the place of one that was closed, and "Change" ends after a while.
    pub fn saw_no_app(&self) -> bool {
        let mut g = lock(&self.inner);
        if let Some(choosing) = &mut g.choosing {
            choosing.elsewhere = true;
        }
        self.keep_an_app(&mut g)
    }

    fn keep_an_app(&self, g: &mut Inner) -> bool {
        let gave_up = g.choosing.is_some_and(|choosing| choosing.until <= Instant::now());
        if gave_up {
            g.choosing = None;
        }
        let stays = |one: &Arc<OneApp>| {
            one.opening.load(Ordering::SeqCst) || one.app().is_some_and(|app| self.is_open(&app))
        };
        if g.mode != ExecutionMode::Background || g.one_app.as_ref().is_some_and(stays) {
            return gave_up;
        }
        self.change_app(g, self.app_used_last()) || gave_up
    }

    /// For Background: the app in front may be another one than at the last look.
    pub(super) fn look_in_front(&self, mode: ExecutionMode) {
        if mode == ExecutionMode::Background {
            match (self.front)() {
                ForegroundObservation::External(app) => self.saw_app(app),
                _ => self.saw_no_app(),
            };
        }
    }

    /// "Change": Control works in the next app that the person uses, and that can be the one in
    /// front already. `false` ends the wait for it.
    pub fn choose_app(&self, on: bool) {
        let mode = {
            let mut g = lock(&self.inner);
            let on = on && g.mode == ExecutionMode::Background;
            g.choosing = on.then(|| Choosing { until: Instant::now() + CHOOSING, elsewhere: false });
            g.mode
        };
        if on {
            self.look_in_front(mode);
        }
    }

    /// The one switch: Background is one app, Drive the whole desktop. To be called whenever the
    /// mode was set, also to the one from before.
    pub(super) fn follow_the_mode(&self, g: &mut Inner, before: ExecutionMode) {
        g.choosing = None;
        match g.mode {
            ExecutionMode::Background => {
                g.target_scope = TargetScopeKind::PrivateApp;
                // Its steps go another way from now on, also in an app that was picked in Drive.
                if before != ExecutionMode::Background || g.one_app.is_none() {
                    let kept = g.app().filter(|app| self.is_open(app));
                    g.one_app = Some(self.place_in(g.mode, kept.or_else(|| self.app_used_last())));
                }
            }
            // They change nothing, so what an older look has picked stays.
            ExecutionMode::Guide | ExecutionMode::DryRun if before != ExecutionMode::Background => {}
            _ => {
                g.target_scope = TargetScopeKind::Screen;
                g.one_app = None;
            }
        }
    }

    /// Control works in `app` from now on, or without one on the whole desktop. In Background
    /// it waits for one. An open question and the undo list are about the one before.
    pub(super) fn change_app(&self, g: &mut Inner, app: Option<BoundPrivateApp>) -> bool {
        let is_one = app.is_some() || g.mode == ExecutionMode::Background;
        let same = match (g.one_app.as_ref().map(|one| one.app()), &app) {
            (Some(Some(before)), Some(app)) => before.is(app),
            (Some(None), None) => is_one,
            (None, None) => !is_one,
            _ => false,
        };
        if !same {
            g.one_app = is_one.then(|| self.place_in(g.mode, app));
            g.undo_depth = 0;
            if !matches!(g.pending_confirm, Some(PendingConfirm::TriageReply { .. })) {
                Self::take_pending(g);
            }
        }
        !same
    }

    fn place_in(&self, mode: ExecutionMode, app: Option<BoundPrivateApp>) -> Arc<OneApp> {
        Arc::new(OneApp {
            now: Mutex::new(app.map(|app| {
                let target = (self.reach)(&app);
                (app, target)
            })),
            opening: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            desktop: Arc::clone(&self.local_target),
            quiet: self.quiet(mode).cloned(),
            reach: Arc::clone(&self.reach),
            front: Arc::clone(&self.front),
            last: Arc::clone(&self.last_apps),
        })
    }

    pub(super) fn app_used_last(&self) -> Option<BoundPrivateApp> {
        lock(&self.last_apps).iter().find(|app| (self.target_alive)(app)).cloned()
    }

    /// A minimized app is still the one that Control works in, although nobody can see it.
    fn is_open(&self, app: &BoundPrivateApp) -> bool {
        (self.target_alive)(app) || paste::is_minimized(app.at())
    }

    /// Whether finished orders go to Lite and Desktop on this computer. Not if an older look
    /// keeps Control to one app or to the AIs. Background always works in one app.
    pub fn shares_orders(&self) -> bool {
        Self::shares(&lock(&self.inner))
    }

    pub(super) fn shares(g: &Inner) -> bool {
        let in_background = g.mode == ExecutionMode::Background && g.target_scope == TargetScopeKind::PrivateApp;
        g.disclosure_accepted && (g.target_scope == TargetScopeKind::Screen || in_background)
    }
}

#[cfg(test)]
mod tests {
    use super::super::background::tests::{press, Stage, CHAT, MAIL, NOTES};
    use super::*;
    use crate::{paths::tests::Scratch, wingsuit::block_on_safe};
    use ExecutionMode::{Background, Drive, DryRun, Guide};
    use ForegroundObservation::{External, SelfApp};

    /// Windows has a way of its own for Background. Elsewhere that uses the real mouse.
    fn ways() -> [Stage; 2] {
        [Stage::new(), Stage::real()]
    }

    fn does(stage: &Stage, command: Command) -> ActionResult {
        let one = lock(&stage.ws.inner).one_app.clone().unwrap();
        block_on_safe(one.execute(VerifiedCommand { command, mode: Background, observation_id: None, ax_only: false })).unwrap()
    }

    fn open(what: &str) -> Command {
        Command::Open { target: what.into() }
    }

    #[test]
    fn background_takes_the_app_you_used_last_and_stays_in_it() {
        for stage in ways() {
            stage.ws.set_mode(Drive).unwrap();
            stage.uses(NOTES);
            // Mini itself can be in front by then.
            *lock(&stage.front) = SelfApp;
            stage.ws.set_mode(Background).unwrap();
            assert_eq!(stage.ws.snapshot().target_scope, TargetScopeKind::PrivateApp);
            // You go on with something else.
            assert!(!stage.uses(CHAT));
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            assert_eq!(stage.window(), Some(NOTES.window));
            assert_eq!((stage.steps_in(NOTES), stage.steps_in(CHAT), stage.steps_on_the_desktop()), (1, 0, 0));
            // The button that is lit already changes nothing.
            stage.ws.set_mode(Background).unwrap();
            assert_eq!(stage.window(), Some(NOTES.window));
        }
    }

    #[test]
    fn drive_lets_go_of_the_app_and_works_on_the_whole_desktop() {
        for stage in ways() {
            stage.ws.set_mode(Drive).unwrap();
            let now = stage.ws.snapshot();
            assert_eq!((now.target_scope, now.private_app), (TargetScopeKind::Screen, None));
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            assert_eq!((stage.steps_in(MAIL), stage.steps_on_the_desktop()), (0, 1));
            for mode in [Guide, DryRun] {
                stage.ws.set_mode(Background).unwrap();
                stage.ws.set_mode(mode).unwrap();
                assert_eq!(stage.ws.target_scope(), TargetScopeKind::Screen, "{mode:?}");
                assert_eq!(stage.window(), None, "{mode:?}");
            }
        }
    }

    #[test]
    fn change_takes_the_next_window_you_use() {
        for stage in ways() {
            stage.ws.choose_app(true);
            assert!(!stage.uses(MAIL), "it is still in front");
            assert_eq!((stage.window(), stage.ws.snapshot().choosing_app), (Some(MAIL.window), true));
            assert!(stage.uses(NOTES), "the page hears of it");
            assert_eq!((stage.window(), stage.ws.snapshot().choosing_app), (Some(NOTES.window), false));
            assert_eq!(stage.ws.snapshot().private_app_window, Some(NOTES.window as i64));
            assert!(!stage.uses(CHAT));
            assert_eq!(stage.window(), Some(NOTES.window));
            // You want the one that you are in already.
            stage.ws.choose_app(true);
            assert_eq!((stage.window(), stage.ws.snapshot().choosing_app), (Some(CHAT.window), false));
            // It stays the same after all.
            *lock(&stage.front) = SelfApp;
            stage.ws.choose_app(true);
            assert!(stage.uses(CHAT));
            assert_eq!((stage.window(), stage.ws.snapshot().choosing_app), (Some(CHAT.window), false));
        }
    }

    #[test]
    fn change_ends_when_you_say_so_and_by_itself_and_with_the_mode() {
        let ends: [fn(&MiniWingsuit); 3] = [
            |ws| ws.choose_app(false),
            |ws| {
                lock(&ws.inner).choosing = Some(Choosing { until: Instant::now(), elsewhere: false });
                assert!(ws.saw_no_app(), "the page hears of it");
            },
            |ws| {
                ws.set_mode(Drive).unwrap();
                // There is nothing to choose in Drive.
                ws.choose_app(true);
                assert!(!ws.snapshot().choosing_app);
                ws.set_mode(Background).unwrap();
            },
        ];
        for end in ends {
            let stage = Stage::new();
            stage.ws.choose_app(true);
            end(&stage.ws);
            assert!(!stage.ws.snapshot().choosing_app);
            stage.uses(NOTES);
            assert_eq!(stage.window(), Some(MAIL.window));
        }
    }

    /// Windows puts Mini in front when a window is closed below it, and then no other app is seen.
    #[test]
    fn a_closed_app_makes_room_for_the_one_used_last_that_is_still_open() {
        for stage in ways() {
            stage.uses(NOTES);
            stage.uses(CHAT);
            for (closed, next) in [(MAIL, CHAT), (CHAT, NOTES)] {
                lock(&stage.closed).push(closed.process_id);
                assert!(stage.ws.saw_no_app());
                assert_eq!(stage.window(), Some(next.window));
            }
        }
    }

    #[test]
    fn background_goes_on_in_the_app_you_use_once_its_own_was_closed() {
        for stage in ways() {
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            stage.uses(NOTES);
            lock(&stage.closed).push(MAIL.process_id);
            assert!(stage.ws.saw_no_app(), "the page hears of it");
            assert_eq!(stage.window(), Some(NOTES.window));
            assert_eq!(stage.ws.snapshot().pending_confirm, None, "that was about the other app");
            lock(&stage.closed).push(NOTES.process_id);
            assert!(stage.ws.saw_no_app());
            assert_eq!(stage.window(), None);
            assert!(!stage.ws.saw_no_app());
            assert!(stage.uses(CHAT));
            assert_eq!(stage.window(), Some(CHAT.window));
        }
    }

    /// Mini up to 0.1.28 saved Background together with the whole screen.
    #[test]
    fn background_after_a_restart_takes_the_app_you_used_last() {
        for saved in ["private-app", "screen"] {
            let dir = Scratch::new("one-app-restart");
            let start = || MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
            let ws = start();
            ws.set_mode(Background).unwrap();
            let file = ws.config_path.clone();
            ws.shutdown();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("\"private-app\""), "{text}");
            std::fs::write(&file, text.replace("private-app", saved)).unwrap();

            let mut ws = start();
            ws.target_alive = Box::new(|_| true);
            assert_eq!((ws.current_mode(), ws.target_scope()), (Background, TargetScopeKind::PrivateApp));
            assert_eq!(ws.picked_app().unwrap_err(), "wingsuit_no_app_yet");
            assert!(ws.saw_app(NOTES));
            assert_eq!(ws.picked_app().unwrap().map(|app| app.window), Some(NOTES.window));
            ws.shutdown();
        }
    }

    #[test]
    fn without_any_app_background_can_only_open_one() {
        for stage in ways() {
            lock(&stage.closed).push(MAIL.process_id);
            *lock(&stage.front) = SelfApp;
            stage.ws.run_utterance("press Save").unwrap();
            let refused = does(&stage, press(4));
            assert!(!refused.ok && refused.message.contains("no app"), "{refused:?}");
            assert_eq!(stage.ws.resolve_live_mode().unwrap_err(), "wingsuit_no_app_yet");
            assert!(stage.ws.view().is_none());
            *lock(&stage.comes) = Some(NOTES);
            assert!(stage.ws.run_utterance("open notes").unwrap().completed);
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            assert_eq!((stage.steps_in(MAIL), stage.steps_in(NOTES)), (0, 1));
        }
    }

    #[test]
    fn what_an_order_opens_takes_over() {
        let opens: [fn(&MiniWingsuit) -> bool; 2] =
            [|ws| ws.run_utterance("open notes").unwrap().completed, |ws| ws.execute_live_command("open notes").0];
        for (opens, stage) in opens.into_iter().flat_map(|opens| ways().map(|stage| (opens, stage))) {
            *lock(&stage.comes) = Some(NOTES);
            assert!(opens(&stage.ws));
            assert_eq!(stage.window(), Some(NOTES.window));
            // The next order goes there too, whatever you use by then.
            stage.uses(CHAT);
            assert!(stage.ws.run_utterance("press Save").unwrap().completed);
            assert_eq!((stage.steps_in(MAIL), stage.steps_in(NOTES), stage.steps_in(CHAT)), (0, 1, 0));
        }
    }

    /// Its name does not tell, and its window is not new. It only comes to the front.
    #[test]
    fn a_file_may_open_in_an_app_that_you_used_a_while_ago() {
        let stage = Stage::real();
        stage.uses(NOTES);
        stage.uses(CHAT);
        *lock(&stage.comes) = Some(NOTES);
        assert!(stage.ws.run_utterance("open cake.txt").unwrap().completed);
        assert_eq!(stage.window(), Some(NOTES.window));
    }

    #[test]
    fn the_next_step_of_an_order_goes_to_what_it_opened() {
        for stage in ways() {
            *lock(&stage.comes) = Some(NOTES);
            assert!(does(&stage, open("notes")).ok);
            assert!(does(&stage, press(4)).ok);
            assert_eq!((stage.steps_in(MAIL), stage.steps_in(NOTES)), (0, 1));
        }
    }

    #[test]
    fn an_order_does_nothing_in_the_app_from_before_if_nothing_opens() {
        for stage in ways() {
            assert!(does(&stage, open("notes")).ok);
            assert!(!does(&stage, press(4)).ok);
            assert_eq!((stage.steps_in(MAIL), stage.steps_in(NOTES)), (0, 0));
            // The next order is about the app you used last again.
            assert!(stage.ws.saw_no_app());
            assert_eq!(stage.window(), Some(MAIL.window));
        }
    }

    /// The poll must not hand the order another app while it waits for its own.
    #[test]
    fn nothing_takes_the_place_of_an_app_that_is_opening() {
        let stage = Stage::real();
        let one = lock(&stage.ws.inner).one_app.clone().unwrap();
        std::thread::scope(|scope| {
            let opens = scope.spawn(|| does(&stage, open("notes")));
            while !one.opening.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            assert!(!stage.ws.saw_app(MAIL));
            *lock(&stage.comes) = Some(NOTES);
            assert!(opens.join().unwrap().ok);
        });
        assert!(Arc::ptr_eq(&one, lock(&stage.ws.inner).one_app.as_ref().unwrap()));
        assert_eq!(stage.window(), Some(NOTES.window));
    }

    /// Mini lets go of the focus, and then the app that you used last gets it back.
    #[test]
    fn an_app_that_was_there_before_is_not_what_was_opened() {
        let stage = Stage::real();
        stage.uses(CHAT);
        *lock(&stage.front) = SelfApp;
        let one = lock(&stage.ws.inner).one_app.clone().unwrap();
        std::thread::scope(|scope| {
            let opens = scope.spawn(|| does(&stage, open("notes")));
            while !one.opening.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            *lock(&stage.front) = External(CHAT);
            std::thread::sleep(3 * WAS_OPEN);
            *lock(&stage.comes) = Some(NOTES);
            assert!(opens.join().unwrap().ok);
        });
        assert_eq!(stage.window(), Some(NOTES.window));
    }

    #[test]
    fn a_stop_ends_the_wait_for_what_opens() {
        for stage in ways() {
            let one = lock(&stage.ws.inner).one_app.clone().unwrap();
            let (since, reads) = (Instant::now(), stage.reads());
            std::thread::scope(|scope| {
                scope.spawn(|| does(&stage, open("https://automater.ai/")));
                while !one.opening.load(Ordering::SeqCst) {
                    std::thread::yield_now();
                }
                block_on_safe(one.stop_all()).unwrap();
            });
            assert!(since.elapsed() < OPENS_WITHIN / 2, "{:?}", since.elapsed());
            assert_eq!(stage.reads(), reads, "the driver waits for a window as well");
        }
    }

    /// A question is about the app that was there then.
    #[test]
    fn a_yes_does_not_count_in_what_was_opened_since() {
        for stage in ways() {
            assert!(stage.ws.run_utterance("press Send").unwrap().awaiting_confirm.is_some());
            *lock(&stage.comes) = Some(NOTES);
            assert!(stage.ws.execute_live_command("open notes").0);
            assert!(!stage.ws.confirm_pending().unwrap());
            assert_eq!((stage.steps_in(MAIL), stage.steps_in(NOTES)), (0, 0));
            let asked = stage.ws.snapshot().recent_tasks.remove(0);
            assert_eq!(asked.answer.as_deref(), Some("The app changed. Please ask again."));
        }
    }

    #[test]
    fn a_yes_to_an_order_for_the_whole_desktop_counts_only_there() {
        use crate::jev::{tests::ScriptedJevTransport, JevError};
        for (by_then, tasks) in [(Drive, 2), (Background, 1)] {
            let stage = Stage::new();
            stage.ws.set_mode(Drive).unwrap();
            stage.ws.set_provider("openai:gpt-4o".into()).unwrap();
            stage.ws.set_api_key("typesafe", "ts_secret_key").unwrap();
            stage.ws.set_jev_transport(ScriptedJevTransport::new(vec![Err(JevError::Timeout)]));
            let order = "delete the entire workspace folder";
            let (asked, _) = stage.ws.run_utterance_with_context(order, None, true, false, || {}, |_, _| {}).unwrap();
            assert!(asked.awaiting_confirm.is_some());
            stage.ws.set_provider("fake:demo".into()).unwrap();
            stage.ws.set_mode(by_then).unwrap();
            let _ = stage.ws.confirm_pending();
            let now = stage.ws.snapshot().recent_tasks;
            assert_eq!(now.len(), tasks, "{by_then:?}");
            let void = now[0].answer.as_deref() == Some("The mode changed. Please ask again.");
            assert_eq!(void, by_then == Background);
        }
    }

    #[test]
    fn a_program_that_was_open_already_counts_if_its_name_fits() {
        for (what, name) in [
            ("Visual Studio Code", "code"),
            ("firefox", "firefox"),
            ("Google Chrome", "chrome"),
            ("word", "winword"),
            ("https://automater.ai/", "msedge"),
        ] {
            assert!(fits(what, name), "{what}: {name}");
        }
        for (what, name) in [
            ("https://automater.ai/", "notepad"),
            // The browser was there before, and the file opens somewhere else.
            ("notes.txt", "firefox"),
            ("/share/report.pdf", "chrome"),
            ("spotify", "code"),
            ("x", "xterm"),
            ("", "code"),
        ] {
            assert!(!fits(what, name), "{what}: {name}");
        }
    }

    #[test]
    fn undo_is_not_offered_right_after_an_order_opened_something() {
        let stage = Stage::real();
        assert!(stage.ws.run_utterance("Grace Hopper").unwrap().completed);
        assert_eq!(stage.ws.snapshot().undo_depth, 1);
        *lock(&stage.comes) = Some(NOTES);
        assert!(stage.ws.run_utterance("open notes").unwrap().completed);
        assert_eq!(stage.ws.snapshot().undo_depth, 0);
    }

    #[test]
    fn undo_never_reaches_back_across_something_that_was_opened() {
        let opens: [fn(&MiniWingsuit) -> bool; 2] =
            [|ws| ws.run_utterance("open notes").unwrap().completed, |ws| ws.execute_live_command("open notes").0];
        for opens in opens {
            let stage = Stage::real();
            assert!(stage.ws.run_utterance("Grace Hopper").unwrap().completed);
            *lock(&stage.comes) = Some(NOTES);
            assert!(opens(&stage.ws));
            assert!(!stage.ws.undo_last().unwrap());
            assert_eq!((stage.ws.snapshot().undo_depth, stage.steps_in(NOTES)), (0, 0));
            // What it did there since can be undone.
            assert!(stage.ws.run_utterance("Ada Lovelace").unwrap().completed);
            assert_eq!(stage.ws.snapshot().undo_depth, 1);
            assert!(stage.ws.undo_last().unwrap());
            assert_eq!(stage.steps_in(NOTES), 2);
        }
    }

    /// Before the switch decided it, Background saw the whole screen.
    #[test]
    fn the_picture_shows_the_app_alone() {
        for stage in ways() {
            for app in [NOTES, MAIL] {
                stage.uses(app);
                stage.ws.choose_app(true);
                let (scope, seen_by) = stage.ws.view().unwrap();
                assert!(matches!(scope, CaptureScope::PrivateApp { pid, .. } if pid == app.process_id));
                assert!(block_on_safe(seen_by.unwrap().capture_latest_frame(&scope)).unwrap().is_some());
                assert_eq!(stage.ws.picked_app().unwrap().unwrap().pid, app.process_id);
            }
            stage.ws.set_mode(Drive).unwrap();
            assert!(matches!(stage.ws.view(), Some((CaptureScope::WholeDisplay { .. }, None))));
            assert_eq!(stage.ws.picked_app(), Ok(None));
        }
    }

    #[test]
    fn background_still_shares_its_orders_and_a_picked_app_in_drive_does_not() {
        let stage = Stage::new();
        assert!(stage.ws.shares_orders());
        stage.ws.set_mode(Drive).unwrap();
        assert!(stage.ws.shares_orders());
        stage.ws.set_target(TargetScopeKind::PrivateApp, Some("mail".into()), Some(MAIL)).unwrap();
        assert!(!stage.ws.shares_orders());
        stage.ws.set_target(TargetScopeKind::AiFleet, None, None).unwrap();
        assert!(!stage.ws.shares_orders());
        stage.ws.set_mode(Background).unwrap();
        lock(&stage.ws.inner).disclosure_accepted = false;
        assert!(!stage.ws.shares_orders());
    }

    /// The older test looks still have their own picker.
    #[test]
    fn screen_in_an_older_look_means_the_app_used_last_while_in_background() {
        for stage in ways() {
            stage.ws.set_target(TargetScopeKind::PrivateApp, Some("notes".into()), Some(NOTES)).unwrap();
            assert_eq!(stage.window(), Some(NOTES.window));
            stage.ws.set_target(TargetScopeKind::Screen, None, None).unwrap();
            assert_eq!(stage.ws.target_scope(), TargetScopeKind::PrivateApp);
            assert_eq!(stage.window(), Some(MAIL.window));
            // The switch ends the choice of an older look in both of its positions.
            stage.ws.set_mode(Drive).unwrap();
            stage.ws.set_target(TargetScopeKind::PrivateApp, Some("notes".into()), Some(NOTES)).unwrap();
            stage.ws.set_mode(Drive).unwrap();
            assert_eq!((stage.ws.target_scope(), stage.window()), (TargetScopeKind::Screen, None));
        }
    }
}
