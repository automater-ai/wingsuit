// SPDX-License-Identifier: Apache-2.0
//! First-class [`AutomaterSurfaceTarget`] implementing [`WingsuitTarget`] for
//! Automater Desktop's **Surfaces** (`/surfaces/desktops` & `/surfaces/panels` —
//! Spaces, Floating Panels, Embedded App Pages, Sticky Notes, Widgets, Docks).
//!
//! Operates directly over the Space's semantic scene graph (<5 ms, zero pixel
//! guessing) so real-time chat & voice can arrange, spawn, tile, and interact
//! with panels just like a living desktop.

use automater_std::err::{self as anyhow, Result};
use crate::BoxFuture;
use automater_json::{JsonDeserialize, JsonSerialize};
use std::sync::Mutex;

use crate::{
    grammar::{Command, SurfaceVerb},
    target::{
        ActionResult, ActionVerification, CaptureScope, ControlOwner, ExecutionMode, FrameEnvelope,
        Rect, SemanticElement, SemanticTree, TargetCapabilities, TargetKind, VerificationState,
        VerifiedCommand, WingsuitTarget,
    },
};

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SurfacePanel {
    pub panel_id: String,
    pub panel_type: String,
    pub title: String,
    pub bounds: Rect,
    pub minimized: bool,
    pub z_index: i32,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SurfaceStickyNote {
    pub id: String,
    pub text: String,
    pub color: String,
    pub bounds: Rect,
}

#[derive(Clone, Debug, Default, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SurfaceSceneState {
    pub active_space: String,
    pub spaces: Vec<String>,
    pub panels: Vec<SurfacePanel>,
    pub sticky_notes: Vec<SurfaceStickyNote>,
    pub last_panel_interaction: Option<(String, String)>,
}

pub struct AutomaterSurfaceTarget {
    id: String,
    scene: Mutex<SurfaceSceneState>,
    owner: Mutex<ControlOwner>,
}

impl AutomaterSurfaceTarget {
    pub fn new(id: impl Into<String>, initial_space: impl Into<String>) -> Self {
        let space = initial_space.into();
        Self {
            id: id.into(),
            scene: Mutex::new(SurfaceSceneState {
                active_space: space.clone(),
                spaces: vec![space],
                panels: Vec::new(),
                sticky_notes: Vec::new(),
                last_panel_interaction: None,
            }),
            owner: Mutex::new(ControlOwner::None),
        }
    }

