// SPDX-License-Identifier: Apache-2.0
//! Render loop: raster the scene and ULW-commit it, ticking only while
//! visible; parks when hidden. All window/GDI calls happen on this thread
//! (the pump thread only runs the message loop).
//!
//! Positioning rule: the window is placed EXPLICITLY (first show, size or
//! scale change, or a remembered drag position) and every other frame commits
//! with `origin: None`. Otherwise each 30 Hz frame would snap the widget back
//! out from under the user's drag.
//!
//! panic=abort discipline: nothing here unwraps; every failure path logs and
//! degrades (session-scoped native disable → no HUD until the next launch).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::present::{Frame, Present};
use super::present_windows::UlwPresenter;
use super::scene::{self, LevelHistory};
use super::text::TextRenderer;
use super::window_win32::{self, primary_monitor_metrics, HudWindow};
use super::{HudHost, HudPhase, HudShared, NATIVE_DISABLED, SHUTDOWN};

const TOP_MARGIN_LOGICAL: f64 = 14.0;

fn tick_for(phase: HudPhase, reduced_motion: bool) -> Duration {
    if reduced_motion {
        return Duration::from_millis(250);
    }
    match phase {
        HudPhase::Listening => Duration::from_millis(16),
        HudPhase::Transcribing => Duration::from_millis(83),
        HudPhase::Done | HudPhase::Error => Duration::from_millis(100),
    }
}

/// Keep a dragged widget on a visible monitor after a resolution change.
fn clamp_to_work_area(
    origin: (i32, i32),
    size: (u32, u32),
    work_area: windows::Win32::Foundation::RECT,
) -> (i32, i32) {
    let max_x = (work_area.right - size.0 as i32).max(work_area.left);
    let max_y = (work_area.bottom - size.1 as i32).max(work_area.top);
    (
        origin.0.clamp(work_area.left, max_x),
        origin.1.clamp(work_area.top, max_y),
    )
}

