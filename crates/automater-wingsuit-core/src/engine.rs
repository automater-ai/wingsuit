// SPDX-License-Identifier: Apache-2.0
//! Full **Wingsuit Engine** orchestrator + **Action Checkpoint & Undo Journal**.
//!
//! Execution priority per user utterance:
//! 1. **Instant Local Bypass** (<1 ms, zero model)
//! 2. **Saved Routine Replay** (portable AX/semantic matching with automatic planner fallback on drift)
//! 3. **Streaming Line-by-Line Planner Loop** with concurrent [`SafetyGate`],
//!    `safety.started` target-preview events, Six-Clock telemetry, and Undo checkpoints.

use automater_std::err::Result;
use automater_json::{JsonDeserialize, JsonSerialize};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use automater_std::http::race_cancel;

use crate::{
    app_intel::lookup_cheatsheet,
    boss::Watchtower,
    grammar::{Command, CoordScale, DrawCommand, DrawShape, LineParser, MouseButton, SurfaceVerb},
    held::Held,
    instant::{is_keyboard_chord, HostPlatform, InstantContext, InstantEngine, InstantMatch},
    providers::{DeciderBackend, DeciderQuestion, PlanRequest, PlannerBackend},
    routines::{AppNotesStore, Routine, RoutineStep, SixClocks},
    safety::{SafetyContext, SafetyDecision, SafetyGate, SafetyVerdict, SilentApp, SILENT, UNSEEN},
    target::{
        ActionResult, ActionVerification, CaptureScope, ExecutionMode, SemanticElement, SemanticTree,
        VerificationState, VerifiedCommand, WingsuitTarget,
    },
};

pub const UNDO_JOURNAL_CAP: usize = 100;
pub const MAX_CONSECUTIVE_REFUSED_TURNS: usize = 3;
const REFUSED_TURNS_STOP_REPLY: &str = "Stopped after three refused turns — nothing ran.";
/// How long an app may take to show what a step did. Until then nobody can tell what the next one
/// meets.
const SETTLE: Duration = Duration::from_millis(220);
// The person reads these. One line in Mini's Control drawer holds about 46 characters.
const SCREEN_CHANGED: &str = "The screen changed. Please ask again.";
const SCREEN_UNSEEN: &str = "The screen cannot be read. Please ask again.";

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct UndoCheckpoint {
    pub id: u64,
    pub label: String,
    pub inverse_command: Option<Command>,
    pub at_ms: u64,
}

#[derive(Default)]
pub struct UndoJournal {
    next_id: u64,
    stack: VecDeque<UndoCheckpoint>,
}

impl UndoJournal {
    pub fn record(&mut self, label: impl Into<String>, inverse_command: Option<Command>, at_ms: u64) {
        self.next_id += 1;
        if self.stack.len() >= UNDO_JOURNAL_CAP {
            self.stack.pop_front();
        }
        self.stack.push_back(UndoCheckpoint {
            id: self.next_id,
            label: label.into(),
            inverse_command,
            at_ms,
        });
    }

    pub fn pop_latest(&mut self) -> Option<UndoCheckpoint> {
        self.stack.pop_back()
    }

    /// Control works in one app, and what it opened took the place of the one from before: the
    /// keys that undo a step would go to the wrong one now.
    pub fn forget_before_open(&mut self) {
        if let Some(open) = self.stack.iter().rposition(|step| step.label.starts_with("Open")) {
            self.stack.drain(..=open);
        }
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct StepOutcome {
    pub command: Command,
    pub decision: SafetyDecision,
    pub result: Option<ActionResult>,
}

/// Why Control could not see what the person asked about.
const BLACK_APP: &str = "This app is black to Control, because it does not show where its passwords are. \
    If accessibility is off on this computer, turn it on and restart the app.";

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct TaskReport {
    pub utterance: String,
    pub mode: ExecutionMode,
    pub used_instant: bool,
    pub used_routine: Option<String>,
    pub steps: Vec<StepOutcome>,
    pub awaiting_confirmation: Option<Command>,
    pub spoken_replies: Vec<String>,
    pub clocks: SixClocks,
    pub completed: bool,
}

impl TaskReport {
    /// Whether it asks because the app shows its buttons to nobody.
    pub fn asks_in_silent_app(&self) -> bool {
        let asked = self.awaiting_confirmation.as_ref();
        let step = asked.and_then(|command| self.steps.iter().rfind(|step| step.command == *command));
        step.is_some_and(|step| step.decision.reason.starts_with(SILENT))
    }
}

/// The question that waits for a yes. That counts for what was there when the question came up,
/// and not for what is there by then.
struct Asked {
    command: Command,
    /// Where the step looks. `None`: what it does has nothing to do with the screen.
    places: Option<Vec<(i32, i32)>>,
    /// Nobody could look, and the person knew.
    unseen: Option<&'static str>,
    /// It asks whatever is there.
    always: bool,
    /// What it was about, and whether that needs a yes.
    about: Option<Vec<(String, bool)>>,
}

pub struct WingsuitEngine {
    pub instant: InstantEngine,
    pub safety: SafetyGate,
    pub watchtower: Watchtower,
    pub app_notes: AppNotesStore,
    pub routines: Vec<Routine>,
    pub undo: UndoJournal,
    pub scale: CoordScale,
    held: Held,
    asked: Option<Asked>,
    /// When the last step went out.
    acted: Option<Instant>,
}

impl Default for WingsuitEngine {
    fn default() -> Self {
        Self {
            instant: InstantEngine::default(),
            safety: SafetyGate::default(),
            watchtower: Watchtower::default(),
            app_notes: AppNotesStore::default(),
            routines: Vec::new(),
            undo: UndoJournal::default(),
            scale: CoordScale::default(),
            held: Held::default(),
            asked: None,
            acted: None,
        }
    }
}

/// What stays the same for every step of an order.
struct Order<'a> {
    utterance: &'a str,
    mode: ExecutionMode,
    target: &'a dyn WingsuitTarget,
    decider: &'a dyn DeciderBackend,
    stop: Option<&'a AtomicBool>,
}

impl Order<'_> {
    fn is_stopped(&self) -> bool {
        self.stop.is_some_and(|stop| stop.load(Ordering::SeqCst))
    }

    /// Waits for `work`, but no longer than until the person says stop.
    async fn unless_stopped<T>(&self, work: impl std::future::Future<Output = T>) -> Option<T> {
        match self.stop {
            Some(stop) => race_cancel(stop, work).await,
            None => Some(work.await),
        }
    }
}

impl WingsuitEngine {
    #[allow(clippy::too_many_arguments)]
    pub async fn run_utterance(
        &mut self,
        utterance: &str,
        mode: ExecutionMode,
        scope: &CaptureScope,
        instant_ctx: &InstantContext,
        target: Arc<dyn WingsuitTarget>,
        planner: &dyn PlannerBackend,
        decider: &dyn DeciderBackend,
        recall_context: Option<String>,
    ) -> Result<TaskReport> {
        self.run_utterance_streaming(
            utterance,
            mode,
            scope,
            instant_ctx,
            target,
            planner,
            decider,
            recall_context,
            None,
            |_| {},
        )
        .await
    }

