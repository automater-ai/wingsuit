// SPDX-License-Identifier: Apache-2.0
//! Unified [`WingsuitTarget`] trait spanning:
//! - [`TargetKind::LocalDesktop`] (Windows / macOS / Linux host or Private single app)
//! - [`TargetKind::AiFleet`] (Boss Mode: Claude, Codex, GrokBots, CLI sessions, PTY Agent State Dots)
//! - [`TargetKind::CloudComputer`] (Automater hosted/self-hosted Linux guests & joined machines)
//! - [`TargetKind::AutomaterSurface`] (Future real-time interactive `/surfaces/desktops` & `/surfaces/panels`)

use automater_std::err::{self as anyhow, Result};
use crate::BoxFuture;
use automater_json::{JsonDeserialize, JsonSerialize};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};

use crate::grammar::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum TargetKind {
    LocalDesktop,
    AiFleet,
    CloudComputer,
    AutomaterSurface,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum ExecutionMode {
    /// Plans and shows targets, never posts OS/AI/Cloud/Surface mutations.
    #[default]
    DryRun,
    /// Acts through the target's own channels. The local desktop has them on Windows, with
    /// `NativePlatformDriver::for_background`. Without them it moves the real mouse and
    /// types on the real keyboard, like `Drive`.
    Background,
    /// Real mouse/keyboard or direct actuation; human input immediately interrupts.
    Drive,
    /// Explains, points, and draws annotations only; hard-refuses every mutating verb.
    Guide,
}

impl ExecutionMode {
    pub fn allows_mutation(self) -> bool {
        matches!(self, Self::Background | Self::Drive)
    }
}

/// Human-over-agent takeover precedence: `Physical > RemoteHuman > Agent > None`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum ControlOwner {
    #[default]
    None,
    Agent,
    RemoteHuman,
    Physical,
}

impl ControlOwner {
    pub fn blocks_agent(self) -> bool {
        matches!(self, Self::RemoteHuman | Self::Physical)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct TargetCapabilities {
    pub screen_stream: bool,
    pub accessibility_tree: bool,
    pub background_act: bool,
    pub drive_act: bool,
    pub draw_overlay: bool,
    pub vault_secret_typing: bool,
    pub semantic_dom: bool,
    pub boss_ai_fleet: bool,
    pub surface_panels: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "scope", rename_all = "kebab-case")]
pub enum CaptureScope {
    WholeDisplay { display_index: u32 },
    /// The same as if this very program had no window there: what a click can reach.
    OtherApps { display_index: u32 },
    PrivateApp { pid: u32, start_time_ns: u64, app_name: String },
    CloudGuest { computer_id: String },
    SurfaceSpace { space_id: String },
    AiFleetOnly,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn center(self) -> (i32, i32) {
        (
            self.x.saturating_add((self.width / 2) as i32),
            self.y.saturating_add((self.height / 2) as i32),
        )
    }

    pub fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x
            && py >= self.y
            && px < self.x.saturating_add(self.width as i32)
            && py < self.y.saturating_add(self.height as i32)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, JsonSerialize, JsonDeserialize)]
pub struct ObservationId {
    pub id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct FrameEnvelope {
    pub seq: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub captured_ms: u64,
    pub changed_rect: Option<Rect>,
    pub jpeg_bytes: Vec<u8>,
    pub password_blackout_applied: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SemanticElement {
    pub ref_id: u32,
    pub role: String,
    pub label: String,
    pub bounds: Rect,
    pub enabled: bool,
    pub focused: bool,
    pub sensitive: bool,
    pub value_preview: Option<String>,
}

#[derive(Clone, Debug, Default, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SemanticTree {
    pub observation: Option<ObservationId>,
    pub target_app: Option<String>,
    pub unchanged: bool,
    /// The app in front tells nobody where it shows passwords, so all of it is black in the picture.
    #[json(default)]
    pub app_is_black: bool,
    pub elements: Vec<SemanticElement>,
}

impl SemanticTree {
    pub fn find_ref(&self, ref_id: u32) -> Option<&SemanticElement> {
        self.elements.iter().find(|el| el.ref_id == ref_id)
    }

    /// The smallest element at this place: what a click there is meant for. A window only counts
    /// where nothing in it is known.
    pub fn element_at(&self, x: i32, y: i32) -> Option<&SemanticElement> {
        let there = self.elements.iter().filter(|el| el.bounds.contains(x, y));
        there.min_by_key(|el| (el.role == "window", u64::from(el.bounds.width) * u64::from(el.bounds.height)))
    }