pub(super) fn run(host: Arc<dyn HudHost>, shared: Arc<HudShared>, window: HudWindow) {
    let mut presenter = UlwPresenter::new(window);
    let mut text = TextRenderer::new();
    let mut pixmap: Option<automater_image::canvas::Pixmap> = None;
    let mut bgra: Vec<u8> = Vec::new();
    let mut shown = false;
    let started = Instant::now();
    let mut history = LevelHistory::new(0);
    // Geometry actually committed to the window; drives explicit re-placement.
    let mut placed: Option<((u32, u32), (i32, i32))> = None;
    // Hover action strip currently drawn (sticky while the cursor stays
    // anywhere over the window, so moving up to the buttons keeps them alive).
    let mut actions_shown = false;
    let mut present_failures = 0_u8;
    let mut displayed_bars = [0.08_f32; scene::BAR_COUNT];
    let mut last_frame = Instant::now();

    loop {
        if SHUTDOWN.load(Ordering::Relaxed) {
            presenter.window().hide();
            presenter.window().close();
            return;
        }
        let mut snap = shared.snapshot();
        if !snap.visible {
            if shown {
                presenter.window().hide();
                shown = false;
            }
            actions_shown = false;
            super::HOVERED.store(false, Ordering::Relaxed);
            window_win32::set_action_layout(false, 0, [(0, 0, 0, 0); 3]);
            std::thread::park();
            // A fresh take starts with an empty waveform, not last take's tail.
            history.reset(started.elapsed().as_millis() as u64);
            displayed_bars.fill(0.08);
            last_frame = Instant::now();
            continue;
        }

        if let Some(started) = snap.processing_started_at {
            snap.message = format!("{} · {:.1}s", snap.message, started.elapsed().as_secs_f64());
        }

        // Hover-action clicks (published by wndproc, one per frame).
        if let Some(action) = window_win32::take_clicked_action() {
            host.on_action(action, snap.phase);
            continue;
        }

        // A widget dragged to another monitor is measured against THAT
        // monitor (work area AND DPI); primary-only metrics snapped it back.
        let metrics = match window_win32::user_position() {
            Some((x, y)) => window_win32::nearest_monitor_metrics(x, y),
            None => primary_monitor_metrics(),
        };
        let Some(metrics) = metrics else {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        };
        let scale = metrics.scale;
        let (lw, lh) = scene::window_logical_size(snap.style);
        let w_px = (lw * scale).round().max(1.0) as u32;
        let h_px = (lh * scale).round().max(1.0) as u32;
        let wa = metrics.work_area;
        // A remembered drag wins over the default top-center placement.
        let desired = match window_win32::user_position() {
            Some(pos) => clamp_to_work_area(pos, (w_px, h_px), wa),
            None => (
                wa.left + ((wa.right - wa.left) - w_px as i32) / 2,
                wa.top + (TOP_MARGIN_LOGICAL * scale).round() as i32,
            ),
        };
        // Re-place only on a real change; otherwise commit with origin None so
        // the user's drag is never fought by the render loop.
        let origin = match placed {
            Some((size, origin)) if size == (w_px, h_px) && origin == desired => None,
            _ => Some(desired),
        };

        if pixmap.as_ref().map(|p| (p.width(), p.height())) != Some((w_px, h_px)) {
            pixmap = automater_image::canvas::Pixmap::new(w_px, h_px);
        }
        let Some(pm) = pixmap.as_mut() else {
            eprintln!("[companion] native-hud: pixmap alloc failed ({w_px}x{h_px})");
            NATIVE_DISABLED.store(true, Ordering::Relaxed);
            shared.update(|s| s.visible = false);
            continue;
        };

        // Hover: the visible capsule arms the action row; once shown, the
        // whole window (capsule + row) keeps it alive.
        let hovered = window_win32::cursor_in_window(presenter.window().hwnd())
            .map(|(cx, cy, ww, wh)| {
                let in_window = cx >= 0 && cy >= 0 && cx < ww && cy < wh;
                if actions_shown {
                    in_window
                } else {
                    let (blw, blh) = scene::logical_size(snap.style);
                    let body_w = (blw * scale).round() as i32;
                    let body_h = (blh * scale).round() as i32;
                    let body_left = (ww - body_w) / 2;
                    in_window && cy >= wh - body_h && cx >= body_left && cx < body_left + body_w
                }
            })
            .unwrap_or(false);
        actions_shown = hovered;
        super::HOVERED.store(hovered, Ordering::Relaxed);

        let now_ms = started.elapsed().as_millis() as u64;
        let level = host.level();
        history.observe(level, now_ms);
        let bars = scene::bars_for(
            snap.phase,
            &history,
            now_ms as f32 / 1000.0,
            snap.reduced_motion,
        );
        scene::smooth_bars(
            &mut displayed_bars,
            &bars,
            last_frame.elapsed().as_secs_f32(),
            snap.reduced_motion,
        );
        last_frame = Instant::now();
        let Some(layout) = scene::draw(
            pm,
            &mut text,
            &snap,
            &displayed_bars,
            scale as f32,
            actions_shown,
        ) else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        window_win32::set_action_layout(layout.shown, layout.region_bottom, layout.rects);

        // premultiplied RGBA -> BGRA swizzle into the reused staging buffer
        let src = pm.data();
        bgra.clear();
        bgra.reserve(src.len());
        for px in src.chunks_exact(4) {
            bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }

        let frame = Frame {
            bgra_premul: &bgra,
            size_px: (w_px, h_px),
            origin_px: origin,
        };
        match presenter.commit(&frame) {
            Ok(()) => {
                present_failures = 0;
                if let Some(origin) = origin {
                    placed = Some(((w_px, h_px), origin));
                }
                if !shown {
                    presenter.window().show_noactivate();
                    shown = true;
                }
            }
            Err(error) => {
                present_failures += 1;
                if present_failures < 3 {
                    eprintln!("[companion] native-hud: rebuilding presentation surface after failure {present_failures}: {error}");
                    presenter.reset_surface();
                    placed = None;
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
                eprintln!(
                    "[companion] native-hud: present failed, HUD disabled this session: {error}"
                );
                NATIVE_DISABLED.store(true, Ordering::Relaxed);
                shared.update(|s| s.visible = false);
                presenter.window().hide();
                shown = false;
                continue;
            }
        }

        // Persist a finished drag (cheap: only after WM_EXITSIZEMOVE).
        if window_win32::take_position_dirty() {
            if let Some((x, y)) = window_win32::user_position() {
                super::persist_user_position(&host, x, y);
                placed = Some(((w_px, h_px), (x, y)));
            }
        }

        let mut tick = tick_for(snap.phase, snap.reduced_motion);
        if actions_shown {
            // Keep button clicks/hover-exit responsive even on slow phases.
            tick = tick.min(Duration::from_millis(50));
        }
        std::thread::sleep(tick);
    }
}