    /// Multi-step streaming `observe → stream → act → settle → re-observe → done`
    /// loop. Streams lines from `planner.plan_stream` and dispatches each command
    /// the instant its newline arrives, firing `on_step` live so the HUD updates
    /// mid-turn while the model continues generating.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_utterance_streaming(
        &mut self,
        utterance: &str,
        mode: ExecutionMode,
        scope: &CaptureScope,
        instant_ctx: &InstantContext,
        target: Arc<dyn WingsuitTarget>,
        planner: &dyn PlannerBackend,
        decider: &dyn DeciderBackend,
        recall_context: Option<String>,
        cancel: Option<Arc<AtomicBool>>,
        on_step: impl Fn(&StepOutcome) + Send + Sync,
    ) -> Result<TaskReport> {
        let stop = cancel.clone();
        self.asked = None;
        let report = self
            .run_steps(
                utterance,
                mode,
                scope,
                instant_ctx,
                target.clone(),
                planner,
                decider,
                recall_context,
                cancel,
                on_step,
            )
            .await;
        // Finished, stopped, failed or waiting for a yes: nothing stays held down.
        let released = if stop.is_some_and(|stop| stop.load(Ordering::SeqCst)) {
            self.leave_it_to(target.as_ref()).await
        } else {
            self.let_go(target.as_ref()).await
        };
        report.and_then(|report| released.map(|()| report))
    }

    /// One step of an order: the safety check, the second opinion if it wants one, the action.
    /// `None` when the person said stop before the action.
    async fn step(
        &mut self,
        order: &Order<'_>,
        mut command: Command,
        mut sctx: SafetyContext,
        spoken: &mut Vec<String>,
    ) -> Result<Option<StepOutcome>> {
        let ready = self.prepare(&command, order.mode, order.target, &mut sctx);
        let Some(ready) = order.unless_stopped(ready).await else {
            return Ok(None);
        };
        ready?;
        let whole = self.held.whole(&command, self.safety.pointer);
        let mut decision = self.safety.assess(&command, &sctx);
        if decision.requires_decider {
            let asked = whole.as_ref().unwrap_or(&command);
            let answer = order.decider.decide(DeciderQuestion::ActionRisk, order.utterance, Some(asked));
            let Some(answer) = order.unless_stopped(answer).await else {
                return Ok(None);
            };
            decision = self.safety.second_opinion(&command, order.mode, answer?.probability);
        }
        if order.is_stopped() {
            return Ok(None);
        }
        if decision.verdict == SafetyVerdict::Confirm {
            match whole {
                Some(whole) => command = whole,
                None => {
                    decision.verdict = SafetyVerdict::Deny;
                    decision.reason += ", and a held button cannot wait for a yes: click it instead";
                }
            }
        }
        if decision.verdict == SafetyVerdict::Confirm {
            let asked = self.ask(&command, sctx, &mut decision.reason, order.target);
            let Some(asked) = order.unless_stopped(asked).await else {
                return Ok(None);
            };
            asked?;
        }
        let action = self.maybe_execute(&command, &decision, order.mode, order.target, spoken);
        // Only a pause may end half way. A key that goes down has to be known, to let go of it.
        let result = if matches!(command, Command::Wait { .. }) {
            let Some(result) = order.unless_stopped(action).await else {
                return Ok(None);
            };
            result?
        } else {
            action.await?
        };
        Ok(Some(StepOutcome { command, decision, result }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_steps(
        &mut self,
        utterance: &str,
        mode: ExecutionMode,
        scope: &CaptureScope,
        instant_ctx: &InstantContext,
        target: Arc<dyn WingsuitTarget>,
        planner: &dyn PlannerBackend,
        decider: &dyn DeciderBackend,
        recall_context: Option<String>,
        cancel: Option<Arc<AtomicBool>>,
        on_step: impl Fn(&StepOutcome) + Send + Sync,
    ) -> Result<TaskReport> {
        let mut clocks = SixClocks::default();
        let mut steps = Vec::new();
        let mut spoken_replies = Vec::new();
        let mut awaiting_confirmation = None;
        let order = Order { utterance, mode, target: target.as_ref(), decider, stop: cancel.as_deref() };
        if self.safety.pointer.is_none() {
            self.find_pointer(order.target);
        }

        // 1. Sub-millisecond Instant Local Command & Routine trigger check.
        if let Some(matched) = self.instant.try_match(utterance, instant_ctx) {
            match matched {
                InstantMatch::Commands(cmds) => {
                    let t_disp = Instant::now();
                    let owner = target.control_owner().await;
                    let sctx = SafetyContext {
                        mode,
                        control_owner: owner,
                        ..Default::default()
                    };
                    for mut cmd in cmds {
                        // Only instant pointer verbs are implicit. Never retarget a
                        // planner, element, or routine's explicit coordinates.
                        if let Command::Click { x, y, .. } | Command::Scroll { x, y, .. } = &mut cmd {
                            if let Some(position) = target.pointer_position()? {
                                (*x, *y) = position;
                            }
                        }
                        let Some(outcome) = self.step(&order, cmd, sctx.clone(), &mut spoken_replies).await? else {
                            break;
                        };
                        if outcome.decision.verdict == SafetyVerdict::Confirm {
                            awaiting_confirmation = Some(outcome.command.clone());
                        }
                        on_step(&outcome);
                        steps.push(outcome);
                    }
                    clocks.dispatch_ms = t_disp.elapsed().as_secs_f64() * 1000.0;
                    let completed =
                        awaiting_confirmation.is_none() && !order.is_stopped() && !nothing_was_done(mode, &steps);
                    return Ok(TaskReport {
                        utterance: utterance.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps,
                        awaiting_confirmation,
                        spoken_replies,
                        clocks,
                        completed,
                    });
                }
                InstantMatch::RunRoutine { name, .. } => {
                    if let Some(routine) = self
                        .routines
                        .iter()
                        .find(|r| r.name.eq_ignore_ascii_case(&name))
                        .cloned()
                    {
                        let tree = order.unless_stopped(target.query_semantic_tree()).await;
                        let tree = tree.transpose()?.unwrap_or_default();
                        let mut resolved_cmds = Vec::new();
                        let mut drifted = false;
                        for step in &routine.steps {
                            match step {
                                RoutineStep::PressRole { role, label } => {
                                    let matches = tree.find_by_role_and_label(role, label);
                                    if matches.len() == 1 {
                                        resolved_cmds.push(Command::PressElement {
                                            ref_id: matches[0].ref_id,
                                        });
                                    } else {
                                        drifted = true;
                                        break;
                                    }
                                }
                                _ => {
                                    drifted = true;
                                    break;
                                }
                            }
                        }
                        if !drifted && !resolved_cmds.is_empty() {
                            let sctx = SafetyContext {
                                mode,
                                tree: Some(tree),
                                control_owner: target.control_owner().await,
                                ..Default::default()
                            };
                            for cmd in resolved_cmds {
                                let Some(outcome) =
                                    self.step(&order, cmd, sctx.clone(), &mut spoken_replies).await?
                                else {
                                    break;
                                };
                                steps.push(outcome);
                            }
                            let completed = !order.is_stopped() && !nothing_was_done(mode, &steps);
                            return Ok(TaskReport {
                                utterance: utterance.to_string(),
                                mode,
                                used_instant: false,
                                used_routine: Some(routine.name),
                                steps,
                                awaiting_confirmation,
                                spoken_replies,
                                clocks,
                                completed,
                            });
                        }
                        // Unresolved routine step transparently falls through to Planner!
                    }
                }
            }
        }

        // 1b. Direct UIA Semantic Match bypass (zero screenshot, zero LLM, ~20ms).
        if let Some(query) = extract_uia_target_query(utterance, mode) {
            let t_obs = Instant::now();
            let tree = order.unless_stopped(target.query_semantic_tree()).await;
            let mut tree = tree.transpose()?.unwrap_or_default();
            if let Some(matched) = match_uia_element(&query, &tree, mode).cloned() {
                let obs = self.safety.observations.issue(target.target_id());
                tree.observation = Some(obs.clone());
                clocks.observation_ms += t_obs.elapsed().as_secs_f64() * 1000.0;

                let t_disp = Instant::now();
                let owner = target.control_owner().await;
                let (cx, cy) = matched.bounds.center();
                let label = matched.label.trim().to_string();

                if mode == ExecutionMode::Guide {
                    let r = 34;
                    let draw_cmd = Command::Draw(DrawCommand::Shape {
                        shape: DrawShape::Circle,
                        x1: cx - r,
                        y1: cy - r,
                        x2: cx + r,
                        y2: cy + r,
                        label: Some(label.clone()),
                        color: None,
                    });
                    let sctx = SafetyContext {
                        mode,
                        control_owner: owner,
                        tree: Some(tree.clone()),
                        observation: Some(obs.clone()),
                        ..Default::default()
                    };
                    let say_cmd = Command::Say { text: format!("Here is {label}.") };
                    let say_sctx = SafetyContext {
                        mode,
                        control_owner: owner,
                        tree: Some(tree),
                        ..Default::default()
                    };
                    for (cmd, sctx) in [(draw_cmd, sctx), (say_cmd, say_sctx)] {
                        let Some(outcome) = self.step(&order, cmd, sctx, &mut spoken_replies).await? else {
                            break;
                        };
                        on_step(&outcome);
                        steps.push(outcome);
                    }
                    clocks.dispatch_ms += t_disp.elapsed().as_secs_f64() * 1000.0;
                    return Ok(TaskReport {
                        utterance: utterance.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps,
                        awaiting_confirmation: None,
                        spoken_replies,
                        clocks,
                        completed: !order.is_stopped(),
                    });
                }

                let click_cmd = Command::Click {
                    x: cx,
                    y: cy,
                    button: MouseButton::Left,
                    count: 1,
                };
                // Preserve 100% of SafetyGate semantic rules (password/sensitive & irreversible labels).
                let semantic_sctx = SafetyContext {
                    mode,
                    control_owner: owner,
                    tree: Some(tree.clone()),
                    observation: None,
                    ..Default::default()
                };
                let mut semantic_check = self
                    .safety
                    .assess(&Command::PressElement { ref_id: matched.ref_id }, &semantic_sctx);
                let outcome = if order.is_stopped() {
                    None
                } else if semantic_check.verdict != SafetyVerdict::Allow {
                    let _ = self.safety.observations.consume(&obs);
                    let asks = semantic_check.verdict == SafetyVerdict::Confirm;
                    let reason = &mut semantic_check.reason;
                    let asked = async {
                        if asks { self.ask(&click_cmd, semantic_sctx, reason, order.target).await } else { Ok(()) }
                    };
                    match order.unless_stopped(asked).await {
                        Some(asked) => {
                            asked?;
                            Some(StepOutcome { command: click_cmd, decision: semantic_check, result: None })
                        }
                        None => None,
                    }
                } else {
                    let sctx = SafetyContext {
                        mode,
                        control_owner: owner,
                        tree: Some(tree.clone()),
                        observation: Some(obs.clone()),
                        ..Default::default()
                    };
                    self.step(&order, click_cmd, sctx, &mut spoken_replies).await?
                };

                if let Some(outcome) = outcome {
                    let clicked_ok = outcome.result.as_ref().is_some_and(|r| r.ok);
                    if outcome.decision.verdict == SafetyVerdict::Confirm {
                        awaiting_confirmation = Some(outcome.command.clone());
                    }
                    on_step(&outcome);
                    steps.push(outcome);

                    if clicked_ok {
                        let say_cmd = Command::Say { text: format!("Clicked {label}.") };
                        let say_sctx = SafetyContext {
                            mode,
                            control_owner: owner,
                            tree: Some(tree),
                            ..Default::default()
                        };
                        if let Some(outcome) = self.step(&order, say_cmd, say_sctx, &mut spoken_replies).await? {
                            on_step(&outcome);
                            steps.push(outcome);
                        }
                    }
                }

                clocks.dispatch_ms += t_disp.elapsed().as_secs_f64() * 1000.0;
                let completed =
                    awaiting_confirmation.is_none() && !order.is_stopped() && !nothing_was_done(mode, &steps);
                return Ok(TaskReport {
                    utterance: utterance.to_string(),
                    mode,
                    used_instant: true,
                    used_routine: None,
                    steps,
                    awaiting_confirmation,
                    spoken_replies,
                    clocks,
                    completed,
                });
            }
        }

        // 2. Multi-step streaming observe -> plan_stream -> act -> settle loop.
        let max_turns: usize = match mode {
            ExecutionMode::Drive | ExecutionMode::Background => 6,
            ExecutionMode::Guide | ExecutionMode::DryRun => 1,
        };
        let mut step_history: Vec<String> = Vec::new();
        let mut turn_idx: usize = 0;
        let mut consecutive_refused_turns: usize = 0;
        let mut stopped_on_refusals = false;
        let mut last_shown = None;

        while turn_idx < max_turns && !order.is_stopped() {
            turn_idx += 1;

            let t_obs = Instant::now();
            let seen = order.unless_stopped(async {
                automater_std::async_rt::join!(target.capture_latest_frame(scope), target.query_semantic_tree())
            });
            let Some((frame_res, tree_res)) = seen.await else { break };
            let frame = frame_res?;
            let mut tree = tree_res?;
            let effective_scale = frame
                .as_ref()
                .map(|f| CoordScale::from_frame(f.width, f.height, f.scale, self.scale.norm1000))
                .unwrap_or(self.scale);
            let obs = self.safety.observations.issue(target.target_id());
            tree.observation = Some(obs.clone());
            last_shown = Some(tree.clone());
            clocks.observation_ms += t_obs.elapsed().as_secs_f64() * 1000.0;

            let target_app = tree
                .target_app
                .clone()
                .or_else(|| instant_ctx.frontmost_app.clone());
            let app_cheatsheet = target_app
                .as_deref()
                .and_then(lookup_cheatsheet)
                .map(ToString::to_string);
            let app_notes = target_app
                .as_deref()
                .map(|a| self.app_notes.notes_for_app(a))
                .unwrap_or_default();
            let boss_dots = self.watchtower.list(None);
            let boss_summary = if boss_dots.is_empty() {
                None
            } else {
                Some(
                    boss_dots
                        .iter()
                        .take(12)
                        .map(|d| format!("{} [{}] {:?} - {}", d.session_id, d.provider, d.state, d.title))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            };

            let req = PlanRequest {
                utterance: utterance.to_string(),
                mode,
                frame,
                tree: tree.clone(),
                app_cheatsheet,
                app_notes,
                boss_summary,
                recall_context: recall_context.clone(),
                step_history: step_history.clone(),
            };

            let t_inf = Instant::now();
            let owner = target.control_owner().await;
            let (line_tx, mut line_rx) = automater_std::async_rt::sync::mpsc::unbounded_channel::<String>();

            let plan_fut = planner.plan_stream(&req, line_tx);
            automater_std::async_rt::pin!(plan_fut);

            let mut raw_lines: Vec<String> = Vec::new();
            let turn_steps_start = steps.len();
            let mut saw_done = false;
            let mut did_mutate = false;
            let mut first_cmd_in_turn = true;
            let mut plan_result: Option<Result<Vec<String>>> = None;

            while !order.is_stopped() {
                let raw_line = if plan_result.is_some() {
                    // The model has finished: what is left are the lines it sent before.
                    let Ok(raw_line) = line_rx.try_recv() else {
                        break;
                    };
                    raw_line
                } else {
                    let next = order.unless_stopped(async {
                        automater_std::async_rt::select! {
                            biased;
                            Some(raw_line) = line_rx.recv() => Ok(raw_line),
                            res = &mut plan_fut => Err(res),
                        }
                    });
                    match next.await {
                        Some(Ok(raw_line)) => raw_line,
                        Some(Err(res)) => {
                            clocks.inference_ms += t_inf.elapsed().as_secs_f64() * 1000.0;
                            plan_result = Some(res);
                            continue;
                        }
                        None => break,
                    }
                };
                raw_lines.push(raw_line.clone());
                let Ok(cmd) = LineParser::parse_line(&raw_line, effective_scale) else {
                    continue;
                };
                if matches!(cmd, Command::Done { .. }) {
                    saw_done = true;
                }
                if cmd.is_mutating() {
                    did_mutate = true;
                }
                let t_d = Instant::now();
                let sctx = SafetyContext {
                    mode,
                    control_owner: owner,
                    tree: Some(tree.clone()),
                    observation: if first_cmd_in_turn { Some(obs.clone()) } else { None },
                    ..Default::default()
                };
                first_cmd_in_turn = false;
                let Some(outcome) = self.step(&order, cmd, sctx, &mut spoken_replies).await? else {
                    break;
                };
                clocks.dispatch_ms += t_d.elapsed().as_secs_f64() * 1000.0;
                let ok_tag = outcome.result.as_ref().map(|r| if r.ok { "ok" } else { "err" }).unwrap_or("skipped");
                step_history.push(format!("Turn {turn_idx}: {raw_line} -> {ok_tag}"));
                on_step(&outcome);
                let needs_confirm = outcome.decision.verdict == SafetyVerdict::Confirm;
                if needs_confirm {
                    awaiting_confirmation = Some(outcome.command.clone());
                }
                steps.push(outcome);
                if needs_confirm {
                    break;
                }
            }
            if order.is_stopped() {
                break;
            }

            if let Some(Err(err)) = plan_result {
                if steps.len() == turn_steps_start {
                    return Err(err);
                }
            }

            if steps.len() == turn_steps_start && !raw_lines.is_empty() {
                let joined = raw_lines
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !joined.is_empty() {
                    let fallback: String = joined.chars().take(280).collect();
                    let cmd = Command::Say { text: fallback };
                    let sctx = SafetyContext {
                        mode,
                        control_owner: owner,
                        tree: Some(tree.clone()),
                        ..Default::default()
                    };
                    if let Some(outcome) = self.step(&order, cmd, sctx, &mut spoken_replies).await? {
                        on_step(&outcome);
                        steps.push(outcome);
                    }
                }
            }

            let turn_steps = &steps[turn_steps_start..];
            let turn_all_refused = awaiting_confirmation.is_none()
                && !turn_steps.is_empty()
                && turn_steps
                    .iter()
                    .all(|step| step.decision.verdict == SafetyVerdict::Deny && step.result.is_none());
            if turn_all_refused {
                consecutive_refused_turns += 1;
                if consecutive_refused_turns >= MAX_CONSECUTIVE_REFUSED_TURNS {
                    stopped_on_refusals = true;
                    if !spoken_replies.iter().any(|s| s == REFUSED_TURNS_STOP_REPLY) {
                        spoken_replies.push(REFUSED_TURNS_STOP_REPLY.to_string());
                    }
                    break;
                }
            } else {
                consecutive_refused_turns = 0;
            }

            if saw_done
                || awaiting_confirmation.is_some()
                || !did_mutate
                || is_single_shot_drive_complete(
                    mode,
                    turn_idx,
                    utterance,
                    &steps[turn_steps_start..],
                )
            {
                break;
            }
            automater_std::async_rt::time::sleep(Duration::from_millis(220)).await;
        }
        if spoken_replies.is_empty() {
            for step in &steps {
                match &step.command {
                    Command::Draw(crate::grammar::DrawCommand::Point {
                        label: Some(lbl),
                        ..
                    })
                    | Command::Draw(crate::grammar::DrawCommand::Shape {
                        label: Some(lbl),
                        ..
                    }) if !lbl.trim().is_empty() => {
                        spoken_replies.push(lbl.clone());
                        break;
                    }
                    _ => {}
                }
            }
        }
        // A yes to an open question goes on, and what worked needs no reason.
        let did_something = steps.iter().any(|step| step.command.is_mutating() && step.result.as_ref().is_some_and(|result| result.ok));
        if last_shown.as_ref().is_some_and(|tree| tree.app_is_black)
            && awaiting_confirmation.is_none()
            && !order.is_stopped()
            && !did_something
        {
            // The apps show only the first one.
            match spoken_replies.first_mut() {
                Some(answer) => *answer = format!("{answer} {BLACK_APP}"),
                None => spoken_replies.push(BLACK_APP.into()),
            }
        }
        // The model may forget to let go of the mouse button, and the drag only ends with that.
        if self.held.button.is_some()
            && awaiting_confirmation.is_none()
            && !stopped_on_refusals
            && !order.is_stopped()
        {
            let control_owner = target.control_owner().await;
            let sctx = SafetyContext { mode, control_owner, tree: last_shown, ..Default::default() };
            if let Some(outcome) = self.step(&order, Command::ReleaseMouse, sctx, &mut spoken_replies).await? {
                if outcome.decision.verdict == SafetyVerdict::Confirm {
                    awaiting_confirmation = Some(outcome.command.clone());
                }
                on_step(&outcome);
                steps.push(outcome);
            }
        }
        let completed = awaiting_confirmation.is_none()
            && !stopped_on_refusals
            && !order.is_stopped()
            && !nothing_was_done(mode, &steps);

        Ok(TaskReport {
            utterance: utterance.to_string(),
            mode,
            used_instant: false,
            used_routine: None,
            steps,
            awaiting_confirmation,
            spoken_replies,
            clocks,
            completed,
        })
    }

    pub async fn undo_last(&mut self, mode: ExecutionMode, target: &dyn WingsuitTarget) -> Result<bool> {
        let Some(cp) = self.undo.pop_latest() else {
            return Ok(false);
        };
        if let Some(inv) = cp.inverse_command {
            return Ok(self.send(&inv, mode, false, target).await?.ok);
        }
        Ok(false)
    }

    /// Remembers what the person is asked about. `sctx` is what the check knew, and `reason` why
    /// it asks.
    async fn ask(
        &mut self,
        command: &Command,
        mut sctx: SafetyContext,
        reason: &mut String,
        target: &dyn WingsuitTarget,
    ) -> Result<()> {
        // Everything is let go by the time of the yes.
        sctx.held = Held::default();
        let mut places = match command {
            Command::Press { .. } => Some(Vec::new()),
            _ => self.safety.meets(command, &sctx),
        };
        let (mut about, mut unseen) = (None, None);
        if let Some(places) = &mut places {
            let acts = sctx.mode.allows_mutation();
            if sctx.now.is_none() && sctx.unseen.is_none() {
                (sctx.now, sctx.unseen) = self.see(command, places, acts, target).await?;
            }
            // An entry of a menu shows only while the button is down.
            let entry = |at: &(i32, i32)| {
                let there = sctx.now.as_ref().and_then(|now| now.element_at(at.0, at.1));
                there.is_some_and(|el| el.role == "menuitem")
            };
            if matches!(command, Command::Drag { .. }) && places.last().is_some_and(entry) {
                places.truncate(1);
                // Its window counts, and not the one where the drag ends.
                (sctx.now, sctx.unseen) = self.see(command, places, acts, target).await?;
            }
            unseen = sctx.unseen;
            // The question names a control with a number as the model saw it.
            let numbered = crate::safety::element_ref_of(command).is_some();
            // Of an app that shows nothing the window is known.
            let there = if unseen != Some(UNSEEN) { sctx.now } else { sctx.tree.filter(|_| numbered) };
            about = there.map(|there| self.safety.asks_about(command, places, there));
        }
        let always = unseen.is_none_or(|why| !reason.starts_with(why));
        if let Some(why) = unseen.filter(|_| always) {
            *reason = format!("{why}, and {reason}");
        }
        self.asked = Some(Asked { command: command.clone(), places, unseen, always, about });
        Ok(())
    }

    /// Why a yes to `cmd` does not count any more.
    async fn too_late(&mut self, cmd: &Command, target: &dyn WingsuitTarget) -> Result<Option<&'static str>> {
        let Some(asked) = self.asked.take().filter(|asked| asked.command == *cmd) else {
            return Ok(Some(SCREEN_CHANGED));
        };
        let Some(places) = asked.places else { return Ok(None) };
        let (now, unseen) = self.see(cmd, &places, true, target).await?;
        let Some(now) = now.filter(|_| unseen != Some(UNSEEN)) else {
            return Ok((asked.unseen != Some(UNSEEN)).then_some(SCREEN_UNSEEN));
        };
        // They were not told that this app does not show its buttons.
        if asked.unseen.is_none() && unseen.is_some() {
            return Ok(Some(SCREEN_CHANGED));
        }
        let now = self.safety.asks_about(cmd, &places, now);
        // Nobody could tell back then. By now it would go out without a question.
        let is_harmless = || !asked.always && !now.iter().any(|(_, risky)| *risky);
        let still_right = match asked.about {
            Some(about) => about == now || asked.unseen == Some(SILENT) && about[0] == now[0] && is_harmless(),
            None => is_harmless(),
        };
        Ok((!still_right).then_some(SCREEN_CHANGED))
    }

    /// Carries out the step that the person allowed, if it still meets what they were asked about.
    /// `stopped` tells whether they said stop since.
    pub async fn confirm_pending_command(
        &mut self,
        cmd: &Command,
        mode: ExecutionMode,
        target: &dyn WingsuitTarget,
        stopped: impl Fn() -> bool,
    ) -> Result<ActionResult> {
        let looks = mode.allows_mutation() && !stopped();
        let late = if looks { self.too_late(cmd, target).await } else { Ok(None) };
        // The app may have taken its time to tell.
        let why = if stopped() { Some(("Stopped.", "stopped")) } else { late?.map(|why| (why, "too_late")) };
        let Some((message, reason)) = why else { return self.carry_out(cmd, mode, target).await };
        Ok(ActionResult {
            ok: false,
            message: message.into(),
            verification: ActionVerification { state: VerificationState::Unverified, reason: reason.into() },
            elapsed_ms: 0,
        })
    }

    /// Carries out a step that the person allowed, whatever is there by now. Only for a target that
    /// makes sure by itself that nothing else is pressed.
    pub async fn carry_out(
        &mut self,
        cmd: &Command,
        mode: ExecutionMode,
        target: &dyn WingsuitTarget,
    ) -> Result<ActionResult> {
        let inverse = derive_inverse(cmd, HostPlatform::current());
        let res = self.send(cmd, mode, false, target).await?;
        if res.ok && cmd.is_mutating() && mode.allows_mutation() {
            self.find_pointer(target);
            self.note_held(cmd);
            self.undo.record(format!("{cmd:?}"), inverse, 0);
        }
        self.let_go(target).await?;
        Ok(res)
    }

    pub async fn panic_stop(&mut self, target: &dyn WingsuitTarget) -> Result<()> {
        self.safety.stop_and_reset();
        self.asked = None;
        let released = self.let_go(target).await;
        target.stop_all().await.and(released)
    }

    /// Gets everything ready for the safety check of `command`: a click needs the mouse button
    /// that an earlier step holds down, and the check has to know what is there right now.
    pub async fn prepare(
        &mut self,
        command: &Command,
        mode: ExecutionMode,
        target: &dyn WingsuitTarget,
        sctx: &mut SafetyContext,
    ) -> Result<()> {
        // A preview moves nothing, so there only the remembered place tells.
        if mode.allows_mutation() {
            if command.clicks() {
                let mut steps = self.held.let_go_of_the_button();
                if !steps.is_empty() && matches!(command, Command::HoldMouse { .. }) {
                    // It goes down where the pointer is now.
                    let there = target.pointer_position().ok().flatten();
                    steps.extend(there.map(|(x, y)| Command::Move { x, y }));
                }
                self.release(steps, target).await?;
            }
            if matches!(command, Command::HoldMouse { .. } | Command::ReleaseMouse) {
                self.find_pointer(target);
            }
        }
        sctx.held = self.held.clone();
        if let Some(places) = self.safety.meets(command, sctx) {
            // To let go of the button is right wherever the picked app is.
            let acts = mode.allows_mutation()
                && !matches!(command, Command::ReleaseMouse)
                && crate::safety::guard(command, sctx).is_none();
            (sctx.now, sctx.unseen) = self.see(command, &places, acts, target).await?;
        }
        Ok(())
    }

    /// What `command` meets at these places, and why nobody could tell all of it. `acts`: the
    /// step brings an app that the person picked to the front by itself, and what is there shows
    /// only then.
    async fn see(
        &self,
        command: &Command,
        places: &[(i32, i32)],
        acts: bool,
        target: &dyn WingsuitTarget,
    ) -> Result<(Option<SemanticTree>, Option<&'static str>)> {
        if let Some(rest) = self.acted.and_then(|acted| SETTLE.checked_sub(acted.elapsed())) {
            automater_std::runtime::sleep(rest).await;
        }
        let there = if acts { target.reach(places).await? } else { None };
        let there = match there {
            Some(there) => there,
            None => target.look(places).await,
        };
        let tell = |there: Result<SemanticTree>| match there {
            Ok(there) => (Some(there), None),
            Err(why) => match why.downcast_ref::<SilentApp>() {
                Some(SilentApp(window)) => {
                    (Some(SemanticTree { target_app: Some(window.clone()), ..Default::default() }), Some(SILENT))
                }
                None => (None, Some(UNSEEN)),
            },
        };
        let (mut now, mut unseen) = tell(there);
        // The place says where the text begins, and not where a Tab in it leads.
        if !places.is_empty() && crate::safety::goes_on_elsewhere(command, &self.held) {
            let (everything, why) = tell(target.look(&[]).await);
            unseen = if why == Some(UNSEEN) { why } else { unseen.or(why) };
            let (now, everything) = (now.get_or_insert_default(), everything.unwrap_or_default());
            // A yes counts for the window of the keys as well.
            if why == Some(SILENT) && now.target_app != everything.target_app {
                now.target_app = Some([now.target_app.take(), everything.target_app].into_iter().flatten().collect::<Vec<_>>().join(" | "));
            }
            now.elements.extend(everything.elements);
        }
        Ok((now, unseen))
    }

    fn find_pointer(&mut self, target: &dyn WingsuitTarget) {
        self.safety.pointer = target.pointer_position().ok().flatten().or(self.safety.pointer);
    }

    fn note_held(&mut self, cmd: &Command) {
        self.held.note(cmd, self.safety.pointer);
    }

    /// Releases what earlier steps hold down and nothing else: the person at the keyboard may
    /// be holding a key.
    pub async fn let_go(&mut self, target: &dyn WingsuitTarget) -> Result<()> {
        self.release(self.held.let_go(), target).await
    }

    async fn release(&mut self, steps: Vec<Command>, target: &dyn WingsuitTarget) -> Result<()> {
        for command in steps {
            let there = target.pointer_position().ok().flatten();
            if matches!(command, Command::Move { x, y } if there == Some((x, y))) {
                continue;
            }
            if !self.send(&command, ExecutionMode::Drive, false, target).await.is_ok_and(|done| done.ok) {
                // Refused, for example because another app has control by now.
                return self.leave_it_to(target).await;
            }
            self.held.note(&command, None);
        }
        Ok(())
    }

    /// The target lets go of everything itself. After a stop only it knows what is still down.
    async fn leave_it_to(&mut self, target: &dyn WingsuitTarget) -> Result<()> {
        if !self.held.is_nothing() {
            target.stop_all().await?;
            self.held = Held::default();
        }
        Ok(())
    }

    async fn send(
        &mut self,
        command: &Command,
        mode: ExecutionMode,
        ax_only: bool,
        target: &dyn WingsuitTarget,
    ) -> Result<ActionResult> {
        let step = VerifiedCommand { command: command.clone(), mode, observation_id: None, ax_only };
        let done = target.execute(step).await;
        if command.is_mutating() && mode.allows_mutation() {
            self.acted = Some(Instant::now());
        }
        done
    }

    pub async fn maybe_execute(
        &mut self,
        cmd: &Command,
        decision: &SafetyDecision,
        mode: ExecutionMode,
        target: &dyn WingsuitTarget,
        spoken: &mut Vec<String>,
    ) -> Result<Option<ActionResult>> {
        match cmd {
            Command::Say { text } if !text.trim().is_empty() => {
                if !spoken.iter().any(|s| s == text) {
                    spoken.push(text.clone());
                }
            }
            Command::Draw(crate::grammar::DrawCommand::Answer { markdown })
                if !markdown.trim().is_empty() =>
            {
                if !spoken.iter().any(|s| s == markdown) {
                    spoken.push(markdown.clone());
                }
            }
            Command::Done { summary } if !summary.trim().is_empty() => {
                if !spoken.iter().any(|s| s == summary) {
                    spoken.push(summary.clone());
                }
            }
            _ => {}
        }
        if decision.verdict != SafetyVerdict::Allow {
            return Ok(None);
        }
        let inverse = derive_inverse(cmd, HostPlatform::current());
        let res = self.send(cmd, mode, decision.ax_only, target).await;
        if !res.as_ref().is_ok_and(|done| done.ok) {
            self.safety.may_not_go_out();
        }
        let res = res?;
        if res.ok && cmd.is_mutating() && mode.allows_mutation() {
            self.note_held(cmd);
            self.undo.record(format!("{cmd:?}"), inverse, 0);
        }
        Ok(Some(res))
    }
}

/// True when an order needed an action and not one was both allowed and carried out.
/// In Guide a mark on the screen counts as well: showing is all that mode does.
fn nothing_was_done(mode: ExecutionMode, steps: &[StepOutcome]) -> bool {
    let counts = |command: &Command| {
        command.is_mutating() || (mode == ExecutionMode::Guide && matches!(command, Command::Draw(_)))
    };
    steps.iter().any(|step| step.command.is_mutating())
        && !steps
            .iter()
            .any(|step| counts(&step.command) && step.result.as_ref().is_some_and(|r| r.ok))
}

fn derive_inverse(cmd: &Command, platform: HostPlatform) -> Option<Command> {
    match cmd {
        Command::Scroll { x, y, dx, dy } => Some(Command::Scroll {
            x: *x,
            y: *y,
            dx: -*dx,
            dy: -*dy,
        }),
        Command::Type { .. } | Command::TypeElement { .. } => {
            Some(Command::Press { chord: format!("{}+z", platform.primary_mod()) })
        }
        Command::Surface(SurfaceVerb::TilePanels { .. }) => {
            Some(Command::Surface(SurfaceVerb::TilePanels { layout: "restore".into() }))
        }
        _ => None,
    }
}

fn is_single_shot_drive_complete(
    mode: ExecutionMode,
    turn_idx: usize,
    utterance: &str,
    turn_steps: &[StepOutcome],
) -> bool {
    if mode != ExecutionMode::Drive || turn_idx != 1 {
        return false;
    }
    let lower_u = utterance.to_ascii_lowercase();
    if lower_u.contains(" and ") || lower_u.contains(" then ") {
        return false;
    }
    let mut saw_single_shot = false;
    for step in turn_steps {
        if step.decision.verdict != SafetyVerdict::Allow {
            return false;
        }
        if step.result.as_ref().is_some_and(|r| !r.ok) {
            return false;
        }
        match &step.command {
            Command::Open { .. }
            | Command::Press { .. }
            | Command::Scroll { .. }
            | Command::Type { .. } => {
                saw_single_shot = true;
            }
            Command::Say { .. } | Command::Done { .. } | Command::Draw(_) => {}
            _ => return false,
        }
    }
    saw_single_shot
}

fn extract_uia_target_query(utterance: &str, mode: ExecutionMode) -> Option<String> {
    let cleaned = utterance
        .trim()
        .trim_end_matches(|c| c == '.' || c == '!' || c == '?')
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains(" and ") || lower.contains(" then ") || lower.contains(';') {
        return None;
    }

    let prefixes: &[&str] = if mode == ExecutionMode::Guide {
        &[
            "show me ",
            "highlight ",
            "where is ",
            "click on ",
            "click ",
            "tap on ",
            "tap ",
            "press ",
        ]
    } else {
        &["click on ", "click ", "tap on ", "tap ", "press "]
    };

    for prefix in prefixes {
        if lower.starts_with(prefix) {
            let raw = cleaned[prefix.len()..].trim().trim_matches('"').trim_matches('\'').trim();
            if raw.is_empty() {
                return None;
            }
            if *prefix == "press " && is_keyboard_chord(raw) {
                return None;
            }
            return Some(raw.to_string());
        }
    }
    None
}

fn strip_uia_filler_words(query: &str) -> String {
    let mut s = query.trim();
    // `get`, because a name may have a letter of several bytes at that place.
    if s.len() > 4 && s.get(..4).is_some_and(|start| start.eq_ignore_ascii_case("the ")) {
        s = s[4..].trim();
    }
    for suffix in [" button", " icon", " tab", " link"] {
        if s.len() > suffix.len()
            && s.get(s.len() - suffix.len()..).is_some_and(|end| end.eq_ignore_ascii_case(suffix))
        {
            s = s[..s.len() - suffix.len()].trim();
            break;
        }
    }
    s.to_string()
}

fn contains_word_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    for (idx, _) in haystack.match_indices(needle) {
        let left_ok = idx == 0
            || haystack[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let end = idx + needle.len();
        let right_ok = end == haystack.len()
            || haystack[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

fn score_uia_label(query: &str, label: &str) -> u32 {
    // Apps write "Don’t Save" and "Wi‑Fi" with an apostrophe and a hyphen that no key types.
    let plain = |text: &str| text.trim().replace('\u{2019}', "'").replace('\u{2011}', "-").to_ascii_lowercase();
    let (q, l) = (plain(query), plain(label));
    if q.is_empty() || l.is_empty() {
        return 0;
    }
    if l == q {
        100
    } else if l.starts_with(&q) {
        80
    } else if contains_word_boundary(&l, &q) {
        65
    } else {
        0
    }
}

fn uia_role_priority(role: &str) -> u8 {
    match role.trim().to_ascii_lowercase().as_str() {
        "button" | "menuitem" | "tabitem" | "hyperlink" | "link" | "checkbox" | "radiobutton"
        | "listitem" | "treeitem" | "combobox" | "splitbutton" => 2,
        "edit" | "textfield" | "searchfield" => 1,
        _ => 0,
    }
}

pub fn match_uia_element<'a>(
    query: &str,
    tree: &'a SemanticTree,
    mode: ExecutionMode,
) -> Option<&'a SemanticElement> {
    let stripped = strip_uia_filler_words(query);
    let mut scored: Vec<(u32, u8, &SemanticElement)> = tree
        .elements
        .iter()
        .filter(|el| {
            !el.sensitive
                && (mode == ExecutionMode::Guide || el.enabled)
                && !el.label.trim().is_empty()
                && el.bounds.width > 0
                && el.bounds.height > 0
        })
        .filter_map(|el| {
            let s_raw = score_uia_label(query, &el.label);
            let s_clean = if stripped != query {
                score_uia_label(&stripped, &el.label)
            } else {
                0
            };
            let score = s_raw.max(s_clean);
            (score >= 65).then_some((score, uia_role_priority(&el.role), el))
        })
        .collect();

    if scored.is_empty() {
        return None;
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let best_score = scored[0].0;
    let strictly_unambiguous = scored.len() == 1 || best_score > scored[1].0;
    if best_score >= 65 && (strictly_unambiguous || best_score >= 80) {
        Some(scored[0].2)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        providers::{DemoPlanner, LocalHeuristicDecider},
        target::{
            ActionVerification, FakeTarget, Rect, SemanticElement, SemanticTree, TargetKind,
            VerificationState,
        },
    };

    fn test_block_on<F: std::future::Future>(f: F) -> F::Output {
        automater_std::async_rt::runtime::Runtime::new().unwrap().block_on(f)
    }

    #[test]
    fn engine_executes_instant_guide_and_routine_and_supports_undo() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("fixture", TargetKind::LocalDesktop);
        target.set_tree(SemanticTree {
            observation: None,
            target_app: Some("FixtureApp".into()),
            unchanged: false,
            app_is_black: false,
            elements: vec![SemanticElement {
                ref_id: 1,
                role: "Button".into(),
                label: "Refresh".into(),
                bounds: Rect { x: 10, y: 10, width: 80, height: 30 },
                enabled: true,
                focused: false,
                sensitive: false,
                value_preview: None,
            }],
        });

        // 1. Instant command bypasses planner and records an undo checkpoint.
        let r1 = engine
            .run_utterance(
                "scroll down",
                ExecutionMode::Background,
                &CaptureScope::WholeDisplay { display_index: 0 },
                &InstantContext::default(),
                target.clone(),
                &DemoPlanner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(r1.used_instant);
        assert_eq!(engine.undo.len(), 1);
        assert!(engine.undo_last(ExecutionMode::Background, target.as_ref()).await.unwrap());

        // 2. Saved routine resolves uniquely by role+label without calling planner.
        engine.routines.push(Routine {
            name: "sync".into(),
            target_app: "FixtureApp".into(),
            steps: vec![RoutineStep::PressRole {
                role: "Button".into(),
                label: "Refresh".into(),
            }],
        });
        let r2 = engine
            .run_utterance(
                "run sync",
                ExecutionMode::Background,
                &CaptureScope::WholeDisplay { display_index: 0 },
                &InstantContext::default(),
                target.clone(),
                &DemoPlanner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert_eq!(r2.used_routine.as_deref(), Some("sync"));

        // 3. Guide mode runs DemoPlanner draw commands and refuses any mutation.
        let r3 = engine
            .run_utterance(
                "how do I export?",
                ExecutionMode::Guide,
                &CaptureScope::WholeDisplay { display_index: 0 },
                &InstantContext::default(),
                target.clone(),
                &DemoPlanner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(!r3.spoken_replies.is_empty());
        assert!(r3.completed);
        });
    }

    struct CountingPlanner {
        calls: std::sync::atomic::AtomicUsize,
        lines: Vec<String>,
    }

    impl PlannerBackend for CountingPlanner {
        fn label(&self) -> String {
            "Counting".into()
        }
        fn plan_lines<'a>(
            &'a self,
            _req: &'a PlanRequest,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<String>>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(self.lines.clone())
            })
        }
    }

    #[test]
    fn direct_uia_bypass_clicks_in_drive_and_circles_in_guide_with_safety_preserved() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("uia-fixture", TargetKind::LocalDesktop);
        target.set_tree(SemanticTree {
            observation: None,
            target_app: Some("Mail".into()),
            unchanged: false,
            app_is_black: false,
            elements: vec![
                SemanticElement {
                    ref_id: 1,
                    role: "Button".into(),
                    label: "Refresh".into(),
                    bounds: Rect { x: 10, y: 10, width: 80, height: 30 },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 2,
                    role: "Button".into(),
                    label: "Send Email".into(),
                    bounds: Rect { x: 200, y: 10, width: 100, height: 30 },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 3,
                    role: "PasswordField".into(),
                    label: "Account Password".into(),
                    bounds: Rect { x: 10, y: 60, width: 200, height: 30 },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 4,
                    role: "Button".into(),
                    label: "Open File".into(),
                    bounds: Rect { x: 10, y: 110, width: 90, height: 30 },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 5,
                    role: "Button".into(),
                    label: "Save File".into(),
                    bounds: Rect { x: 110, y: 110, width: 90, height: 30 },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
            ],
        });

        let planner = CountingPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            lines: vec!["say \"Fell through to vision planner.\"".into()],
        };
        let scope = CaptureScope::WholeDisplay { display_index: 0 };

        // 1. Drive mode: "click Refresh" bypasses screenshot + LLM and clicks center (50, 25).
        let r_drive = engine
            .run_utterance(
                "click Refresh",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(r_drive.used_instant);
        assert!(r_drive.completed);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
        assert_eq!(r_drive.spoken_replies, vec!["Clicked Refresh."]);
        assert!(matches!(
            r_drive.steps[0].command,
            Command::Click { x: 50, y: 25, button: MouseButton::Left, count: 1 }
        ));

        // 2. Non-chord "press Refresh" also uses Direct UIA bypass.
        let r_press = engine
            .run_utterance(
                "press Refresh",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(r_press.used_instant);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 0);

        // 3. Guide mode: "show me Refresh" circles (50, 25) r=34 with zero mutations.
        let r_guide = engine
            .run_utterance(
                "show me Refresh",
                ExecutionMode::Guide,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(r_guide.used_instant);
        assert!(r_guide.completed);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
        assert_eq!(r_guide.spoken_replies, vec!["Here is Refresh."]);
        assert_eq!(
            r_guide.steps[0].command,
            Command::Draw(DrawCommand::Shape {
                shape: DrawShape::Circle,
                x1: 50 - 34,
                y1: 25 - 34,
                x2: 50 + 34,
                y2: 25 + 34,
                label: Some("Refresh".into()),
                color: None,
            })
        );

        // 4. Irreversible button ("Send Email") MUST require confirmation.
        let r_send = engine
            .run_utterance(
                "click Send Email",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(!r_send.completed);
        assert!(r_send.awaiting_confirmation.is_some());
        assert_eq!(r_send.steps[0].decision.verdict, SafetyVerdict::Confirm);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 0);

        // 5. Sensitive password label MUST be denied even when `sensitive` flag was false.
        let r_pw = engine
            .run_utterance(
                "click Account Password",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert_eq!(r_pw.steps[0].decision.verdict, SafetyVerdict::Deny);
        assert!(r_pw.steps[0].result.is_none());
        assert_eq!(planner.calls.load(Ordering::SeqCst), 0);

        // 6. Ambiguous word-boundary contains ("click file" matches both Open File and Save File at 65)
        // falls through seamlessly to the vision planner!
        let r_ambig = engine
            .run_utterance(
                "click file",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(!r_ambig.used_instant);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 1);
        });
    }

    #[test]
    fn single_shot_drive_action_skips_redundant_second_planner_turn() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("single-shot", TargetKind::LocalDesktop);
        let planner = CountingPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            lines: vec!["open notepad".into()],
        };
        let scope = CaptureScope::WholeDisplay { display_index: 0 };

        // Utterance doesn't trigger InstantEngine, planner returns `open notepad` without `done`.
        let report = engine
            .run_utterance(
                "launch my text editor",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();
        assert!(report.completed);
        assert_eq!(planner.calls.load(Ordering::SeqCst), 1);
        });
    }

    struct ScriptedTurnPlanner {
        calls: std::sync::atomic::AtomicUsize,
        turns: Vec<Vec<String>>,
    }

    impl PlannerBackend for ScriptedTurnPlanner {
        fn label(&self) -> String {
            "ScriptedTurn".into()
        }
        fn plan_lines<'a>(
            &'a self,
            _req: &'a PlanRequest,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<String>>> + Send + 'a>>
        {
            Box::pin(async move {
                let idx = self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(self
                    .turns
                    .get(idx)
                    .or_else(|| self.turns.last())
                    .cloned()
                    .unwrap_or_default())
            })
        }
    }

    #[test]
    fn an_order_lets_go_of_what_it_holds_and_of_nothing_else() {
        let key = |key: &str| Command::ReleaseKey { key: key.into() };
        let released = |target: &FakeTarget| -> Vec<Command> {
            let steps = target.executed_commands().into_iter().map(|step| step.command);
            steps.filter(|step| matches!(step, Command::ReleaseKey { .. } | Command::ReleaseMouse)).collect()
        };
        test_block_on(async {
        for (plan, let_go) in [
            (["hold shift", "hold w", "click 10 10", "done \"Selected.\""], vec![key("w"), key("shift")]),
            (["hold shift", "release shift", "click 10 10", "done \"Done.\""], vec![key("shift")]),
            (["hold ctrl+shift", "release ctrl", "click 10 10", "done \"Done.\""], vec![key("ctrl"), key("shift")]),
            (["hold ctrl", "hold shift", "release shift+ctrl", "done \"Done.\""], vec![key("shift+ctrl")]),
            // Stops at the question whether to close the window.
            (["hold mouse left", "move 20 20", "press cmd+w", "done"], vec![Command::ReleaseMouse]),
            // The person at the keyboard may hold a key: leave it alone.
            (["click 10 10", "press a", "click 10 10", "done \"Clicked.\""], vec![]),
        ] {
            let target = FakeTarget::new("held", TargetKind::LocalDesktop);
            let planner = CountingPlanner {
                calls: std::sync::atomic::AtomicUsize::new(0),
                lines: plan.map(String::from).into(),
            };
            WingsuitEngine::default()
                .run_utterance(
                    "select all pictures up to the last one",
                    ExecutionMode::Drive,
                    &CaptureScope::WholeDisplay { display_index: 0 },
                    &InstantContext::default(),
                    target.clone(),
                    &planner,
                    &LocalHeuristicDecider,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(released(&target), let_go, "{plan:?}");
            assert!(!target.was_stopped(), "{plan:?}");
        }

        let target = FakeTarget::new("approved", TargetKind::LocalDesktop);
        let hold = Command::HoldKey { key: "shift".into() };
        WingsuitEngine::default().carry_out(&hold, ExecutionMode::Drive, target.as_ref()).await.unwrap();
        assert_eq!(released(&target), [key("shift")], "an approved step ends the order as well");
        });
    }

    #[test]
    fn when_another_app_has_control_by_then_everything_is_let_go() {
        test_block_on(async {
            let target = FakeTarget::new("taken", TargetKind::LocalDesktop);
            let mut engine = WingsuitEngine::default();
            engine.note_held(&Command::HoldKey { key: "shift".into() });
            // From now on the target refuses every step.
            target.set_control_owner(crate::target::ControlOwner::Physical).await.unwrap();
            engine.let_go(target.as_ref()).await.unwrap();
            assert!(target.was_stopped() && target.executed_commands().is_empty());
        });
    }

    #[test]
    fn an_emergency_stop_reaches_the_target_whatever_is_held() {
        let target = FakeTarget::new("stop", TargetKind::LocalDesktop);
        test_block_on(WingsuitEngine::default().panic_stop(target.as_ref())).unwrap();
        assert!(target.was_stopped());
    }

    /// A screen, a model and a second opinion in one. At `moment` the person says stop.
    struct StoppedAt {
        moment: &'static str,
        stop: Arc<AtomicBool>,
        screen: Arc<FakeTarget>,
        lines: Vec<&'static str>,
    }

    impl StoppedAt {
        fn reached(&self, moment: &str) -> bool {
            if self.moment == moment {
                self.stop.store(true, Ordering::SeqCst);
            }
            self.moment == moment
        }
    }

    impl WingsuitTarget for StoppedAt {
        fn target_id(&self) -> &str {
            self.screen.target_id()
        }
        fn target_kind(&self) -> TargetKind {
            self.screen.target_kind()
        }
        fn capabilities(&self) -> crate::target::TargetCapabilities {
            self.screen.capabilities()
        }
        fn capture_latest_frame<'a>(
            &'a self,
            scope: &'a CaptureScope,
        ) -> crate::BoxFuture<'a, Result<Option<crate::target::FrameEnvelope>>> {
            if self.reached("picture") {
                return Box::pin(std::future::pending());
            }
            self.screen.capture_latest_frame(scope)
        }
        fn query_semantic_tree<'a>(&'a self) -> crate::BoxFuture<'a, Result<SemanticTree>> {
            if self.reached("list of buttons") {
                return Box::pin(std::future::pending());
            }
            self.screen.query_semantic_tree()
        }
        fn execute<'a>(&'a self, step: VerifiedCommand) -> crate::BoxFuture<'a, Result<ActionResult>> {
            Box::pin(async move {
                if matches!(step.command, Command::Wait { .. }) && self.reached("pause") {
                    std::future::pending::<()>().await;
                }
                let done = self.screen.execute(step).await;
                self.reached("step");
                done
            })
        }
        fn set_control_owner<'a>(
            &'a self,
            owner: crate::target::ControlOwner,
        ) -> crate::BoxFuture<'a, Result<()>> {
            self.screen.set_control_owner(owner)
        }
        fn control_owner<'a>(&'a self) -> crate::BoxFuture<'a, crate::target::ControlOwner> {
            self.screen.control_owner()
        }
        fn stop_all<'a>(&'a self) -> crate::BoxFuture<'a, Result<()>> {
            self.screen.stop_all()
        }
    }

    impl PlannerBackend for StoppedAt {
        fn label(&self) -> String {
            "Stopped".into()
        }
        fn plan_lines<'a>(&'a self, _: &'a PlanRequest) -> crate::BoxFuture<'a, Result<Vec<String>>> {
            Box::pin(async move {
                self.reached("model");
                Ok(self.lines.iter().map(|line| line.to_string()).collect())
            })
        }
        fn plan_stream<'a>(
            &'a self,
            req: &'a PlanRequest,
            on_line: automater_std::async_rt::sync::mpsc::UnboundedSender<String>,
        ) -> crate::BoxFuture<'a, Result<Vec<String>>> {
            Box::pin(async move {
                let lines = self.plan_lines(req).await?;
                for line in &lines {
                    let _ = on_line.send(line.clone());
                }
                // Without `done` it goes on thinking.
                if lines.last().is_none_or(|line| line != "done") {
                    std::future::pending::<()>().await;
                }
                Ok(lines)
            })
        }
    }

    impl DeciderBackend for StoppedAt {
        fn decide<'a>(
            &'a self,
            question: DeciderQuestion,
            utterance: &'a str,
            command: Option<&'a Command>,
        ) -> crate::BoxFuture<'a, Result<crate::providers::DeciderAnswer>> {
            Box::pin(async move {
                self.reached("second opinion");
                if self.reached("slow second opinion") {
                    std::future::pending::<()>().await;
                }
                LocalHeuristicDecider.decide(question, utterance, command).await
            })
        }
    }

    #[test]
    fn a_stop_ends_an_order_wherever_it_is() {
        let button = |ref_id: u32, label: &str| SemanticElement {
            ref_id,
            role: "button".into(),
            label: label.into(),
            bounds: Rect { x: 10, y: 40 * ref_id as i32, width: 80, height: 30 },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        };
        let press = |label: &str| RoutineStep::PressRole { role: "button".into(), label: label.into() };
        let mut wrong = Vec::new();
        for (moment, order, lines, steps) in [
            // The model thinks: before its first step, after one, and while a key is held.
            ("model", "sort the inbox", vec![], 0),
            ("step", "sort the inbox", vec!["click 10 10"], 1),
            ("step", "sort the inbox", vec!["hold shift"], 1),
            ("second opinion", "sort the inbox", vec!["click 10 10", "click 20 20", "done"], 0),
            ("second opinion", "click", vec![], 0),
            ("second opinion", "click Refresh", vec![], 0),
            ("slow second opinion", "sort the inbox", vec!["click 10 10", "done"], 0),
            ("slow second opinion", "click", vec![], 0),
            ("slow second opinion", "click Refresh", vec![], 0),
            ("picture", "sort the inbox", vec!["click 10 10", "done"], 0),
            ("list of buttons", "sort the inbox", vec!["click 10 10", "done"], 0),
            ("list of buttons", "click Refresh", vec![], 0),
            ("list of buttons", "run sync", vec![], 0),
            ("step", "run sync", vec![], 1),
            ("pause", "sort the inbox", vec!["wait 5000", "click 10 10", "done"], 0),
        ] {
            let mut engine = WingsuitEngine::default();
            engine.routines.push(Routine {
                name: "sync".into(),
                target_app: "FixtureApp".into(),
                steps: vec![press("Refresh"), press("Save File")],
            });
            let fixture = Arc::new(StoppedAt {
                moment,
                stop: Arc::default(),
                screen: FakeTarget::new("stopped", TargetKind::LocalDesktop),
                lines,
            });
            fixture.screen.set_tree(SemanticTree {
                elements: vec![button(1, "Refresh"), button(2, "Save File")],
                ..Default::default()
            });
            let (scope, ctx) = (CaptureScope::WholeDisplay { display_index: 0 }, InstantContext::default());
            let run = engine.run_utterance_streaming(
                order,
                ExecutionMode::Drive,
                &scope,
                &ctx,
                fixture.clone(),
                fixture.as_ref(),
                fixture.as_ref(),
                None,
                Some(Arc::clone(&fixture.stop)),
                |_| {},
            );
            let ended = test_block_on(async {
                automater_std::async_rt::time::timeout(Duration::from_secs(2), run).await
            });
            let told = match ended {
                Err(_) => "goes on",
                Ok(Ok(report)) if report.completed => "calls it done",
                Ok(Ok(report)) if report.awaiting_confirmation.is_some() => "asks",
                Ok(Ok(_)) => "ended",
                Ok(Err(_)) => "failed",
            };
            let took = fixture.screen.executed_commands().len();
            if (told, took) != ("ended", steps) {
                wrong.push(format!("stop at {moment:?} of {order:?}: {told}, {took} steps instead of {steps}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_name_is_found_however_its_apostrophe_and_hyphen_are_written() {
        // macOS writes the first of each pair, a keyboard types the second.
        for (one, other) in [("Don\u{2019}t Save", "Don't Save"), ("Wi\u{2011}Fi", "Wi-Fi")] {
            assert_eq!(score_uia_label(one, other), 100, "{one}");
            assert_eq!(score_uia_label(other, one), 100, "{other}");
        }
    }

    #[test]
    fn a_name_with_accents_or_in_another_script_is_no_problem() {
        assert_eq!(strip_uia_filler_words("café"), "café");
        assert_eq!(strip_uia_filler_words("the café button"), "café");
        assert_eq!(strip_uia_filler_words("設定を開く"), "設定を開く");
    }

    #[test]
    fn undo_forgets_what_happened_before_the_last_app_was_opened() {
        let mut undo = UndoJournal::default();
        let mut does = |command: Command| undo.record(format!("{command:?}"), None, 0);
        does(Command::Type { text: "milk".into() });
        does(Command::Open { target: "notes".into() });
        does(Command::Press { chord: "ctrl+b".into() });
        undo.forget_before_open();
        undo.forget_before_open();
        assert_eq!(undo.stack.iter().map(|step| step.id).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn typed_text_is_undone_with_the_shortcut_of_the_system() {
        let typed = Command::Type { text: "hi".into() };
        for (platform, chord) in [
            (HostPlatform::Macos, "cmd+z"),
            (HostPlatform::Windows, "ctrl+z"),
            (HostPlatform::Linux, "ctrl+z"),
        ] {
            assert_eq!(derive_inverse(&typed, platform), Some(Command::Press { chord: chord.into() }));
        }
    }

    #[test]
    fn an_order_that_guide_refuses_does_not_count_as_done() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("guide-only", TargetKind::LocalDesktop);
        let planner = CountingPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            lines: vec!["click 10 10".into()],
        };
        let scope = CaptureScope::WholeDisplay { display_index: 0 };

        // One instant order, one that goes through the planner.
        for (order, instant) in [("open github.com", true), ("sort the inbox by date", false)] {
            let report = engine
                .run_utterance(
                    order,
                    ExecutionMode::Guide,
                    &scope,
                    &InstantContext::default(),
                    target.clone(),
                    &planner,
                    &LocalHeuristicDecider,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(report.used_instant, instant, "{order}");
            assert!(!report.completed, "{order} was reported as done");
        }
        assert!(target.executed_commands().is_empty());
        });
    }

    #[test]
    fn a_failed_action_is_not_done_but_a_mark_in_guide_is() {
        let step = |line: &str, ok: Option<bool>| StepOutcome {
            command: LineParser::parse_line(line, CoordScale::default()).unwrap(),
            decision: SafetyDecision {
                verdict: if ok.is_some() { SafetyVerdict::Allow } else { SafetyVerdict::Deny },
                tier: crate::safety::SafetyTier::Tier0Guard,
                reason: String::new(),
                ax_only: false,
                requires_decider: false,
            },
            result: ok.map(|ok| ActionResult {
                ok,
                message: String::new(),
                verification: ActionVerification { state: VerificationState::Unverified, reason: String::new() },
                elapsed_ms: 0,
            }),
        };
        let (drive, guide) = (ExecutionMode::Drive, ExecutionMode::Guide);
        let mark = r#"circle 10 10 20 "Here""#;
        assert!(nothing_was_done(drive, &[step("click 1 1", Some(false))]));
        assert!(!nothing_was_done(drive, &[step("click 1 1", Some(false)), step("click 2 2", Some(true))]));
        assert!(nothing_was_done(drive, &[step(mark, Some(true)), step("click 1 1", Some(false))]));
        assert!(!nothing_was_done(guide, &[step(mark, Some(true)), step("click 1 1", None)]));
        assert!(nothing_was_done(guide, &[step(r#"say "On it""#, Some(true)), step("click 1 1", None)]));
        assert!(!nothing_was_done(drive, &[step(r#"say "Hello""#, Some(true))]));
    }

    #[test]
    fn stops_after_three_consecutive_refused_turns_without_burning_max_turns() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("refused-breaker", TargetKind::LocalDesktop);
        let planner = CountingPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            lines: vec![r#"type "%COMSPEC% /c del /f /s /q C:\important""#.into()],
        };
        let scope = CaptureScope::WholeDisplay { display_index: 0 };

        let report = engine
            .run_utterance(
                "clean up that folder and verify",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();

        assert_eq!(planner.calls.load(Ordering::SeqCst), 3);
        assert!(!report.completed);
        assert!(report.awaiting_confirmation.is_none());
        assert!(
            report
                .spoken_replies
                .iter()
                .any(|reply| reply.contains("three refused turns") && reply.contains("nothing ran")),
            "expected refused-turn circuit-breaker reply, got: {:?}",
            report.spoken_replies
        );
        assert_eq!(report.steps.len(), 3);
        assert!(report
            .steps
            .iter()
            .all(|s| s.decision.verdict == SafetyVerdict::Deny && s.result.is_none()));
        });
    }

    #[test]
    fn allowed_turn_resets_consecutive_refused_turn_counter() {
        test_block_on(async {
        let mut engine = WingsuitEngine::default();
        let target = FakeTarget::new("refused-reset", TargetKind::LocalDesktop);
        let refused = vec![r#"type "rm -rf /""#.into()];
        let planner = ScriptedTurnPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            turns: vec![
                refused.clone(),
                refused.clone(),
                vec!["scroll 10 10 0 120".into()],
                refused.clone(),
                vec!["done \"Finished safely.\"".into()],
            ],
        };
        let scope = CaptureScope::WholeDisplay { display_index: 0 };

        let report = engine
            .run_utterance(
                "scroll down and finish safely",
                ExecutionMode::Drive,
                &scope,
                &InstantContext::default(),
                target.clone(),
                &planner,
                &LocalHeuristicDecider,
                None,
            )
            .await
            .unwrap();

        assert_eq!(planner.calls.load(Ordering::SeqCst), 5);
        assert!(report.completed);
        assert!(report
            .spoken_replies
            .iter()
            .all(|reply| !reply.contains("three refused turns")));
        });
    }

    /// A desktop whose screen changes with the steps.
    struct Desk {
        fake: Arc<FakeTarget>,
        /// Where the pointer really is. The person can move it as well.
        pointer: std::sync::Mutex<(i32, i32)>,
        /// Takes no step, and says so.
        refuses: AtomicBool,
        /// Shows its list to the model, and nothing right before a step, once it took this many.
        blind: std::sync::Mutex<Option<usize>>,
        /// Whether the app that the person picked is behind another one. It tells nothing then.
        behind: std::sync::Mutex<Option<bool>>,
        /// It comes forward and does not tell what is there. By the next look Mini covers it again.
        silent: AtomicBool,
        /// The name of its window, when it shows its buttons to nobody.
        hides: std::sync::Mutex<Option<String>>,
        /// The same for the one that has the keyboard, when that is another. An empty name: not in time.
        keys_hide: std::sync::Mutex<Option<&'static str>>,
        /// How often it gave out its list. The numbers of a control count in the last one only.
        lists: std::sync::atomic::AtomicUsize,
        looks: std::sync::atomic::AtomicUsize,
        /// How long it takes to show a step, and when the last ones came.
        slow: std::sync::Mutex<(Duration, Vec<std::time::Instant>)>,
        /// What it shows after these steps.
        shows: fn(&[Command]) -> Vec<SemanticElement>,
    }

    impl Desk {
        fn new(pointer: (i32, i32), shows: fn(&[Command]) -> Vec<SemanticElement>) -> Arc<Self> {
            let fake = FakeTarget::new("desk", TargetKind::LocalDesktop);
            let (refuses, blind, behind, silent, hides, keys_hide, lists, looks, slow) = Default::default();
            Arc::new(Self { fake, pointer: pointer.into(), refuses, blind, behind, silent, hides, keys_hide, lists, looks, slow, shows })
        }

        fn is_behind(&self) -> bool {
            *self.behind.lock().unwrap() == Some(true)
        }

        fn is_blind(&self) -> bool {
            self.blind.lock().unwrap().is_some_and(|after| self.steps().len() >= after)
        }

        fn elements(&self) -> Vec<SemanticElement> {
            let mut steps = self.steps();
            let (needs, came) = &*self.slow.lock().unwrap();
            steps.truncate(steps.len() - came.iter().filter(|at| at.elapsed() < *needs).count());
            if self.is_behind() { Vec::new() } else { (self.shows)(&steps) }
        }

        fn steps(&self) -> Vec<Command> {
            let steps = self.fake.executed_commands().into_iter().map(|step| step.command);
            steps.filter(Command::is_mutating).collect()
        }
    }

    impl WingsuitTarget for Desk {
        fn target_id(&self) -> &str {
            self.fake.target_id()
        }
        fn target_kind(&self) -> TargetKind {
            self.fake.target_kind()
        }
        fn capabilities(&self) -> crate::target::TargetCapabilities {
            self.fake.capabilities()
        }
        fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
            Ok(Some(*self.pointer.lock().unwrap()))
        }
        fn capture_latest_frame<'a>(
            &'a self,
            _: &'a CaptureScope,
        ) -> crate::BoxFuture<'a, Result<Option<crate::target::FrameEnvelope>>> {
            Box::pin(async { Ok(None) })
        }
        fn query_semantic_tree<'a>(&'a self) -> crate::BoxFuture<'a, Result<SemanticTree>> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            let target_app = Some("Letters".into());
            let app_is_black = self.hides.lock().unwrap().is_some();
            Box::pin(async move { Ok(SemanticTree { target_app, app_is_black, elements: self.elements(), ..Default::default() }) })
        }
        /// Like Windows it tells nothing about other places when it is asked about some.
        fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> crate::BoxFuture<'a, Result<SemanticTree>> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            let keys = self.keys_hide.lock().unwrap().filter(|_| places.is_empty());
            if self.is_blind() || keys == Some("") {
                return Box::pin(async { Err(automater_std::err::anyhow!("nobody answers")) });
            }
            if let Some(window) = keys {
                return Box::pin(async { Err(crate::safety::SilentApp(window.into()).into()) });
            }
            if let Some(window) = self.hides.lock().unwrap().clone() {
                return Box::pin(async { Err(crate::safety::SilentApp(window).into()) });
            }
            let mut elements = self.elements();
            let asked = |el: &SemanticElement| places.iter().any(|(x, y)| el.bounds.contains(*x, *y));
            elements.retain(|el| places.is_empty() || el.focused || asked(el));
            let target_app = Some(vec!["Letters"; places.len().max(1)].join(" | "));
            Box::pin(async { Ok(SemanticTree { target_app, elements, ..Default::default() }) })
        }
        fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> crate::BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
            Box::pin(async move {
                if self.behind.lock().unwrap().is_none() {
                    return Ok(None);
                }
                if self.is_blind() {
                    return Err(automater_std::err::anyhow!("it does not come"));
                }
                *self.behind.lock().unwrap() = Some(false);
                if self.silent.load(Ordering::SeqCst) {
                    return Ok(Some(Err(automater_std::err::anyhow!("it does not tell"))));
                }
                Ok(Some(self.look(places).await))
            })
        }
        fn execute<'a>(&'a self, step: VerifiedCommand) -> crate::BoxFuture<'a, Result<ActionResult>> {
            Box::pin(async move {
                if self.refuses.load(Ordering::SeqCst) {
                    let step = VerifiedCommand { mode: ExecutionMode::Guide, ..step };
                    return self.fake.execute(step).await;
                }
                if step.mode.allows_mutation() {
                    match step.command {
                        Command::Move { x, y } | Command::Click { x, y, .. } | Command::Drag { x2: x, y2: y, .. } => {
                            *self.pointer.lock().unwrap() = (x, y);
                        }
                        _ => {}
                    }
                    if step.command.is_mutating() {
                        self.slow.lock().unwrap().1.push(std::time::Instant::now());
                    }
                }
                self.fake.execute(step).await
            })
        }
        fn set_control_owner<'a>(
            &'a self,
            owner: crate::target::ControlOwner,
        ) -> crate::BoxFuture<'a, Result<()>> {
            self.fake.set_control_owner(owner)
        }
        fn control_owner<'a>(&'a self) -> crate::BoxFuture<'a, crate::target::ControlOwner> {
            self.fake.control_owner()
        }
        fn stop_all<'a>(&'a self) -> crate::BoxFuture<'a, Result<()>> {
            self.fake.stop_all()
        }
    }

    /// Gives an order to the desk. `lines` is what the model answers, if it is asked.
    fn give(desk: &Arc<Desk>, engine: &mut WingsuitEngine, mode: ExecutionMode, order: &str, lines: &[&str]) -> TaskReport {
        try_to_give(desk, engine, mode, order, lines).unwrap()
    }

    fn try_to_give(
        desk: &Arc<Desk>,
        engine: &mut WingsuitEngine,
        mode: ExecutionMode,
        order: &str,
        lines: &[&str],
    ) -> Result<TaskReport> {
        let planner = CountingPlanner {
            calls: std::sync::atomic::AtomicUsize::new(0),
            lines: lines.iter().map(|line| line.to_string()).collect(),
        };
        test_block_on(engine.run_utterance(
            order,
            mode,
            &CaptureScope::WholeDisplay { display_index: 0 },
            &InstantContext::default(),
            desk.clone(),
            &planner,
            &LocalHeuristicDecider,
            None,
        ))
    }

    /// Runs these lines in Drive. Tells what was carried out, and what the order asks for.
    fn drive(desk: &Arc<Desk>, lines: &[&str]) -> (Vec<Command>, Option<Command>) {
        let report = give(desk, &mut WingsuitEngine::default(), ExecutionMode::Drive, "tidy up", lines);
        (desk.steps(), report.awaiting_confirmation)
    }

    fn command(line: &str) -> Command {
        LineParser::parse_line(line, CoordScale::default()).unwrap()
    }

    fn commands(lines: &[&str]) -> Vec<Command> {
        lines.iter().map(|line| command(line)).collect()
    }

    fn shown(ref_id: u32, role: &str, label: &str, bounds: (i32, i32, u32, u32)) -> SemanticElement {
        let (x, y, width, height) = bounds;
        SemanticElement {
            ref_id,
            role: role.into(),
            label: label.into(),
            bounds: Rect { x, y, width, height },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        }
    }

    #[test]
    fn an_order_that_got_nowhere_in_a_black_app_says_why() {
        let says = |mode: ExecutionMode, hides: bool, lines: &[&str]| {
            let desk = Desk::new(ON_DELETE, |_| vec![]);
            *desk.hides.lock().unwrap() = hides.then(|| "My bank".into());
            give(&desk, &mut WingsuitEngine::default(), mode, "what is on this page", lines)
        };
        let answer = [r#"say "Nothing.""#, r#"done"#];
        for mode in [ExecutionMode::Guide, ExecutionMode::Drive] {
            let told = says(mode, true, &answer).spoken_replies;
            assert_eq!(told, [format!("Nothing. {BLACK_APP}")], "in the one answer that the apps show");
            assert!(!told[0].contains("My bank"), "a title can be private");
            assert_eq!(says(mode, false, &answer).spoken_replies, ["Nothing."]);
        }
        assert_eq!(says(ExecutionMode::Drive, true, &["done"]).spoken_replies, [BLACK_APP]);
        // It worked, or there is a question, and that one says it.
        let done = says(ExecutionMode::Drive, true, &["press ctrl+s", "done"]);
        assert!(done.completed && done.spoken_replies.is_empty(), "{:?}", done.spoken_replies);
        let asks = says(ExecutionMode::Drive, true, &["press enter", "done"]);
        assert!(asks.asks_in_silent_app() && asks.spoken_replies.is_empty(), "{:?}", asks.spoken_replies);
    }

    /// "Delete account" at 200, 10 to 300, 40.
    fn delete_button(_: &[Command]) -> Vec<SemanticElement> {
        vec![shown(1, "button", "Delete account", (200, 10, 100, 30))]
    }

    const ON_DELETE: (i32, i32) = (240, 20);

    #[test]
    fn a_short_click_asks_when_the_pointer_is_on_a_risky_button() {
        for (order, line) in [("click", "click 240 20"), ("double click", "double 240 20"), ("right click", "right 240 20")] {
            let desk = Desk::new(ON_DELETE, delete_button);
            let report = give(&desk, &mut WingsuitEngine::default(), ExecutionMode::Drive, order, &[]);
            assert!(report.used_instant, "{order}");
            assert_eq!(report.awaiting_confirmation, Some(command(line)), "{order}");
            assert_eq!(desk.steps(), [], "{order}");

            let beside = Desk::new((20, 20), delete_button);
            let report = give(&beside, &mut WingsuitEngine::default(), ExecutionMode::Drive, order, &[]);
            assert!(report.completed && beside.steps().len() == 1, "{order} beside it");
        }
    }

    #[test]
    fn a_button_is_held_down_where_the_pointer_really_is() {
        let away = (500, 500);
        let hold = |desk: &Arc<Desk>, engine: &mut WingsuitEngine, mode| {
            let asked = give(desk, engine, mode, "tidy up", &["hold mouse left", "done"]).awaiting_confirmation;
            // The person may move the mouse to say yes, and the button would be let go at once.
            assert!(asked.is_none() || asked == Some(command("click 240 20")), "{asked:?}");
            asked.is_some()
        };
        let onto_delete = &["move 240 20", "done"][..];
        let mut wrong = Vec::new();
        for (real, before, on_delete) in [
            (ON_DELETE, "a preview went elsewhere", true),
            (away, "a preview went there", false),
            (ON_DELETE, "a step elsewhere failed", true),
            (away, "a step there failed", false),
            (ON_DELETE, "the person moved the mouse there", true),
            (away, "the person moved the mouse away", false),
        ] {
            let desk = Desk::new(real, delete_button);
            let mut engine = WingsuitEngine::default();
            let elsewhere = &["move 500 500", "done"][..];
            let lines = if on_delete { elsewhere } else { onto_delete };
            if before.contains("preview") {
                give(&desk, &mut engine, ExecutionMode::DryRun, "tidy up", lines);
            } else {
                desk.refuses.store(before.contains("failed"), Ordering::SeqCst);
                give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", lines);
                desk.refuses.store(false, Ordering::SeqCst);
                *desk.pointer.lock().unwrap() = real;
            }
            if hold(&desk, &mut engine, ExecutionMode::Drive) != on_delete {
                wrong.push(before);
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");

        // A preview moves nothing, so there only the remembered place tells.
        let desk = Desk::new(away, delete_button);
        let mut engine = WingsuitEngine::default();
        give(&desk, &mut engine, ExecutionMode::DryRun, "tidy up", onto_delete);
        assert!(hold(&desk, &mut engine, ExecutionMode::DryRun));
        assert_eq!(desk.steps(), []);
        // The first one of all begins where the pointer is.
        assert!(hold(&Desk::new(ON_DELETE, delete_button), &mut WingsuitEngine::default(), ExecutionMode::DryRun));
    }

    /// The first Tab goes to the button "Delete account", the second to a password.
    fn after_tabs(steps: &[Command]) -> Vec<SemanticElement> {
        let tabs = steps.iter().filter(|step| **step == Command::Press { chord: "tab".into() }).count();
        let mut elements = vec![
            shown(1, "field", "Name", (10, 10, 100, 30)),
            shown(2, "button", "Delete account", (10, 50, 100, 30)),
            shown(3, "field", "Password field", (10, 90, 100, 30)),
        ];
        elements[tabs.min(2)].focused = true;
        elements[2].sensitive = true;
        elements
    }

    #[test]
    fn what_a_key_goes_to_is_looked_up_right_before_it() {
        for (lines, asks) in [
            (["press tab", "press enter", "done"], Some("press enter")),
            (["press tab", "press space", "done"], Some("press space")),
            (["press tab", "type \" \"", "done"], Some("type \" \"")),
            (["press tab", "press x", "done"], None),
        ] {
            let (_, asked) = drive(&Desk::new((0, 0), after_tabs), &lines);
            assert_eq!(asked, asks.map(command), "{lines:?}");
        }
        // Without a model nobody has looked at the screen yet.
        let desk = Desk::new((0, 0), |_| after_tabs(&commands(&["press tab"])));
        let report = give(&desk, &mut WingsuitEngine::default(), ExecutionMode::Drive, "press enter", &[]);
        assert!(report.used_instant);
        assert_eq!((report.awaiting_confirmation, desk.steps()), (Some(command("press enter")), vec![]));

        let (done, asked) =
            drive(&Desk::new((0, 0), after_tabs), &["type \"Ada\"", "press tab", "press tab", "type \"hunter2\"", "press h", "done"]);
        assert_eq!(done, commands(&["type \"Ada\"", "press tab", "press tab"]), "nothing goes into the password");
        assert_eq!(asked, None);
    }

    /// "Cancel" has the focus, and "Delete account" is next to it.
    fn cancel_or_delete(steps: &[Command]) -> Vec<SemanticElement> {
        let mut elements = delete_button(steps);
        elements.push(SemanticElement { focused: true, ..shown(2, "button", "Cancel", (10, 10, 100, 30)) });
        elements
    }

    /// The keys of a shortcut go down one after the other: Down goes on, and Enter presses what is
    /// there. Nobody can tell before what that is, and the list of a big window ends early.
    #[test]
    fn a_shortcut_that_goes_on_before_it_presses_asks() {
        for line in [
            "press down+enter", "press right+space", "press shift+end+return", "press f6+enter", "press d+enter",
            "press space+enter", "press tab+enter", "hold down+enter",
        ] {
            let desk = Desk::new((0, 0), |steps| cancel_or_delete(steps)[1..].to_vec());
            // A yes to a key that is held presses it.
            let asked = command(&line.replace("hold", "press"));
            assert_eq!(drive(&desk, &[line, "done"]), (vec![], Some(asked)), "{line}");
        }
        for line in ["press enter", "press shift+enter", "press space", "press down", "press ctrl+down", "press d"] {
            let desk = Desk::new((0, 0), cancel_or_delete);
            assert_eq!(drive(&desk, &[line, "done"]), (commands(&[line]), None), "{line} goes nowhere else");
        }
        // The yes is about the button that was there.
        let desk = Desk::new((0, 0), |steps| {
            let mut elements = cancel_or_delete(steps);
            elements[0].label = if steps.is_empty() { "Delete account" } else { "Delete all" }.into();
            elements
        });
        let mut engine = WingsuitEngine::default();
        let lines = ["press down+enter", "done"];
        let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &lines).awaiting_confirmation.unwrap();
        let theirs = VerifiedCommand { command: command("press f5"), mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        test_block_on(desk.fake.execute(theirs)).unwrap();
        let yes = engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false);
        assert_eq!(test_block_on(yes).unwrap().message, SCREEN_CHANGED);
    }

    /// The model writes several steps at once, and the app needs a moment to show each of them.
    #[test]
    fn a_step_is_checked_once_the_last_one_shows() {
        type Screen = fn(&[Command]) -> Vec<SemanticElement>;
        let after_a_click: Screen = |steps| if steps.is_empty() { vec![] } else { cancel_or_delete(steps) };
        for (screen, lines, asks) in [
            (after_tabs as Screen, &["press tab", "press enter"][..], true),
            (after_tabs, &["press tab", "type \" \""], true),
            (after_a_click, &["click 10 10", "click 240 20"], true),
            (after_a_click, &["press f10", "press down+enter"], true),
            // Nothing is typed into the password that the second Tab leads to.
            (after_tabs, &["press tab", "press tab", "type \"ada\""], false),
        ] {
            let desk = Desk::new((0, 0), screen);
            desk.slow.lock().unwrap().0 = Duration::from_millis(100);
            let (last, before) = lines.split_last().unwrap();
            let (done, asked) = drive(&desk, &[lines, &["done"]].concat());
            assert_eq!((done, asked), (commands(before), asks.then(|| command(last))), "{lines:?}");
        }
        // The same after a step that needed a yes.
        let desk = Desk::new(ON_DELETE, |steps| match steps {
            [] => delete_button(steps),
            _ => after_tabs(&commands(&["press tab"])),
        });
        desk.slow.lock().unwrap().0 = Duration::from_millis(100);
        let mut engine = WingsuitEngine::default();
        let (click, enter) = (command("click 240 20"), command("press enter"));
        let report = give(&desk, &mut engine, ExecutionMode::Drive, "click", &[]);
        assert_eq!(report.awaiting_confirmation.as_ref(), Some(&click));
        let yes = engine.confirm_pending_command(&click, ExecutionMode::Drive, desk.as_ref(), || false);
        assert!(test_block_on(yes).unwrap().ok);
        let report = give(&desk, &mut engine, ExecutionMode::Drive, "press enter", &[]);
        assert_eq!((report.awaiting_confirmation, desk.steps()), (Some(enter), vec![click]));
    }

    /// A typed order leaves Mini in front of the app that the person picked. The step brings that
    /// app forward by itself, and by then it is too late for a question.
    #[test]
    fn a_step_in_a_picked_app_is_checked_once_that_app_is_reached() {
        let run = |mode, line: &str, comes: bool| {
            let desk = Desk::new((60, 60), |_| {
                let risky = shown(1, "button", "Delete account", (10, 50, 100, 30));
                vec![SemanticElement { focused: true, ..risky }]
            });
            *desk.behind.lock().unwrap() = Some(true);
            *desk.blind.lock().unwrap() = (!comes).then_some(0);
            let report = try_to_give(&desk, &mut WingsuitEngine::default(), mode, "tidy up", &[line, "done"]);
            let asked = report.map(|report| report.awaiting_confirmation).map_err(|why| why.to_string());
            (desk.steps(), asked, desk.is_behind())
        };
        let click = "click 60 60";
        for (line, asks) in [
            ("press enter", "press enter"),
            (r#"type " ""#, r#"type " ""#),
            (click, click),
            ("hold mouse", click),
        ] {
            assert_eq!(run(ExecutionMode::Drive, line, true), (vec![], Ok(Some(command(asks))), false));
            // The step would try once more, and nobody has seen what it meets.
            assert_eq!(run(ExecutionMode::Drive, line, false), (vec![], Err("it does not come".into()), true));
            assert_eq!(run(ExecutionMode::DryRun, line, true), (vec![], Ok(None), true), "a preview moves nothing");
        }
        // To let go of the button is right wherever the app is.
        let release = "release mouse";
        assert_eq!(run(ExecutionMode::Drive, release, false), (commands(&[release]), Ok(None), true));
    }

    #[test]
    fn a_step_asks_when_the_picked_app_comes_and_does_not_tell_what_is_there() {
        for line in ["press enter", r#"type " ""#, "click 60 60", "hold mouse"] {
            let desk = Desk::new((60, 60), |_| vec![shown(1, "button", "Next", (200, 10, 100, 30))]);
            *desk.behind.lock().unwrap() = Some(true);
            desk.silent.store(true, Ordering::SeqCst);
            let mut engine = WingsuitEngine::default();
            let report = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &[line, "done"]);
            assert_eq!((desk.steps(), report.awaiting_confirmation.is_some()), (vec![], true), "{line}");
            assert!(report.steps[0].decision.reason.starts_with(crate::safety::UNSEEN), "{line} says so");
            // The person knew that nobody could look.
            let asked = report.awaiting_confirmation.unwrap();
            let yes = engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false);
            assert!(test_block_on(yes).unwrap().ok, "{line}");
        }
    }

    /// The person at the keyboard has control, and keeps the window in front as well.
    #[test]
    fn a_step_that_may_not_happen_brings_no_app_forward() {
        let desk = Desk::new((60, 60), |_| vec![]);
        *desk.behind.lock().unwrap() = Some(true);
        test_block_on(desk.set_control_owner(crate::target::ControlOwner::Physical)).unwrap();
        assert_eq!(drive(&desk, &["press enter", "click 60 60", "done"]), (vec![], None));
        assert!(desk.is_behind());
    }

    /// The click opens a page that asks for a name and a password.
    #[test]
    fn a_text_with_a_tab_goes_nowhere_near_a_password() {
        for line in [r#"type "ada\thunter2""#, r#"type #1 "ada\thunter2""#, r#"type "ada\t\n""#] {
            let desk = Desk::new((0, 0), |steps| match steps {
                [] => vec![shown(1, "field", "Search", (10, 10, 100, 30))],
                _ => after_tabs(&[]),
            });
            let (done, _) = drive(&desk, &["click 10 10", line, "done"]);
            assert_eq!(done, commands(&["click 10 10"]), "{line}");
        }
    }

    /// The driver looks a number up in the list that it gave out last. By now a new one could
    /// have another control there, and nobody has checked that one.
    #[test]
    fn a_number_stands_for_what_the_model_was_shown() {
        let lines = [
            r#"type "ada""#,
            r#"type "ada\tparis""#,
            r#"type "ada\t\n""#,
            r#"type #2 "ada\tparis""#,
            "press enter",
            "press #2",
        ];
        for line in lines {
            let desk = Desk::new((0, 0), |_| vec![shown(2, "button", "Next", (10, 50, 100, 30))]);
            let (done, _) = drive(&desk, &[line, "press #2", "done"]);
            assert_eq!(done, commands(&[line, "press #2"]));
            assert_eq!(desk.lists.load(Ordering::SeqCst), 1, "{line}");
        }
    }

    #[test]
    fn keys_that_are_held_count_with_the_next_one() {
        let nothing: fn(&[Command]) -> Vec<SemanticElement> = |_| vec![];
        for (lines, asks) in [
            (&["hold alt", "press f4", "done"][..], "press alt+f4"),
            (&["hold cmd", "press q", "done"], "press cmd+q"),
            (&["hold ctrl", "press w", "done"], "press ctrl+w"),
            (&["hold ctrl", "hold w", "done"], "press ctrl+w"),
            (&["hold Alt", "hold shift", "press F4", "done"], "press alt+shift+F4"),
            // The key that is down already repeats.
            (&["hold w", "hold ctrl", "done"], "press ctrl+w"),
            (&["hold shift", "press del", "done"], "press shift+del"),
            (&["hold ctrl", "press enter", "done"], "press ctrl+enter"),
            (&["hold ctrl", r#"type "yes\n""#, "done"], r#"type "yes\n""#),
            (&["press w+ctrl", "done"], "press w+ctrl"),
        ] {
            let desk = Desk::new((0, 0), nothing);
            let (done, asked) = drive(&desk, lines);
            // The order lets go before it asks. So the yes is for the whole shortcut.
            assert_eq!(asked, Some(command(asks)), "{lines:?}");
            let risky = &command(lines[lines.len() - 2]);
            assert!(!done.contains(risky), "{lines:?}: {done:?}");
        }
        for lines in [
            &["hold alt", "release alt", "press f4", "done"][..],
            &["hold shift", "press f4", "done"],
            &["hold ctrl", "press c", "done"],
        ] {
            let desk = Desk::new((0, 0), nothing);
            assert_eq!(drive(&desk, lines).1, None, "{lines:?}");
            assert!(desk.steps().contains(&command(lines[lines.len() - 2])), "{lines:?}");
        }
    }

    #[test]
    fn a_shell_command_in_pieces_is_refused_after_every_second_opinion() {
        let rest = r#"type "el /f /q C:\\foo""#;
        for lines in [
            &[r#"type "d""#, rest, "done"][..],
            &["press d", rest, "done"],
            // With Ctrl held down a key is a letter on Linux and on a Mac, and none on Windows.
            &["hold ctrl", "press d", "release ctrl", rest, "done"],
            &["press d", "hold ctrl", "press x", "release ctrl", rest, "done"],
            // With Shift it is up to the app whether the line ends.
            &["press d", "hold shift", "press enter", "release shift", rest, "done"],
            // With Shift the 7 is a & on Windows.
            &[r#"type "echo a""#, "hold shift", "press 7", "press d", rest, "done"],
        ] {
            let desk = Desk::new((0, 0), |_| vec![]);
            let (done, asked) = drive(&desk, lines);
            assert!(!done.contains(&command(rest)), "{lines:?}: {done:?}");
            assert_eq!(asked, None, "{lines:?}");
        }
    }

    #[test]
    fn a_step_that_failed_ends_no_line() {
        let desk = Desk::new((0, 0), |_| vec![]);
        let mut engine = WingsuitEngine::default();
        for (line, refused) in [(r#"type "d""#, false), ("press enter", true), (r#"type "el /f /q C:\\foo""#, false)] {
            desk.refuses.store(refused, Ordering::SeqCst);
            give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &[line, "done"]);
        }
        assert_eq!(desk.steps(), commands(&[r#"type "d""#]));
    }

    /// The menu "File" is open while the button is held down.
    fn file_menu(steps: &[Command]) -> Vec<SemanticElement> {
        let mut elements = vec![
            shown(1, "document", "Letter", (0, 20, 900, 900)),
            shown(2, "menuitem", "File", (0, 0, 60, 20)),
        ];
        let button = steps.iter().rev().find(|step| matches!(step, Command::HoldMouse { .. } | Command::ReleaseMouse));
        if matches!(button, Some(Command::HoldMouse { .. })) {
            elements.push(shown(3, "menuitem", "Copy", (0, 20, 100, 20)));
            elements.push(shown(4, "menuitem", "Delete", (0, 40, 100, 20)));
        }
        elements
    }

    #[test]
    fn letting_go_on_a_menu_entry_chooses_it() {
        let run = |lines: &[&str]| drive(&Desk::new((30, 10), file_menu), lines);
        // The pointer leaves the menu, and the button goes up where it went down.
        let back = ["move 30 10", "release mouse"];

        let (done, asked) = run(&["hold mouse left", "move 30 50", "release mouse", "done"]);
        assert_eq!(done, commands(&[&["hold mouse left", "move 30 50"][..], &back].concat()));
        assert_eq!(asked, Some(command("drag 30 10 30 50")), "a yes does all of it");
        // The entry shows only while the button is down, so the yes looks where the menu opens.
        let (desk, mut engine) = (Desk::new((30, 10), file_menu), WingsuitEngine::default());
        let lines = ["hold mouse left", "move 30 50", "release mouse", "done"];
        let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &lines).awaiting_confirmation.unwrap();
        let yes = engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false);
        assert!(test_block_on(yes).unwrap().ok);
        assert_eq!(desk.steps().last(), Some(&asked));

        let (done, asked) = run(&["hold mouse left", "move 30 30", "release mouse", "done"]);
        assert_eq!(done, commands(&["hold mouse left", "move 30 30", "release mouse"]), "Copy is harmless");
        assert_eq!(asked, None);

        // Nobody can tell what is in this one. The list for the model did not have it either.
        let secretive = Desk::new((30, 10), |steps| match steps {
            [] => vec![],
            _ => vec![shown(1, "menuitem", "File", (0, 0, 60, 20))],
        });
        let (done, asked) = drive(&secretive, &["hold mouse left", "move 30 50", "release mouse", "done"]);
        assert_eq!(done, commands(&[&["hold mouse left", "move 30 50"][..], &back].concat()));
        assert_eq!(asked, Some(command("drag 30 10 30 50")));

        // The same when the model forgets to let go, and nobody can look any more.
        let desk = Desk::new((30, 10), file_menu);
        *desk.blind.lock().unwrap() = Some(1);
        let (done, asked) = drive(&desk, &["hold mouse left", "move 30 50", "done"]);
        assert_eq!(done, commands(&[&["hold mouse left", "move 30 50"][..], &back].concat()));
        assert_eq!(asked, Some(command("drag 30 10 30 50")));

        // Nothing else can say what a right button does all the way.
        let (done, asked) = run(&["hold mouse right", "move 30 50", "release mouse", "done"]);
        assert_eq!(done, commands(&[&["hold mouse right", "move 30 50"][..], &back].concat()));
        assert_eq!(asked, None);
    }

    #[test]
    fn a_button_that_nobody_let_go_goes_up_where_it_went_down() {
        for (lines, then) in [
            // The end of the order, a question, and a click, for which the button has to be up.
            (&["hold mouse left", "move 30 50", "done"][..], &[][..]),
            (&["hold mouse left", "move 30 50", "press cmd+w", "done"], &[]),
            (&["hold mouse left", "move 30 50", "click 500 500", "done"], &["click 500 500"]),
            (&["hold mouse left", "move 30 50", "press #1", "done"], &["press #1"]),
        ] {
            let desk = Desk::new((30, 10), file_menu);
            let (done, _) = drive(&desk, lines);
            let expected = [&["hold mouse left", "move 30 50", "move 30 10", "release mouse"][..], then].concat();
            assert_eq!(done, commands(&expected), "{lines:?}");
            assert!(!desk.fake.was_stopped(), "{lines:?}");
        }
        // Where nothing speaks against it, the drag ends where the model wanted it to.
        let desk = Desk::new((30, 10), |_| vec![]);
        let (done, asked) = drive(&desk, &["hold mouse left", "move 30 50", "done"]);
        assert_eq!((done, asked), (commands(&["hold mouse left", "move 30 50", "release mouse"]), None));
        // The next one goes down where the pointer was.
        let desk = Desk::new((30, 10), |_| vec![]);
        let (done, _) = drive(&desk, &["hold mouse left", "move 30 50", "hold mouse right", "release mouse", "done"]);
        let back = ["hold mouse left", "move 30 50", "move 30 10", "release mouse"];
        assert_eq!(done, commands(&[&back[..], &["move 30 50", "hold mouse right", "release mouse"]].concat()));
        // Keys stay down for a click.
        let desk = Desk::new((30, 10), |_| vec![]);
        let (done, _) = drive(&desk, &["hold ctrl", "hold mouse left", "click 500 500", "done"]);
        assert_eq!(done, commands(&["hold ctrl", "hold mouse left", "release mouse", "click 500 500", "release ctrl"]));
    }

    #[test]
    fn what_nobody_could_check_asks() {
        let screen = |_: &[Command]| vec![shown(1, "button", "Next", (200, 10, 100, 30)), shown(2, "field", "Name", (200, 50, 100, 30))];
        for (line, asks) in [
            ("click 240 20", true),
            ("press #1", true),
            (r#"type #2 "ada""#, true),
            ("hold mouse left", true),
            ("press enter", true),
            (r#"type "ada""#, true),
            // What presses and types nothing is harmless anywhere.
            ("press tab", false),
            ("press ctrl+c", false),
            ("hold shift", false),
            ("move 240 20", false),
        ] {
            let desk = Desk::new(ON_DELETE, screen);
            *desk.blind.lock().unwrap() = Some(0);
            let (done, asked) = drive(&desk, &[line, "done"]);
            assert_eq!((asked.is_some(), done.contains(&command(line))), (asks, !asks), "{line}");
            // In a preview nothing happens.
            let desk = Desk::new(ON_DELETE, screen);
            *desk.blind.lock().unwrap() = Some(0);
            let report = give(&desk, &mut WingsuitEngine::default(), ExecutionMode::DryRun, "tidy up", &[line, "done"]);
            assert_eq!(report.awaiting_confirmation, None, "{line}");
        }
        // The person reads what it is about.
        let desk = Desk::new((0, 0), screen);
        *desk.blind.lock().unwrap() = Some(0);
        let report = give(&desk, &mut WingsuitEngine::default(), ExecutionMode::Drive, "tidy up", &["press #1", "done"]);
        assert_eq!(report.steps[0].decision.reason, format!("{}, so nobody can check `Next`", crate::safety::UNSEEN));
    }

    /// Russ, 28 December, about apps that do not show their buttons: "Ask every time".
    #[test]
    fn an_app_that_shows_nothing_asks_before_every_step() {
        let run = |mode, line: &str| {
            let desk = Desk::new(ON_DELETE, |_| vec![]);
            *desk.hides.lock().unwrap() = Some("Shop".into());
            let report = give(&desk, &mut WingsuitEngine::default(), mode, "tidy up", &[line, "done"]);
            let why = report.steps.first().map(|step| step.decision.reason.clone()).unwrap_or_default();
            (report.awaiting_confirmation.is_some(), desk.steps().contains(&command(line)), why)
        };
        for line in ["click 240 20", "hold mouse left", "press enter", "press space", r#"type "ada""#, "drag 240 20 500 500"] {
            let why = format!("{}, so nobody can check this step", crate::safety::SILENT);
            assert_eq!(run(ExecutionMode::Drive, line), (true, false, why), "{line}");
            assert!(!run(ExecutionMode::DryRun, line).0, "in a preview nothing happens: {line}");
        }
        for line in ["press tab", "press ctrl+c", "hold shift", "move 240 20"] {
            let (asked, done, _) = run(ExecutionMode::Drive, line);
            assert_eq!((asked, done), (false, true), "{line} presses and types nothing");
        }
        let (asked, _, why) = run(ExecutionMode::Drive, "press ctrl+w");
        assert!(asked && why.starts_with(&format!("{}, and ", crate::safety::SILENT)), "{why}");
    }

    #[test]
    fn a_yes_in_an_app_that_shows_nothing_counts_for_its_window() {
        #[derive(Clone, Copy)]
        enum Tells {
            Nothing(&'static str),
            NotNow,
            All,
        }
        use Tells::{All, NotNow, Nothing};
        let run = |line: &str, screen: fn(&[Command]) -> Vec<SemanticElement>, tells: [Tells; 2]| {
            let desk = Desk::new(ON_DELETE, screen);
            let turn = |now| {
                *desk.hides.lock().unwrap() = if let Nothing(window) = now { Some(window.into()) } else { None };
                *desk.blind.lock().unwrap() = matches!(now, NotNow).then_some(0);
            };
            turn(tells[0]);
            let mut engine = WingsuitEngine::default();
            let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &[line, "done"]).awaiting_confirmation;
            let asked = asked.unwrap_or_else(|| panic!("{line} asks"));
            turn(tells[1]);
            let yes = engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false);
            let yes = test_block_on(yes).unwrap();
            assert_eq!(yes.ok, desk.steps().contains(&asked), "{line}");
            if yes.ok { "goes out".into() } else { yes.message }
        };
        let harmless = |_: &[Command]| vec![shown(1, "button", "Next", (200, 10, 100, 30))];
        let risky = |_: &[Command]| {
            vec![SemanticElement { focused: true, ..shown(1, "button", "Delete account", (200, 10, 100, 30)) }]
        };
        for line in ["click 240 20", "press enter", r#"type "yes\n""#] {
            assert_eq!(run(line, harmless, [Nothing("Shop"), Nothing("Shop")]), "goes out", "{line}");
            assert_eq!(run(line, harmless, [Nothing("(1) Shop"), Nothing("(2) Shop")]), "goes out", "{line}: a new message");
            assert_eq!(run(line, harmless, [Nothing("Shop"), Nothing("Bank")]), SCREEN_CHANGED, "{line}");
            assert_eq!(run(line, harmless, [Nothing("Shop"), NotNow]), SCREEN_UNSEEN, "{line}");
            // By then it tells, as an app does that has only just started.
            assert_eq!(run(line, harmless, [Nothing("Letters"), All]), "goes out", "{line}");
            assert_eq!(run(line, risky, [Nothing("Letters"), All]), SCREEN_CHANGED, "{line}");
            assert_eq!(run(line, harmless, [Nothing("Shop"), All]), SCREEN_CHANGED, "{line}");
            // It was about a button that nobody can find now.
            assert_eq!(run(line, risky, [All, Nothing("Letters")]), SCREEN_CHANGED, "{line}");
            assert_eq!(run(line, harmless, [NotNow, Nothing("Letters")]), "goes out", "{line}: the person knew");
        }
        // It closes the window whatever is in it, so only the same one counts.
        assert_eq!(run("press ctrl+w", harmless, [Nothing("Shop"), Nothing("Shop")]), "goes out");
        assert_eq!(run("press ctrl+w", harmless, [Nothing("Shop"), Nothing("Bank")]), SCREEN_CHANGED);
        // Nobody said then that the buttons do not show.
        assert_eq!(run("press ctrl+w", harmless, [All, All]), "goes out");
        assert_eq!(run("press ctrl+w", harmless, [All, Nothing("Letters")]), SCREEN_CHANGED);
    }

    /// The text begins in one window, and the keys after the Tab in it can go to another.
    #[test]
    fn a_yes_counts_for_the_window_of_the_keys_too() {
        let run = |window: Option<&str>, keys: [&'static str; 2]| {
            let desk = Desk::new((0, 0), |_| vec![shown(1, "textfield", "Name", (200, 10, 100, 30))]);
            *desk.hides.lock().unwrap() = window.map(Into::into);
            *desk.keys_hide.lock().unwrap() = Some(keys[0]);
            let mut engine = WingsuitEngine::default();
            let lines = [r#"type #1 "ada\tparis""#, "done"];
            let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &lines).awaiting_confirmation.expect("it asks");
            *desk.keys_hide.lock().unwrap() = Some(keys[1]);
            let yes = engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false);
            let yes = test_block_on(yes).unwrap();
            if yes.ok { "goes out".into() } else { yes.message }
        };
        for window in [None, Some("Shop")] {
            assert_eq!(run(window, ["Bank", "Bank"]), "goes out", "{window:?}");
            assert_eq!(run(window, ["Bank", "Prod"]), SCREEN_CHANGED, "{window:?}");
            assert_eq!(run(window, ["Bank", ""]), SCREEN_UNSEEN, "{window:?}");
        }
    }

    #[test]
    fn a_yes_counts_for_what_was_asked() {
        // While the question waits the person does something, and the screen follows.
        fn risky(label: &str) -> Vec<SemanticElement> {
            vec![SemanticElement { focused: true, ..shown(1, "button", label, (200, 10, 100, 30)) }]
        }
        type Screen = fn(&[Command]) -> Vec<SemanticElement>;
        let stays: Screen = |_| risky("Delete account");
        let another: Screen = |steps| risky(if steps.is_empty() { "Delete account" } else { "Delete all" });
        let gone: Screen = |steps| if steps.is_empty() { risky("Delete account") } else { vec![] };
        let run = |line: &str, screen: Screen, blind: [Option<usize>; 2]| {
            let desk = Desk::new(ON_DELETE, screen);
            *desk.blind.lock().unwrap() = blind[0];
            let mut engine = WingsuitEngine::default();
            let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &[line, "done"]).awaiting_confirmation;
            let asked = asked.unwrap_or_else(|| panic!("{line} asks"));
            let theirs = VerifiedCommand { command: command("press f5"), mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
            test_block_on(desk.fake.execute(theirs)).unwrap();
            *desk.blind.lock().unwrap() = blind[1];
            let mut yes = || test_block_on(engine.confirm_pending_command(&asked, ExecutionMode::Drive, desk.as_ref(), || false)).unwrap();
            let first = yes();
            // It counts once.
            assert_eq!(yes().message, SCREEN_CHANGED, "{line}");
            assert_eq!(first.ok, desk.steps().contains(&asked), "{line}");
            (first.ok, first.message)
        };
        let [sees, blind] = [None, Some(0)];
        let not = |why: &str| (false, why.to_string());
        for line in ["click 240 20", "press #1", "hold mouse left", "press enter", r#"type "yes\n""#, "press tab+enter"] {
            assert!(run(line, stays, [sees, sees]).0, "{line}");
            assert_eq!(run(line, another, [sees, sees]), not(SCREEN_CHANGED), "{line}");
            assert_eq!(run(line, gone, [sees, sees]), not(SCREEN_CHANGED), "{line}");
            assert_eq!(run(line, another, [sees, blind]), not(SCREEN_UNSEEN), "{line}");
            // The person knew that nobody could look. Whoever can by then does, and only a question
            // that names a control tells which one it has to be.
            assert!(run(line, another, [blind, blind]).0, "{line}");
            assert_eq!(run(line, stays, [blind, sees]).0, line == "press #1", "{line}");
            assert_eq!(run(line, gone, [blind, sees]), not(SCREEN_CHANGED), "{line}");
            assert_eq!(run(line, another, [blind, sees]), not(SCREEN_CHANGED), "{line}");
        }
        // It asked for no other reason, and by then it is harmless or not.
        fn next(_: &[Command]) -> Vec<SemanticElement> {
            vec![shown(1, "button", "Next", (200, 10, 100, 30))]
        }
        let turns: Screen = |steps| if steps.is_empty() { next(steps) } else { risky("Delete all") };
        for line in ["click 240 20", "press enter"] {
            assert!(run(line, next, [blind, sees]).0, "{line}");
            assert_eq!(run(line, turns, [blind, sees]), not(SCREEN_CHANGED), "{line}");
        }
        // Windows tells that the menu bar has the keyboard, and then which entry is marked.
        fn marked(entry: &str) -> Vec<SemanticElement> {
            let marked = |el| SemanticElement { focused: true, ..el };
            vec![marked(shown(1, "menuitem", "File", (0, 0, 60, 20))), marked(shown(2, "menuitem", entry, (0, 40, 100, 20)))]
        }
        let goes_on: Screen = |steps| marked(if steps.is_empty() { "Delete" } else { "Delete all" });
        assert!(run("press enter", |_| marked("Delete"), [sees, sees]).0);
        assert_eq!(run("press enter", goes_on, [sees, sees]), not(SCREEN_CHANGED));
        assert_eq!(run("press enter", goes_on, [blind, sees]), not(SCREEN_CHANGED));
        // What closes a window asks whatever is in it. So nothing shows by then whether it still is
        // the same one.
        for line in ["press ctrl+w", "press ctrl+enter", "press down+enter"] {
            assert!(run(line, next, [sees, sees]).0, "{line}");
            assert!(run(line, next, [blind, blind]).0, "{line}");
            assert_eq!(run(line, next, [blind, sees]), not(SCREEN_CHANGED), "{line}");
            assert_eq!(run(line, next, [sees, blind]), not(SCREEN_UNSEEN), "{line}");
            let desk = Desk::new(ON_DELETE, next);
            *desk.blind.lock().unwrap() = blind;
            let report = give(&desk, &mut WingsuitEngine::default(), ExecutionMode::Drive, "tidy up", &[line, "done"]);
            assert!(report.steps[0].decision.reason.starts_with(crate::safety::UNSEEN), "{line} says so");
        }
        // Another question, or none.
        let mut engine = WingsuitEngine::default();
        let desk = Desk::new(ON_DELETE, delete_button);
        let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &["click 240 20", "done"]).awaiting_confirmation;
        let mut yes = |line: &str| {
            test_block_on(engine.confirm_pending_command(&command(line), ExecutionMode::Drive, desk.as_ref(), || false)).unwrap()
        };
        assert_eq!((asked, yes("click 250 20").ok, yes("click 240 20").ok), (Some(command("click 240 20")), false, false));
        assert_eq!(desk.steps(), []);
    }

    /// The app takes its time to tell what is there, and the person says stop before it has.
    #[test]
    fn a_stop_while_a_yes_looks_once_more_holds() {
        for (line, behind) in [("click 240 20", None), ("press enter", None), ("click 240 20", Some(false))] {
            let desk = Desk::new(ON_DELETE, |_| {
                vec![SemanticElement { focused: true, ..shown(1, "button", "Delete account", (200, 10, 100, 30)) }]
            });
            *desk.behind.lock().unwrap() = behind;
            let mut engine = WingsuitEngine::default();
            let asked = give(&desk, &mut engine, ExecutionMode::Drive, "tidy up", &[line, "done"]).awaiting_confirmation;
            let looks = desk.looks.load(Ordering::SeqCst);
            let stopped = || desk.looks.load(Ordering::SeqCst) > looks;
            let yes = engine.confirm_pending_command(asked.as_ref().unwrap(), ExecutionMode::Drive, desk.as_ref(), stopped);
            let answer = test_block_on(yes).unwrap();
            assert_eq!((answer.message.as_str(), answer.ok, desk.steps()), ("Stopped.", false, vec![]), "{line}");
        }
        // Once they said it, nobody looks any more, and that brings no app forward.
        for mode in [ExecutionMode::Drive, ExecutionMode::DryRun] {
            let desk = Desk::new(ON_DELETE, delete_button);
            let mut engine = WingsuitEngine::default();
            let click = give(&desk, &mut engine, mode, "tidy up", &["click 240 20", "done"]).awaiting_confirmation.unwrap();
            *desk.behind.lock().unwrap() = Some(true);
            let answer = test_block_on(engine.confirm_pending_command(&click, mode, desk.as_ref(), || true)).unwrap();
            assert_eq!((answer.message.as_str(), answer.ok, desk.is_behind()), ("Stopped.", false, true), "{mode:?}");
        }
    }

    /// After the first step other things are where "Reply" and "Name" were.
    fn after_a_step(steps: &[Command]) -> Vec<SemanticElement> {
        let mut elements = vec![shown(1, "button", "Reply", (200, 10, 100, 30)), shown(2, "field", "Name", (200, 50, 100, 30))];
        if !steps.is_empty() {
            elements[0].label = "Delete account".into();
            elements[1].sensitive = true;
        }
        elements
    }

    #[test]
    fn what_a_click_meets_is_looked_up_right_before_it() {
        for (line, asks) in [
            ("click 240 20", Some("click 240 20")),
            ("press #1", Some("press #1")),
            ("drag 240 20 250 25", Some("drag 240 20 250 25")),
            // A password field by now.
            ("click 240 60", None),
            ("focus #2", None),
            (r#"type #2 "Ada""#, None),
        ] {
            let (done, asked) = drive(&Desk::new((0, 0), after_a_step), &["press tab", line, "done"]);
            assert_eq!((done, asked), (commands(&["press tab"]), asks.map(command)), "{line}");
        }
        let (done, asked) = drive(&Desk::new((0, 0), after_a_step), &["click 240 20", "done"]);
        assert_eq!((done, asked), (commands(&["click 240 20"]), None), "Reply is still there");

        // The button goes down where the pointer is.
        let (done, asked) = drive(&Desk::new((240, 20), after_a_step), &["press tab", "hold mouse left", "done"]);
        assert_eq!((done, asked), (commands(&["press tab"]), Some(command("click 240 20"))));

        // A drag opens the menu where it begins and chooses the entry where it ends.
        for line in ["drag 30 10 500 500", "drag 500 500 30 50"] {
            let desk = Desk::new((0, 0), |steps| match steps {
                [] => vec![],
                _ => vec![shown(1, "menuitem", "File", (0, 0, 60, 20)), shown(2, "menuitem", "Delete", (0, 40, 100, 20))],
            });
            let (done, asked) = drive(&desk, &["press tab", line, "done"]);
            assert_eq!((done, asked), (commands(&["press tab"]), Some(command(line))), "{line}");
        }
    }

    /// The stop is on its way to the same button, and only the desk knows what is down by then.
    #[test]
    fn after_a_stop_the_desk_lets_go() {
        for (hold, held) in [("hold mouse left", true), ("hold shift", true), ("click 10 10", false)] {
            let fixture = Arc::new(StoppedAt {
                moment: "step",
                stop: Arc::default(),
                screen: FakeTarget::new("stopped", TargetKind::LocalDesktop),
                lines: vec![hold],
            });
            let (scope, ctx) = (CaptureScope::WholeDisplay { display_index: 0 }, InstantContext::default());
            let mut engine = WingsuitEngine::default();
            let run = engine.run_utterance_streaming(
                "sort the inbox",
                ExecutionMode::Drive,
                &scope,
                &ctx,
                fixture.clone(),
                fixture.as_ref(),
                fixture.as_ref(),
                None,
                Some(Arc::clone(&fixture.stop)),
                |_| {},
            );
            test_block_on(run).unwrap();
            let done: Vec<_> = fixture.screen.executed_commands().into_iter().map(|step| step.command).collect();
            assert_eq!(done, [command(hold)], "{hold}");
            assert_eq!(fixture.screen.was_stopped(), held, "{hold}");
        }
    }
}