    pub fn find_by_role_and_label(&self, role: &str, label: &str) -> Vec<&SemanticElement> {
        let role_l = role.to_ascii_lowercase();
        let label_l = label.to_ascii_lowercase();
        self.elements
            .iter()
            .filter(|el| {
                el.enabled
                    && !el.sensitive
                    && el.role.to_ascii_lowercase() == role_l
                    && el.label.to_ascii_lowercase() == label_l
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum VerificationState {
    Verified,
    Unverified,
    DryRunSimulated,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ActionVerification {
    pub state: VerificationState,
    pub reason: String,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
    pub verification: ActionVerification,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct VerifiedCommand {
    pub command: Command,
    pub mode: ExecutionMode,
    pub observation_id: Option<ObservationId>,
    pub ax_only: bool,
}

pub trait WingsuitTarget: Send + Sync {
    fn target_id(&self) -> &str;
    fn target_kind(&self) -> TargetKind;
    fn capabilities(&self) -> TargetCapabilities;
    /// Native desktop targets supply their live cursor for unqualified instant
    /// clicks and scrolls. Other targets keep their own supplied coordinates.
    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        Ok(None)
    }

    fn capture_latest_frame<'a>(
        &'a self,
        scope: &'a CaptureScope,
    ) -> BoxFuture<'a, Result<Option<FrameEnvelope>>>;
    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>>;
    /// What is at these places and what has the focus, right now. Without a place a key is about to
    /// go out, and a Tab can take that to any other control in front: then all of them. The numbers
    /// that `query_semantic_tree` gave out stay valid, and the ones in here are not for use.
    /// `target_app` names the window that a step there meets, and its `safety::DEFAULT_BUTTON` comes
    /// once more under that role. An error: nobody can tell, and then the person is asked.
    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        let _ = places;
        self.query_semantic_tree()
    }
    /// Makes sure that a step reaches these places, or with none given the keyboard, in the app
    /// that the person picked, and tells what it meets there. Without a picked app that is only for
    /// a key while this program has the keyboard itself: then the app behind it comes forward.
    /// `None`: nothing had to. An error inside: it does not tell, and by the next look something else
    /// can lie there again. An error: the step would go to another app.
    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        let _ = places;
        Box::pin(async { Ok(None) })
    }
    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>>;
    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>>;
    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner>;
    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>>;
}

/// Deterministic offline fake target for CI tests, safety gates, and speed benchmarks.
pub struct FakeTarget {
    id: String,
    kind: TargetKind,
    caps: TargetCapabilities,
    tree: Mutex<SemanticTree>,
    executed: Mutex<Vec<VerifiedCommand>>,
    owner: Mutex<ControlOwner>,
    stopped: AtomicBool,
    reached: AtomicBool,
    seq: AtomicU64,
}

impl FakeTarget {
    pub fn new(id: impl Into<String>, kind: TargetKind) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            kind,
            caps: TargetCapabilities {
                screen_stream: kind != TargetKind::AiFleet,
                accessibility_tree: true,
                background_act: true,
                drive_act: kind == TargetKind::LocalDesktop || kind == TargetKind::CloudComputer,
                draw_overlay: true,
                vault_secret_typing: kind == TargetKind::CloudComputer,
                semantic_dom: kind == TargetKind::AutomaterSurface,
                boss_ai_fleet: kind == TargetKind::AiFleet,
                surface_panels: kind == TargetKind::AutomaterSurface,
            },
            tree: Mutex::new(SemanticTree::default()),
            executed: Mutex::new(Vec::new()),
            owner: Mutex::new(ControlOwner::None),
            stopped: AtomicBool::new(false),
            reached: AtomicBool::new(false),
            seq: AtomicU64::new(1),
        })
    }

    pub fn set_tree(&self, tree: SemanticTree) {
        if let Ok(mut guard) = self.tree.lock() {
            *guard = tree;
        }
    }

    pub fn executed_commands(&self) -> Vec<VerifiedCommand> {
        self.executed.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn was_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub fn was_reached(&self) -> bool {
        self.reached.load(Ordering::SeqCst)
    }
}

impl WingsuitTarget for FakeTarget {
    fn target_id(&self) -> &str {
        &self.id
    }

    fn target_kind(&self) -> TargetKind {
        self.kind
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.caps.clone()
    }

    fn capture_latest_frame<'a>(
        &'a self,
        _scope: &'a CaptureScope,
    ) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        Box::pin(async move {
            if !self.caps.screen_stream {
                return Ok(None);
            }
            let seq = self.seq.fetch_add(1, Ordering::Relaxed) as u32;
            Ok(Some(FrameEnvelope {
                seq,
                width: 1280,
                height: 720,
                scale: 1.0,
                captured_ms: seq as u64 * 16,
                changed_rect: None,
                jpeg_bytes: vec![0xFF, 0xD8, 0xFF, 0xD9],
                password_blackout_applied: true,
            }))
        })
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            let guard = self
                .tree
                .lock()
                .map_err(|_| anyhow::anyhow!("fake target tree lock poisoned"))?;
            Ok(guard.clone())
        })
    }

    fn reach<'a>(&'a self, _: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        self.reached.store(true, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }

    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            // Double-defense invariant: even a target refuses mutating commands in Guide mode.
            if cmd.mode == ExecutionMode::Guide && cmd.command.is_mutating() {
                return Ok(ActionResult {
                    ok: false,
                    message: "guide mode refuses mutating commands".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "guide_mode_refused".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if cmd.mode == ExecutionMode::DryRun {
                return Ok(ActionResult {
                    ok: true,
                    message: "dry-run simulated".into(),
                    verification: ActionVerification {
                        state: VerificationState::DryRunSimulated,
                        reason: "dry_run".into(),
                    },
                    elapsed_ms: 1,
                });
            }
            let owner = *self
                .owner
                .lock()
                .map_err(|_| anyhow::anyhow!("owner lock poisoned"))?;
            if owner.blocks_agent() && cmd.mode == ExecutionMode::Drive {
                return Ok(ActionResult {
                    ok: false,
                    message: "human holds control".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "human_takeover".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if let Ok(mut exec) = self.executed.lock() {
                exec.push(cmd);
            }
            Ok(ActionResult {
                ok: true,
                message: "ok".into(),
                verification: ActionVerification {
                    state: VerificationState::Verified,
                    reason: "fake_target_verified".into(),
                },
                elapsed_ms: 1,
            })
        })
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Ok(mut guard) = self.owner.lock() {
                *guard = owner;
            }
            Ok(())
        })
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        Box::pin(async move { self.owner.lock().map(|g| *g).unwrap_or(ControlOwner::None) })
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}
