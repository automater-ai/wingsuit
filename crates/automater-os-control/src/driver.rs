// SPDX-License-Identifier: Apache-2.0
//! [`PlatformDriver`] trait and [`LocalDesktopTarget`] implementation of
//! [`automater_wingsuit_core::WingsuitTarget`].

use automater_std::err::{self as anyhow, Result};
use automater_wingsuit_core::BoxFuture;
use automater_wingsuit_core::{
    ActionResult, ActionVerification, CaptureScope, ControlOwner, ExecutionMode, FrameEnvelope,
    Rect, SemanticElement, SemanticTree, TargetCapabilities, TargetKind, VerificationState, VerifiedCommand,
    WingsuitTarget,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use crate::privacy::{blackout_rgba_rects, FrameGuard, ProcessIdentity};

/// Maximum output frame width sent to vision planners (960px balances crisp text vs low upload latency).
pub const MAX_PLANNER_FRAME_WIDTH: u32 = 960;
/// Told instead of a picture when nobody can tell whether it shows a password.
pub const PICTURE_HELD: &str = "Control cannot tell if a password shows here, so it took no picture.";
const HOT_FRAME_TTL: Duration = Duration::from_millis(450);

/// Downscales an RGBA buffer proportionally when wider than `MAX_PLANNER_FRAME_WIDTH`
/// and encodes it to JPEG bytes (`0xFF 0xD8 ...`) after password blackout.
pub fn encode_rgba_to_jpeg(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<(Vec<u8>, u32, u32, f32)> {
    if width == 0 || height == 0 {
        anyhow::bail!("cannot encode empty frame ({width}x{height})");
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected {
        anyhow::bail!(
            "rgba buffer too short: got {} bytes, expected at least {}",
            rgba.len(),
            expected
        );
    }

    let (out_w, out_h, scale, pixels): (u32, u32, f32, std::borrow::Cow<'_, [u8]>) =
        if width > MAX_PLANNER_FRAME_WIDTH {
            let ratio = MAX_PLANNER_FRAME_WIDTH as f32 / width as f32;
            let dst_w = MAX_PLANNER_FRAME_WIDTH.max(1);
            let dst_h = ((height as f32 * ratio).round() as u32).max(1);
            let mut scaled = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
            for dy in 0..dst_h {
                let sy = ((dy as u64 * height as u64) / dst_h as u64).min(height as u64 - 1) as usize;
                for dx in 0..dst_w {
                    let sx = ((dx as u64 * width as u64) / dst_w as u64).min(width as u64 - 1) as usize;
                    let src_off = (sy * width as usize + sx) * 4;
                    let dst_off = (dy as usize * dst_w as usize + dx as usize) * 4;
                    scaled[dst_off..dst_off + 4].copy_from_slice(&rgba[src_off..src_off + 4]);
                }
            }
            (dst_w, dst_h, width as f32 / dst_w as f32, std::borrow::Cow::Owned(scaled))
        } else {
            (width, height, 1.0, std::borrow::Cow::Borrowed(&rgba[..expected]))
        };

    let mut jpeg = Vec::with_capacity((out_w as usize * out_h as usize) / 6 + 1024);
    let encoder = automater_image::jpeg::Encoder::new(&mut jpeg, quality.clamp(30, 95));
    encoder
        .encode(
            &pixels,
            out_w as u16,
            out_h as u16,
            automater_image::jpeg::ColorType::Rgba,
        )
        .map_err(|e| anyhow::anyhow!("jpeg encode failed: {e}"))?;
    Ok((jpeg, out_w, out_h, scale))
}

/// Raw captured RGBA buffer paired with password/sensitive rects detected from A11y.
#[derive(Clone, Debug)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub captured_ms: u64,
    pub process: Option<ProcessIdentity>,
    pub rgba: Vec<u8>,
    pub sensitive_rects: Vec<Rect>,
    pub password_detection_uncertain: bool,
}

pub trait PlatformDriver: Send + Sync {
    fn platform_name(&self) -> &'static str;
    fn capabilities(&self) -> TargetCapabilities;
    /// Per-frame desktop grants must be checked again even within the hot-frame TTL.
    fn reuse_frame(&self) -> bool { true }
    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        Ok(None)
    }

    fn capture_raw<'a>(&'a self, scope: &'a CaptureScope) -> BoxFuture<'a, Result<Option<RawFrame>>>;
    fn read_a11y_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>>;
    /// What is at these places and what has the focus, right now, or without a place all that is
    /// in front. A step presses an element by the number that `read_a11y_tree` gave it, and those
    /// numbers stay valid.
    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        let _ = places;
        self.read_a11y_tree()
    }
    /// The same in an app that the person picked. It comes to the front as far as a step at these
    /// places, or with none given a key, needs that. `None`: nobody picked one. An error inside: it
    /// does not tell. An error: the step would go to another app.
    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        let _ = places;
        Box::pin(async { Ok(None) })
    }
    fn dispatch<'a>(&'a self, cmd: &'a VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>>;
    fn release_all_held_inputs<'a>(&'a self) -> BoxFuture<'a, Result<()>>;
}