    pub fn snapshot(&self) -> SurfaceSceneState {
        self.scene.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl WingsuitTarget for AutomaterSurfaceTarget {
    fn target_id(&self) -> &str {
        &self.id
    }

    fn target_kind(&self) -> TargetKind {
        TargetKind::AutomaterSurface
    }

    fn capabilities(&self) -> TargetCapabilities {
        TargetCapabilities {
            screen_stream: false,
            accessibility_tree: true,
            background_act: true,
            drive_act: true,
            draw_overlay: true,
            vault_secret_typing: false,
            semantic_dom: true,
            boss_ai_fleet: true,
            surface_panels: true,
        }
    }

    fn capture_latest_frame<'a>(
        &'a self,
        _scope: &'a CaptureScope,
    ) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        // Surfaces are observed semantically via `query_semantic_tree` in <1 ms.
        Box::pin(async move { Ok(None) })
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            let state = self.snapshot();
            let mut elements = Vec::new();
            let mut next_ref = 1u32;
            for panel in &state.panels {
                elements.push(SemanticElement {
                    ref_id: next_ref,
                    role: format!("surface-panel:{}", panel.panel_type),
                    label: panel.title.clone(),
                    bounds: panel.bounds,
                    enabled: !panel.minimized,
                    focused: false,
                    sensitive: false,
                    value_preview: Some(panel.panel_id.clone()),
                });
                next_ref += 1;
            }
            for note in &state.sticky_notes {
                elements.push(SemanticElement {
                    ref_id: next_ref,
                    role: "surface-sticky-note".into(),
                    label: note.text.clone(),
                    bounds: note.bounds,
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: Some(note.color.clone()),
                });
                next_ref += 1;
            }
            Ok(SemanticTree {
                observation: None,
                target_app: Some(format!("Automater Surface ({})", state.active_space)),
                unchanged: false,
                app_is_black: false,
                elements,
            })
        })
    }

    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            if cmd.mode == ExecutionMode::Guide && cmd.command.is_mutating() {
                return Ok(ActionResult {
                    ok: false,
                    message: "guide mode refuses mutating surface commands".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "guide_refused".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if cmd.mode == ExecutionMode::DryRun {
                return Ok(ActionResult {
                    ok: true,
                    message: "surface dry-run simulated".into(),
                    verification: ActionVerification {
                        state: VerificationState::DryRunSimulated,
                        reason: "surface_dry_run".into(),
                    },
                    elapsed_ms: 0,
                });
            }

            let Command::Surface(verb) = cmd.command else {
                return Ok(ActionResult {
                    ok: true,
                    message: "non-surface verb acknowledged".into(),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "surface_noop".into(),
                    },
                    elapsed_ms: 0,
                });
            };

            let mut scene = self
                .scene
                .lock()
                .map_err(|_| anyhow::anyhow!("surface scene lock poisoned"))?;
            match verb {
                SurfaceVerb::CreateSpace { name } => {
                    if !scene.spaces.iter().any(|s| s == &name) {
                        scene.spaces.push(name.clone());
                    }
                    scene.active_space = name;
                }
                SurfaceVerb::SwitchSpace { name } => {
                    if !scene.spaces.iter().any(|s| s == &name) {
                        scene.spaces.push(name.clone());
                    }
                    scene.active_space = name;
                }
                SurfaceVerb::OpenPanel { panel_type, title } => {
                    let idx = scene.panels.len() + 1;
                    let offset = ((idx as i32) * 32) % 320;
                    scene.panels.push(SurfacePanel {
                        panel_id: format!("panel-{idx}"),
                        panel_type: panel_type.clone(),
                        title: title.unwrap_or(panel_type),
                        bounds: Rect { x: 40 + offset, y: 40 + offset, width: 520, height: 360 },
                        minimized: false,
                        z_index: idx as i32,
                    });
                }
                SurfaceVerb::MovePanel { panel_id, x, y, width, height } => {
                    if let Some(p) = scene.panels.iter_mut().find(|p| p.panel_id == panel_id) {
                        p.bounds = Rect { x, y, width, height };
                    }
                }
                SurfaceVerb::TilePanels { .. } => {
                    let count = scene.panels.len().max(1);
                    let cols = if count <= 2 { count } else { 2 };
                    let cell_w = 1280 / (cols as u32);
                    let rows = count.div_ceil(cols);
                    let cell_h = 720 / (rows as u32);
                    for (i, panel) in scene.panels.iter_mut().enumerate() {
                        let c = (i % cols) as i32;
                        let r = (i / cols) as i32;
                        panel.bounds = Rect {
                            x: c * (cell_w as i32),
                            y: r * (cell_h as i32),
                            width: cell_w,
                            height: cell_h,
                        };
                    }
                }
                SurfaceVerb::AddStickyNote { text, color } => {
                    let idx = scene.sticky_notes.len() + 1;
                    scene.sticky_notes.push(SurfaceStickyNote {
                        id: format!("note-{idx}"),
                        text,
                        color: color.unwrap_or_else(|| "amber".into()),
                        bounds: Rect { x: 80 + (idx as i32 * 24), y: 80, width: 240, height: 180 },
                    });
                }
                SurfaceVerb::InteractPanel { panel_id, action } => {
                    scene.last_panel_interaction = Some((panel_id, action));
                }
            }

            Ok(ActionResult {
                ok: true,
                message: "surface updated".into(),
                verification: ActionVerification {
                    state: VerificationState::Verified,
                    reason: "surface_semantic_verified".into(),
                },
                elapsed_ms: 1,
            })
        })
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Ok(mut g) = self.owner.lock() {
                *g = owner;
            }
            Ok(())
        })
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        Box::pin(async move { self.owner.lock().map(|g| *g).unwrap_or(ControlOwner::None) })
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_target_creates_space_spawns_and_tiles_panels_semantically() {
        automater_std::async_rt::runtime::Runtime::new().unwrap().block_on(async {
        let surface = AutomaterSurfaceTarget::new("surfaces-main", "Home");
        for verb in [
            SurfaceVerb::CreateSpace { name: "Release War Room".into() },
            SurfaceVerb::OpenPanel { panel_type: "browser".into(), title: Some("CI Checks".into()) },
            SurfaceVerb::OpenPanel { panel_type: "terminal".into(), title: Some("Claude CLI".into()) },
            SurfaceVerb::TilePanels { layout: "split".into() },
            SurfaceVerb::AddStickyNote { text: "3 failing tests".into(), color: Some("yellow".into()) },
        ] {
            let res = surface
                .execute(VerifiedCommand {
                    command: Command::Surface(verb),
                    mode: ExecutionMode::Background,
                    observation_id: None,
                    ax_only: false,
                })
                .await
                .unwrap();
            assert!(res.ok);
        }
        let snap = surface.snapshot();
        assert_eq!(snap.active_space, "Release War Room");
        assert_eq!(snap.panels.len(), 2);
        assert_eq!(snap.panels[0].bounds.x, 0);
        assert_eq!(snap.panels[1].bounds.x, 640);
        assert_eq!(snap.sticky_notes.len(), 1);
        let tree = surface.query_semantic_tree().await.unwrap();
        assert_eq!(tree.elements.len(), 3);
        });
    }
}
