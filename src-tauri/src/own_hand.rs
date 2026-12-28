// SPDX-License-Identifier: MPL-2.0
//! Mini's own hand on the screen. What Control clicks or types can land on
//! the buttons Mini shows for a waiting AI, because the model wants it or a
//! page it reads says so. Only the person answers an AI, so an answer that
//! comes while Control acts, or right after, does not count.

use automater_std::err::Result;
use automater_wingsuit_core::{
    ActionResult, BoxFuture, CaptureScope, ControlOwner, FrameEnvelope, SemanticTree, TargetCapabilities, TargetKind,
    VerifiedCommand, WingsuitTarget,
};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How long a press of Mini's own may take to come back from the page.
const ECHO: Duration = Duration::from_secs(2);

/// When Control last used the mouse or the keys.
#[derive(Default)]
pub struct OwnHand(Mutex<Steps>);

#[derive(Default)]
struct Steps {
    under_way: u32,
    last: Option<Instant>,
}

impl OwnHand {
    /// `target`, with what it does to the screen noted here.
    pub fn on(self: &Arc<Self>, target: Arc<dyn WingsuitTarget>) -> Arc<dyn WingsuitTarget> {
        Arc::new(Noted { target, hand: Arc::clone(self) })
    }

    /// Whether a press the page reports at `now` may be Mini's own.
    pub fn may_have_pressed(&self, now: Instant) -> bool {
        let steps = self.steps();
        steps.under_way > 0 || steps.last.is_some_and(|last| now.saturating_duration_since(last) < ECHO)
    }

    fn steps(&self) -> MutexGuard<'_, Steps> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One step, from its start to its end.
struct Step<'a>(&'a OwnHand);

impl<'a> Step<'a> {
    fn start(hand: &'a OwnHand) -> Self {
        hand.steps().under_way += 1;
        Self(hand)
    }
}

impl Drop for Step<'_> {
    fn drop(&mut self) {
        let mut steps = self.0.steps();
        steps.under_way -= 1;
        steps.last = Some(Instant::now());
    }
}

struct Noted {
    target: Arc<dyn WingsuitTarget>,
    hand: Arc<OwnHand>,
}

impl WingsuitTarget for Noted {
    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        if !cmd.mode.allows_mutation() || !cmd.command.is_mutating() {
            return self.target.execute(cmd);
        }
        Box::pin(async move {
            let _step = Step::start(&self.hand);
            self.target.execute(cmd).await
        })
    }

    fn target_id(&self) -> &str {
        self.target.target_id()
    }

    fn target_kind(&self) -> TargetKind {
        self.target.target_kind()
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.target.capabilities()
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        self.target.pointer_position()
    }

    fn capture_latest_frame<'a>(&'a self, scope: &'a CaptureScope) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        self.target.capture_latest_frame(scope)
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        self.target.query_semantic_tree()
    }

    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        self.target.look(places)
    }

    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        self.target.reach(places)
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        self.target.set_control_owner(owner)
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        self.target.control_owner()
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            // It lets go of a held mouse button, and that is what clicks.
            let _step = Step::start(&self.hand);
            self.target.stop_all().await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_wingsuit_core::{Command, ExecutionMode, FakeTarget, MouseButton};

    fn step(command: Command, mode: ExecutionMode) -> VerifiedCommand {
        VerifiedCommand { command, mode, observation_id: None, ax_only: false }
    }

    fn click() -> Command {
        Command::Click { x: 420, y: 310, button: MouseButton::Left, count: 1 }
    }

    #[test]
    fn a_step_on_the_screen_is_remembered_for_a_moment() {
        let (hand, fake) = (Arc::new(OwnHand::default()), FakeTarget::new("t", TargetKind::LocalDesktop));
        let target = hand.on(fake.clone());
        let run = |step| tauri::async_runtime::block_on(target.execute(step)).expect("step");
        // Waiting, planning and showing touch nothing.
        run(step(Command::Wait { ms: 1 }, ExecutionMode::Drive));
        run(step(click(), ExecutionMode::DryRun));
        run(step(click(), ExecutionMode::Guide));
        assert!(!hand.may_have_pressed(Instant::now()));

        for mode in [ExecutionMode::Drive, ExecutionMode::Background] {
            let before = fake.executed_commands().len();
            run(step(click(), mode));
            assert_eq!(fake.executed_commands().len(), before + 1, "the step still arrives");
            assert!(hand.may_have_pressed(Instant::now()));
            assert!(!hand.may_have_pressed(Instant::now() + ECHO), "then the person can press again");
        }
    }

    #[test]
    fn what_a_stop_lets_go_counts_too() {
        // A mouse button that Control held down on Approve only clicks when it comes up.
        let (hand, fake) = (Arc::new(OwnHand::default()), FakeTarget::new("t", TargetKind::LocalDesktop));
        tauri::async_runtime::block_on(hand.on(fake.clone()).stop_all()).expect("stop");
        assert!(fake.was_stopped(), "the stop still arrives");
        assert!(hand.may_have_pressed(Instant::now()));
        assert!(!hand.may_have_pressed(Instant::now() + ECHO));
    }

    /// Forgotten here, nothing would complain: a target need not do anything for this.
    #[test]
    fn a_picked_app_is_still_reached() {
        let (hand, fake) = (Arc::new(OwnHand::default()), FakeTarget::new("t", TargetKind::LocalDesktop));
        tauri::async_runtime::block_on(hand.on(fake.clone()).reach(&[])).expect("reach");
        assert!(fake.was_reached());
    }

    #[test]
    fn a_long_step_counts_until_it_ends() {
        let hand = OwnHand::default();
        let step = Step::start(&hand);
        assert!(hand.may_have_pressed(Instant::now() + 10 * ECHO));
        drop(step);
        assert!(hand.may_have_pressed(Instant::now()));
        assert!(!hand.may_have_pressed(Instant::now() + ECHO));
    }
}