pub struct LocalDesktopTarget<D: PlatformDriver> {
    id: String,
    driver: D,
    owner: Mutex<ControlOwner>,
    private_guard: Mutex<Option<FrameGuard>>,
    hot_frame: Mutex<Option<(Instant, CaptureScope, FrameEnvelope)>>,
    seq: AtomicU32,
}

impl<D: PlatformDriver + 'static> LocalDesktopTarget<D> {
    pub fn new(id: impl Into<String>, driver: D) -> Self {
        Self {
            id: id.into(),
            driver,
            owner: Mutex::new(ControlOwner::None),
            private_guard: Mutex::new(None),
            hot_frame: Mutex::new(None),
            seq: AtomicU32::new(1),
        }
    }

    pub fn invalidate_hot_frame(&self) {
        if let Ok(mut slot) = self.hot_frame.lock() {
            *slot = None;
        }
    }

    /// Forces a fresh capture and stores it in the hot frame cache for sub-millisecond reads.
    pub async fn refresh_hot_frame(&self, scope: &CaptureScope) -> Result<Option<FrameEnvelope>> {
        self.invalidate_hot_frame();
        self.capture_latest_frame(scope).await
    }

    pub fn bind_private_process(&self, identity: ProcessIdentity) {
        if let Ok(mut guard) = self.private_guard.lock() {
            *guard = Some(FrameGuard::bind(identity));
        }
    }

    pub fn clear_private_binding(&self) {
        if let Ok(mut guard) = self.private_guard.lock() {
            *guard = None;
        }
    }
}

fn is_of_the_screen(scope: &CaptureScope) -> bool {
    matches!(scope, CaptureScope::WholeDisplay { .. } | CaptureScope::OtherApps { .. })
}

/// Never leak sensitive field values out of the OS target boundary.
fn without_secrets(mut tree: SemanticTree) -> SemanticTree {
    for el in &mut tree.elements {
        if el.sensitive {
            el.value_preview = None;
        }
    }
    tree
}

impl<D: PlatformDriver + 'static> WingsuitTarget for LocalDesktopTarget<D> {
    fn target_id(&self) -> &str {
        &self.id
    }

    fn target_kind(&self) -> TargetKind {
        TargetKind::LocalDesktop
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.driver.capabilities()
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        self.driver.pointer_position()
    }

    fn capture_latest_frame<'a>(
        &'a self,
        scope: &'a CaptureScope,
    ) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        Box::pin(async move {
            if self.driver.reuse_frame() && is_of_the_screen(scope) {
                if let Ok(slot) = self.hot_frame.lock() {
                    if let Some((at, of, env)) = slot.as_ref() {
                        if of == scope && at.elapsed() <= HOT_FRAME_TTL {
                            return Ok(Some(env.clone()));
                        }
                    }
                }
            }
            let Some(mut raw) = self.driver.capture_raw(scope).await? else {
                return Ok(None);
            };

            // Fail-closed: if password detection could not verify a focused field, hold the frame.
            if raw.password_detection_uncertain {
                anyhow::bail!(PICTURE_HELD);
            }

            // Enforce Private Single-App binding fail-closed.
            if let CaptureScope::PrivateApp { pid, start_time_ns, .. } = scope {
                let mut guard_slot = self
                    .private_guard
                    .lock()
                    .map_err(|_| anyhow::anyhow!("private guard lock poisoned"))?;
                let guard = guard_slot.get_or_insert_with(|| {
                    FrameGuard::bind(ProcessIdentity {
                        pid: *pid,
                        start_time_ns: *start_time_ns,
                    })
                });
                guard.verify_frame(raw.process).map_err(anyhow::Error::msg)?;
            }

            // Apply cross-OS pixel-level password blackout BEFORE encoding.
            let _ = blackout_rgba_rects(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects);

            // Encode redacted RGBA pixels to real JPEG for vision planners.
            let (jpeg_bytes, enc_w, enc_h, downscale) =
                encode_rgba_to_jpeg(&raw.rgba, raw.width, raw.height, 68)?;

            let seq = self.seq.fetch_add(1, Ordering::Relaxed);
            let env = FrameEnvelope {
                seq,
                width: enc_w,
                height: enc_h,
                scale: raw.scale * downscale,
                captured_ms: raw.captured_ms,
                changed_rect: None,
                jpeg_bytes,
                password_blackout_applied: true,
            };
            if self.driver.reuse_frame() && is_of_the_screen(scope) {
                if let Ok(mut slot) = self.hot_frame.lock() {
                    *slot = Some((Instant::now(), scope.clone(), env.clone()));
                }
            }
            Ok(Some(env))
        })
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move { self.driver.read_a11y_tree().await.map(without_secrets) })
    }

    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move { self.driver.look(places).await.map(without_secrets) })
    }

    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        Box::pin(async move { Ok(self.driver.reach(places).await?.map(|there| there.map(without_secrets))) })
    }

    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            if cmd.mode == ExecutionMode::Guide && cmd.command.is_mutating() {
                return Ok(ActionResult {
                    ok: false,
                    message: "guide mode hard-refused in local desktop target".into(),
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
                    message: "dry-run simulated".into(),
                    verification: ActionVerification {
                        state: VerificationState::DryRunSimulated,
                        reason: "dry_run".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if cmd.command.is_mutating() {
                self.invalidate_hot_frame();
            }
            self.driver.dispatch(&cmd).await
        })
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Ok(mut slot) = self.owner.lock() {
                *slot = owner;
            }
            Ok(())
        })
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        Box::pin(async move { self.owner.lock().map(|g| *g).unwrap_or(ControlOwner::None) })
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.driver.release_all_held_inputs().await })
    }
}

/// Offline in-memory mock platform driver for cross-OS CI verification.
pub struct MockPlatformDriver {
    pub pointer: Option<(i32, i32)>,
    pub next_frame: Mutex<Option<RawFrame>>,
    pub released: AtomicBool,
    /// What a look shows, and which places were looked at.
    pub shows: Mutex<Vec<SemanticElement>>,
    pub looked_at: Mutex<Vec<(i32, i32)>>,
}

impl Default for MockPlatformDriver {
    fn default() -> Self {
        Self {
            pointer: None,
            next_frame: Mutex::new(None),
            released: AtomicBool::new(false),
            shows: Mutex::default(),
            looked_at: Mutex::default(),
        }
    }
}

impl PlatformDriver for MockPlatformDriver {
    fn platform_name(&self) -> &'static str {
        "mock"
    }

    fn capabilities(&self) -> TargetCapabilities {
        TargetCapabilities {
            screen_stream: true,
            accessibility_tree: true,
            background_act: true,
            drive_act: true,
            draw_overlay: true,
            ..Default::default()
        }
    }

    fn pointer_position(&self) -> Result<Option<(i32, i32)>> {
        Ok(self.pointer)
    }

    fn capture_raw<'a>(&'a self, _scope: &'a CaptureScope) -> BoxFuture<'a, Result<Option<RawFrame>>> {
        Box::pin(async move { Ok(self.next_frame.lock().ok().and_then(|g| g.clone())) })
    }

    fn read_a11y_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move { Ok(SemanticTree::default()) })
    }

    fn look<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<SemanticTree>> {
        self.looked_at.lock().unwrap().extend(places);
        let elements = self.shows.lock().unwrap().clone();
        Box::pin(async move { Ok(SemanticTree { elements, ..Default::default() }) })
    }

    fn reach<'a>(&'a self, places: &'a [(i32, i32)]) -> BoxFuture<'a, Result<Option<Result<SemanticTree>>>> {
        Box::pin(async move { Ok(Some(self.look(places).await)) })
    }

    fn dispatch<'a>(&'a self, _cmd: &'a VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            Ok(ActionResult {
                ok: true,
                message: "mock dispatched".into(),
                verification: ActionVerification {
                    state: VerificationState::Verified,
                    reason: "mock".into(),
                },
                elapsed_ms: 1,
            })
        })
    }

    fn release_all_held_inputs<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.released.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        automater_std::runtime::block_on(f)
    }

    /// The last picture is kept for a moment, and that with Mini in it is not the one without.
    #[test]
    fn a_picture_that_is_kept_is_only_given_to_who_asks_for_the_same_kind() {
        let target = LocalDesktopTarget::new("local", MockPlatformDriver::default());
        *target.driver.next_frame.lock().unwrap() = Some(RawFrame {
            width: 8,
            height: 8,
            scale: 1.0,
            captured_ms: 1,
            process: None,
            rgba: vec![255; 8 * 8 * 4],
            sensitive_rects: Vec::new(),
            password_detection_uncertain: false,
        });
        let whole = CaptureScope::WholeDisplay { display_index: 0 };
        let others = CaptureScope::OtherApps { display_index: 0 };
        let number = |scope| block_on(target.capture_latest_frame(scope)).unwrap().unwrap().seq;
        assert_eq!([&whole, &whole, &others, &others, &whole].map(number), [1, 1, 2, 2, 3]);
    }

    #[test]
    fn instant_input_uses_the_target_pointer_before_dispatch() {
        block_on(async {
        use automater_wingsuit_core::{DemoPlanner, InstantContext, LocalHeuristicDecider, WingsuitEngine};
        use std::sync::Arc;

        let mut engine = WingsuitEngine::default();
        for (utterance, pointer) in [
            ("click", (872, 360)),
            ("double click", (-180, 14)),
            ("right click", (0, 0)),
            ("scroll down", (750, -90)),
        ] {
            let driver = MockPlatformDriver { pointer: Some(pointer), ..Default::default() };
            let report = engine
                .run_utterance(
                    utterance,
                    ExecutionMode::Drive,
                    &CaptureScope::WholeDisplay { display_index: 0 },
                    &InstantContext::default(),
                    Arc::new(LocalDesktopTarget::new("mock", driver)),
                    &DemoPlanner,
                    &LocalHeuristicDecider,
                    None,
                )
                .await
                .unwrap();
            assert!(report.used_instant);
            assert_eq!(report.steps[0].command.target_coords(), Some(pointer));
            assert!(report.steps[0].result.as_ref().unwrap().ok);
        }
        });
    }

    #[test]
    fn a_look_asks_the_driver_about_these_places_and_keeps_secrets() {
        let driver = MockPlatformDriver::default();
        *driver.shows.lock().unwrap() = vec![SemanticElement {
            ref_id: 1,
            role: "field".into(),
            label: "Password field".into(),
            bounds: Rect { x: 0, y: 0, width: 90, height: 20 },
            enabled: true,
            focused: true,
            sensitive: true,
            value_preview: Some("hunter2".into()),
        }];
        let (target, places) = (LocalDesktopTarget::new("mock", driver), [(5, 6), (70, 80)]);
        let look = || block_on(target.look(&places)).unwrap();
        let reach = || block_on(target.reach(&places)).unwrap().expect("an app is picked").expect("the driver tells what is there");
        for asks in [&look as &dyn Fn() -> SemanticTree, &reach] {
            let seen = asks().elements;
            assert_eq!(std::mem::take(&mut *target.driver.looked_at.lock().unwrap()), places);
            assert!(seen.len() == 1 && seen[0].focused, "{seen:?}");
            assert_eq!(seen[0].value_preview, None);
        }
    }

    #[test]
    fn holds_frame_when_password_visibility_uncertain_and_masks_when_known() {
        block_on(async {
        let driver = MockPlatformDriver::default();
        *driver.next_frame.lock().unwrap() = Some(RawFrame {
            width: 2,
            height: 2,
            scale: 1.0,
            captured_ms: 10,
            process: Some(ProcessIdentity { pid: 7, start_time_ns: 1 }),
            rgba: vec![255u8; 16],
            sensitive_rects: vec![Rect { x: 0, y: 0, width: 1, height: 1 }],
            password_detection_uncertain: true,
        });
        let target = LocalDesktopTarget::new("local-win", driver);
        let scope = CaptureScope::WholeDisplay { display_index: 0 };
        assert!(target.capture_latest_frame(&scope).await.is_err());

        // Now mark visibility verified -> frame passes with password blackout + valid JPEG SOI.
        target.driver.next_frame.lock().unwrap().as_mut().unwrap().password_detection_uncertain =
            false;
        let env = target.capture_latest_frame(&scope).await.unwrap().unwrap();
        assert!(env.password_blackout_applied);
        assert!(env.jpeg_bytes.len() > 2);
        assert_eq!(&env.jpeg_bytes[..2], &[0xFF, 0xD8]);
        });
    }

    #[test]
    fn downscales_wide_frames_to_960px_width() {
        let rgba = vec![128u8; 1920 * 1080 * 4];
        let (jpeg, out_w, out_h, scale) = encode_rgba_to_jpeg(&rgba, 1920, 1080, 68).unwrap();
        assert_eq!(out_w, MAX_PLANNER_FRAME_WIDTH);
        assert_eq!(out_w, 960);
        assert_eq!(out_h, 540);
        assert!((scale - 2.0).abs() < 0.001);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }
}
