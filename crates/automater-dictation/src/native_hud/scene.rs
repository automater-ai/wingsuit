// SPDX-License-Identifier: Apache-2.0
//! Pure scene layout + paint for the native HUD. No OS calls — everything
//! here is unit-testable. Geometry is LOGICAL units scaled at draw time.
//!
//! Visual language (2026-08-27 redesign per Russ): a compact Wispr-Flow-style
//! capsule — one short pill, waveform on the left tinted by phase, a single
//! line of live text (committed bright / tentative dim) as the tail of the
//! transcript, soft tight shadow, no status dot, no tall panel. Bar math is
//! owned HERE (`bars_for` + `LevelHistory`) and covered by this module's own
//! tests: the second feedback round replaced the webview HUD's lockstep
//! gain-per-bar model with a scrolling per-slot history, so there is no longer
//! a TypeScript twin to stay value-identical to.

use super::text::TextRenderer;
use super::{HudPhase, HudSnapshot, HudStyle, HudTheme};

/// Mini indicator (2026-08-27, second feedback round): bars only, no text —
/// the words belong where they paste, not on the widget.
pub(crate) const PILL_LOGICAL: (f64, f64) = (72.0, 28.0);
pub(crate) const LIVE_LOGICAL: (f64, f64) = (400.0, 40.0);
/// Hover action strip above the capsule: button diameter + breathing room.
/// The strip is part of the window but transparent (click-through) until the
/// cursor is over the widget.
const ACTION_BUTTON_D: f64 = 26.0;
const ACTION_GAP: f64 = 10.0;
pub(crate) const ACTION_ROW_LOGICAL: f64 = ACTION_BUTTON_D + 10.0;
/// 3 buttons + gaps + a little slack so the row never clips.
const ACTION_ROW_MIN_W: f64 = 3.0 * ACTION_BUTTON_D + 2.0 * ACTION_GAP + 12.0;
/// Shadow bleed around the capsule body, logical px (inside the window).
const SHADOW_INSET: f32 = 5.0;
pub(crate) const BAR_COUNT: usize = 7;
const FONT_LOGICAL: f32 = 12.5;
/// Bars never fully vanish while listening — a flat line reads as "armed,
/// hearing silence", which is honest; empty bars read as broken.
const IDLE_FLOOR: f32 = 0.08;
/// One history slot per this many ms: 7 slots ≈ 490 ms of scrollback.
const SLOT_MS: u64 = 70;

/// Rolling per-slot PEAK levels — the waveform actually scrolls with speech
/// instead of five bars moving in lockstep off one instantaneous value (the
/// "looks super fake" feedback, 2026-08-29). Newest slot is rightmost.
#[derive(Debug)]
pub(crate) struct LevelHistory {
    slots: [f32; BAR_COUNT],
    pending_peak: f32,
    next_advance_ms: u64,
}

impl LevelHistory {
    pub(crate) fn new(now_ms: u64) -> Self {
        Self {
            slots: [0.0; BAR_COUNT],
            pending_peak: 0.0,
            next_advance_ms: now_ms.saturating_add(SLOT_MS),
        }
    }

    /// Clear the scrollback (new take).
    pub(crate) fn reset(&mut self, now_ms: u64) {
        self.slots = [0.0; BAR_COUNT];
        self.pending_peak = 0.0;
        self.next_advance_ms = now_ms.saturating_add(SLOT_MS);
    }

    /// Feed the instantaneous level; slots advance on the wall clock so the
    /// scroll rate is independent of the render tick rate.
    pub(crate) fn observe(&mut self, level: f32, now_ms: u64) {
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // A gap longer than the whole window means everything on screen is
        // stale: clear it rather than scrolling a pre-stall peak across.
        if now_ms.saturating_sub(self.next_advance_ms) >= BAR_COUNT as u64 * SLOT_MS {
            self.reset(now_ms);
        }
        self.pending_peak = self.pending_peak.max(level);
        let mut advanced = 0;
        while now_ms >= self.next_advance_ms && advanced < BAR_COUNT {
            self.slots.rotate_left(1);
            self.slots[BAR_COUNT - 1] = self.pending_peak;
            self.pending_peak = 0.0;
            self.next_advance_ms = self.next_advance_ms.saturating_add(SLOT_MS);
            advanced += 1;
        }
        if now_ms >= self.next_advance_ms {
            self.next_advance_ms = now_ms.saturating_add(SLOT_MS);
        }
    }

    /// Slots plus the in-progress one, so the rightmost bar reacts to speech
    /// immediately instead of waiting out its 70 ms window.
    pub(crate) fn bars(&self) -> [f32; BAR_COUNT] {
        let mut bars = self.slots;
        bars[BAR_COUNT - 1] = bars[BAR_COUNT - 1].max(self.pending_peak);
        bars
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Rgba(pub u8, pub u8, pub u8, pub u8);

pub(crate) struct Palette {
    pub bg: Rgba,
    pub text: Rgba,
    pub text_secondary: Rgba,
    pub accent: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub error: Rgba,
}

pub(crate) fn palette(theme: HudTheme) -> Palette {
    match theme {
        HudTheme::Dark => Palette {
            bg: Rgba(0x17, 0x21, 0x34, 0xff),
            text: Rgba(0xf1, 0xf5, 0xfb, 0xff),
            text_secondary: Rgba(0xae, 0xb9, 0xcb, 0xff),
            accent: Rgba(0x4b, 0x8d, 0xff, 0xff),
            success: Rgba(0x45, 0xd7, 0x9a, 0xff),
            warning: Rgba(0xf4, 0xb8, 0x60, 0xff),
            error: Rgba(0xff, 0x70, 0x85, 0xff),
        },
        HudTheme::Light => Palette {
            bg: Rgba(0xf1, 0xf5, 0xfa, 0xff),
            text: Rgba(0x11, 0x18, 0x27, 0xff),
            text_secondary: Rgba(0x41, 0x50, 0x6a, 0xff),
            accent: Rgba(0x24, 0x6e, 0xe9, 0xff),
            success: Rgba(0x2f, 0xa8, 0x77, 0xff),
            warning: Rgba(0xc8, 0x8a, 0x2e, 0xff),
            error: Rgba(0xd6, 0x45, 0x5d, 0xff),
        },
    }
}

/// Bars carry the phase color (there is no status dot in the compact design).
fn bar_color(phase: HudPhase, p: &Palette) -> Rgba {
    match phase {
        HudPhase::Listening => p.accent,
        HudPhase::Transcribing => p.warning,
        HudPhase::Done => p.success,
        HudPhase::Error => p.error,
    }
}

/// Bar heights for the current phase. Listening renders the REAL rolling
/// mic history; transcribing has no mic input so it runs a traveling pulse
/// (honest "working" motion, not fake level); terminal phases are flat.
pub(crate) fn bars_for(
    phase: HudPhase,
    history: &LevelHistory,
    t_seconds: f32,
    reduced_motion: bool,
) -> [f32; BAR_COUNT] {
    match phase {
        HudPhase::Listening => {
            let mut bars = history.bars();
            for bar in bars.iter_mut() {
                *bar = bar.max(IDLE_FLOOR);
            }
            bars
        }
        HudPhase::Transcribing => {
            if reduced_motion {
                return [0.26; BAR_COUNT];
            }
            let mut bars = [0.0f32; BAR_COUNT];
            for (index, bar) in bars.iter_mut().enumerate() {
                let phase_offset = t_seconds * 5.0 - index as f32 * 0.55;
                *bar = 0.16 + 0.30 * (0.5 + 0.5 * phase_offset.sin());
            }
            bars
        }
        HudPhase::Done | HudPhase::Error => [0.24; BAR_COUNT],
    }
}

/// Time-based attack/release keeps scrolling speech fluid at any frame rate.
/// Reduced-motion users get the real sample directly, without interpolation.
pub(crate) fn smooth_bars(
    display: &mut [f32; BAR_COUNT],
    target: &[f32; BAR_COUNT],
    dt: f32,
    reduced: bool,
) {
    for (shown, target) in display.iter_mut().zip(target) {
        let target = if target.is_finite() {
            target.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if reduced {
            *shown = target;
            continue;
        }
        let seconds = if target > *shown { 0.035 } else { 0.095 };
        let alpha = 1.0 - (-dt.clamp(0.0, 0.25) / seconds).exp();
        *shown += (target - *shown) * alpha;
    }
}

pub(crate) fn logical_size(style: HudStyle) -> (f64, f64) {
    match style {
        HudStyle::Live => LIVE_LOGICAL,
        _ => PILL_LOGICAL,
    }
}

/// Full WINDOW logical size: capsule body at the bottom plus the (usually
/// transparent) hover action strip above it, wide enough for either.
pub(crate) fn window_logical_size(style: HudStyle) -> (f64, f64) {
    let (bw, bh) = logical_size(style);
    (bw.max(ACTION_ROW_MIN_W), bh + ACTION_ROW_LOGICAL)
}

/// Physical-px action layout for one frame, handed to the Win32 layer for
/// hit-testing/clicks. Rects are window-relative (l, t, r, b).
pub(crate) struct ActionLayout {
    pub shown: bool,
    pub region_bottom: i32,
    pub rects: [(i32, i32, i32, i32); 3],
}

fn set_paint(paint: &mut automater_image::canvas::Paint<'_>, c: Rgba) {
    paint.set_color_rgba8(c.0, c.1, c.2, c.3);
    paint.anti_alias = true;
}

fn capsule_path(left: f32, top: f32, right: f32, bottom: f32) -> Option<automater_image::canvas::Path> {
    let h = bottom - top;
    let r = (h / 2.0).min((right - left) / 2.0);
    if r <= 0.0 {
        return None;
    }
    let mut pb = automater_image::canvas::PathBuilder::new();
    pb.push_circle(left + r, top + h / 2.0, r);
    pb.push_circle(right - r, top + h / 2.0, r);
    automater_image::canvas::Rect::from_ltrb(left + r, top, right - r, bottom).map(|rect| pb.push_rect(rect));
    pb.finish()
}

fn fill(pixmap: &mut automater_image::canvas::Pixmap, path: &automater_image::canvas::Path, color: Rgba) {
    let mut paint = automater_image::canvas::Paint::default();
    set_paint(&mut paint, color);
    pixmap.fill_path(
        path,
        &paint,
        automater_image::canvas::FillRule::Winding,
        automater_image::canvas::Transform::identity(),
        None,
    );
}

/// VERTICAL capsule (waveform bar): round caps top+bottom. `capsule_path` is
/// horizontal-only and collapses a tall-narrow rect to one dot — caught by
/// the 2026-08-27 preview render.
fn fill_vbar(
    pixmap: &mut automater_image::canvas::Pixmap,
    cx: f32,
    top: f32,
    bottom: f32,
    width: f32,
    color: Rgba,
) {
    let r = width / 2.0;
    if r <= 0.0 || bottom <= top {
        return;
    }
    let mut pb = automater_image::canvas::PathBuilder::new();
    if bottom - top <= width {
        pb.push_circle(cx, (top + bottom) / 2.0, r);
    } else {
        pb.push_circle(cx, top + r, r);
        pb.push_circle(cx, bottom - r, r);
        if let Some(rect) = automater_image::canvas::Rect::from_ltrb(cx - r, top + r, cx + r, bottom - r) {
            pb.push_rect(rect);
        }
    }
    if let Some(path) = pb.finish() {
        fill(pixmap, &path, color);
    }
}

/// Horizontal bg→transparent gradient over the leading edge of overflowing
/// tail text.
fn fade_left_edge(
    pixmap: &mut automater_image::canvas::Pixmap,
    x: f32,
    top: f32,
    bottom: f32,
    width: f32,
    bg: Rgba,
) {
    let Some(gradient) = automater_image::canvas::LinearGradient::new(
        automater_image::canvas::Point::from_xy(x, top),
        automater_image::canvas::Point::from_xy(x + width, top),
        vec![
            automater_image::canvas::GradientStop::new(0.0, automater_image::canvas::Color::from_rgba8(bg.0, bg.1, bg.2, 255)),
            automater_image::canvas::GradientStop::new(1.0, automater_image::canvas::Color::from_rgba8(bg.0, bg.1, bg.2, 0)),
        ],
        automater_image::canvas::SpreadMode::Pad,
        automater_image::canvas::Transform::identity(),
    ) else {
        return;
    };
    let Some(rect) = automater_image::canvas::Rect::from_ltrb(x, top, x + width, bottom) else {
        return;
    };
    let mut pb = automater_image::canvas::PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else { return };
    let paint = automater_image::canvas::Paint {
        shader: gradient,
        anti_alias: false,
        ..automater_image::canvas::Paint::default()
    };
    pixmap.fill_path(
        &path,
        &paint,
        automater_image::canvas::FillRule::Winding,
        automater_image::canvas::Transform::identity(),
        None,
    );
}

/// Draw one full frame. `scale` maps logical→physical; the pixmap is already
/// physical-sized (window = action strip on top + capsule body at the
/// bottom). Returns None only if geometry failed (frame unusable).
pub(crate) fn draw(
    pixmap: &mut automater_image::canvas::Pixmap,
    text: &mut TextRenderer,
    snap: &HudSnapshot,
    bars: &[f32; BAR_COUNT],
    scale: f32,
    show_actions: bool,
) -> Option<ActionLayout> {
    pixmap.fill(automater_image::canvas::Color::TRANSPARENT);
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;
    let p = palette(snap.theme);
    let inset = SHADOW_INSET * s;

    // Capsule body: bottom-center of the window; the strip above stays
    // transparent unless hovered.
    let (blw, blh) = logical_size(snap.style);
    let bw = (blw as f32 * s).min(w);
    let bh = (blh as f32 * s).min(h);
    let bx = (w - bw) / 2.0;
    let by = h - bh;

    // Soft, tight shadow: two translucent capsules just past the body edge.
    for (grow_logical, alpha) in [(2.6f32, 12u8), (1.2, 22)] {
        let grow = grow_logical * s;
        if let Some(path) = capsule_path(
            bx + inset - grow,
            by + inset - grow + 0.8 * s, // bias downward: reads as depth, not halo
            bx + bw - inset + grow,
            h - inset + grow,
        ) {
            fill(pixmap, &path, Rgba(0, 0, 0, alpha));
        }
    }

    // Opaque capsule body.
    let body = capsule_path(bx + inset, by + inset, bx + bw - inset, h - inset)?;
    fill(pixmap, &body, p.bg);

    let cy = by + bh / 2.0;

    // Waveform tinted by phase. Mini pill centers it (the bars ARE the whole
    // widget); Live keeps it left of the text tail.
    let heights = bars;
    let bar_w = 2.5 * s;
    let gap = 2.5 * s;
    let bars_total = BAR_COUNT as f32 * bar_w + (BAR_COUNT as f32 - 1.0) * gap;
    let live_layout = snap.style == HudStyle::Live;
    let max_bar_h = if live_layout { 15.0 * s } else { 12.0 * s };
    let bars_left = if live_layout {
        bx + inset + 13.0 * s
    } else {
        bx + (bw - bars_total) / 2.0
    };
    let tint = bar_color(snap.phase, &p);
    for (i, height) in heights.iter().enumerate() {
        let bar_h = (max_bar_h * height).max(3.0 * s);
        let cx = bars_left + i as f32 * (bar_w + gap) + bar_w / 2.0;
        fill_vbar(pixmap, cx, cy - bar_h / 2.0, cy + bar_h / 2.0, bar_w, tint);
    }

    // Live style only: one line — transcript TAIL (committed bright,
    // tentative dim) once any text exists; otherwise the phase label.
    // (Mini pill: no text — phase color is the whole story.)
    if live_layout {
        let bars_end = bars_left + bars_total;
        let text_x = bars_end + 10.0 * s;
        let text_max_w = (bx + bw - inset - 14.0 * s) - text_x;
        if text_max_w > 8.0 {
            let font_px = FONT_LOGICAL * s;
            let text_y = cy - font_px * 0.72;
            // Processing/results must remain visible even after live words
            // arrived. Previously the stale transcript hid both errors and
            // the entire transcription wait behind an animated waveform.
            let transcript = snap
                .transcript
                .as_ref()
                .filter(|tv| snap.phase == HudPhase::Listening && !tv.text.is_empty());
            match transcript {
                Some(tv) => {
                    let cut = tv.committed_prefix_len.min(tv.text.len());
                    let cut = if tv.text.is_char_boundary(cut) {
                        cut
                    } else {
                        (0..=cut)
                            .rev()
                            .find(|i| tv.text.is_char_boundary(*i))
                            .unwrap_or(0)
                    };
                    let overflowed = text.draw_line_tail(
                        pixmap,
                        &[
                            (&tv.text[..cut], p.text),
                            (&tv.text[cut..], p.text_secondary),
                        ],
                        text_x,
                        text_y,
                        font_px,
                        text_max_w,
                    );
                    if overflowed {
                        // Soft fade over the cut edge so the tail never chops a
                        // glyph hard against the waveform.
                        fade_left_edge(pixmap, text_x, by + inset, h - inset, 16.0 * s, p.bg);
                    }
                }
                None => {
                    text.draw_single_line(
                        pixmap,
                        &snap.message,
                        text_x,
                        text_y,
                        font_px,
                        text_max_w,
                        p.text,
                    );
                }
            }
        }
    }

    Some(if show_actions {
        draw_action_row(pixmap, &p, s, w, snap.phase)
    } else {
        ActionLayout {
            shown: false,
            region_bottom: 0,
            rects: [(0, 0, 0, 0); 3],
        }
    })
}

fn stroke(pixmap: &mut automater_image::canvas::Pixmap, path: &automater_image::canvas::Path, color: Rgba, width: f32) {
    let mut paint = automater_image::canvas::Paint::default();
    set_paint(&mut paint, color);
    let stroke = automater_image::canvas::Stroke {
        width,
        line_cap: automater_image::canvas::LineCap::Round,
        ..automater_image::canvas::Stroke::default()
    };
    pixmap.stroke_path(
        path,
        &paint,
        &stroke,
        automater_image::canvas::Transform::identity(),
        None,
    );
}

/// Three circular buttons above the capsule: Stop, Cancel, and Voice mini-app.
fn draw_action_row(
    pixmap: &mut automater_image::canvas::Pixmap,
    p: &Palette,
    s: f32,
    w: f32,
    phase: HudPhase,
) -> ActionLayout {
    let d = ACTION_BUTTON_D as f32 * s;
    let gap = ACTION_GAP as f32 * s;
    let row_w = 3.0 * d + 2.0 * gap;
    let x0 = (w - row_w) / 2.0;
    let row_h = ACTION_ROW_LOGICAL as f32 * s;
    let cy = (row_h - 8.0 * s) / 2.0 + 2.0 * s;
    let r = d / 2.0;
    let glyph_w = 1.6 * s;
    let mut rects = [(0, 0, 0, 0); 3];

    for (index, rect) in rects.iter_mut().enumerate() {
        let cx = x0 + index as f32 * (d + gap) + r;
        // Button disc: opaque bg (opaque pixels are what make it clickable on
        // a layered window) with a subtle ring.
        let mut pb = automater_image::canvas::PathBuilder::new();
        pb.push_circle(cx, cy, r);
        if let Some(disc) = pb.finish() {
            fill(pixmap, &disc, Rgba(0, 0, 0, 30));
            fill(pixmap, &disc, p.bg);
            stroke(
                pixmap,
                &disc,
                Rgba(
                    p.text_secondary.0,
                    p.text_secondary.1,
                    p.text_secondary.2,
                    70,
                ),
                1.0 * s,
            );
        }
        let g = r * 0.36; // glyph half-extent
        let mut pb = automater_image::canvas::PathBuilder::new();
        match index {
            0 if phase == HudPhase::Listening => {
                // Stop capture, using the same command as Companion's Stop.
                if let Some(rect) = automater_image::canvas::Rect::from_ltrb(cx - g, cy - g, cx + g, cy + g) {
                    pb.push_rect(rect);
                }
                if let Some(path) = pb.finish() {
                    fill(pixmap, &path, p.text);
                }
            }
            0 => {
                // ✕
                pb.move_to(cx - g, cy - g);
                pb.line_to(cx + g, cy + g);
                pb.move_to(cx + g, cy - g);
                pb.line_to(cx - g, cy + g);
                if let Some(path) = pb.finish() {
                    stroke(pixmap, &path, p.text, glyph_w);
                }
            }
            1 => {
                // Cancel active take or dismiss a terminal result.
                pb.move_to(cx - g, cy - g);
                pb.line_to(cx + g, cy + g);
                pb.move_to(cx + g, cy - g);
                pb.line_to(cx - g, cy + g);
                if let Some(path) = pb.finish() {
                    stroke(pixmap, &path, p.text, glyph_w);
                }
            }
            _ => {
                // App window: outline + title-bar line.
                if let Some(rect) =
                    automater_image::canvas::Rect::from_ltrb(cx - g, cy - g * 0.85, cx + g, cy + g * 0.85)
                {
                    pb.push_rect(rect);
                }
                pb.move_to(cx - g, cy - g * 0.35);
                pb.line_to(cx + g, cy - g * 0.35);
                if let Some(path) = pb.finish() {
                    stroke(pixmap, &path, p.text, glyph_w * 0.85);
                }
            }
        }
        *rect = (
            (cx - r).floor() as i32,
            (cy - r).floor() as i32,
            (cx + r).ceil() as i32,
            (cy + r).ceil() as i32,
        );
    }

    ActionLayout {
        shown: true,
        region_bottom: row_h.ceil() as i32,
        rects,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_scrolls_a_speech_burst_across_the_bars() {
        let mut history = LevelHistory::new(0);
        // One loud slot, then silence: the peak must WALK left across the
        // bars rather than every bar moving together.
        history.observe(0.9, 10);
        history.observe(0.0, SLOT_MS);
        let first = history.bars();
        assert!(first[BAR_COUNT - 1] > 0.8, "burst lands in the newest slot");
        assert!(first[0] < 0.01, "older slots stay empty");
        for step in 1..4u64 {
            history.observe(0.0, SLOT_MS * (step + 1));
        }
        let later = history.bars();
        let loudest = later
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .map(|(index, _)| index)
            .unwrap();
        assert!(
            loudest < BAR_COUNT - 1,
            "the burst should have scrolled off the newest slot, at {loudest}"
        );
    }

    #[test]
    fn history_slots_hold_the_peak_not_the_last_sample() {
        let mut history = LevelHistory::new(0);
        history.observe(0.8, 5);
        history.observe(0.05, 20);
        // Still inside the first slot window: the loud peak must survive.
        assert!(history.bars()[BAR_COUNT - 1] > 0.7);
        history.observe(f32::NAN, 30);
        assert!(history.bars().iter().all(|v| v.is_finite()));
    }

    #[test]
    fn history_survives_a_long_stall_without_spinning() {
        let mut history = LevelHistory::new(0);
        history.observe(0.9, 5);
        // A multi-minute gap must clear the scrollback, bounded.
        history.observe(0.0, 600_000);
        assert!(history.bars().iter().all(|v| *v < 0.01));
    }

    #[test]
    fn listening_bars_never_flatline_to_zero() {
        let history = LevelHistory::new(0);
        let bars = bars_for(HudPhase::Listening, &history, 0.0, false);
        assert!(bars.iter().all(|v| *v >= IDLE_FLOOR));
        // Transcribing has no mic input: motion, but bounded and honest.
        let pulse = bars_for(HudPhase::Transcribing, &history, 1.3, false);
        assert!(pulse.iter().all(|v| (0.1..=0.5).contains(v)));
        let still = bars_for(HudPhase::Transcribing, &history, 1.3, true);
        assert!(still.iter().all(|v| (*v - 0.26).abs() < 1e-6));
    }

    #[test]
    fn waveform_smoothing_is_bounded_and_respects_reduced_motion() {
        let mut bars = [0.08; BAR_COUNT];
        smooth_bars(&mut bars, &[1.0; BAR_COUNT], 0.016, false);
        assert!(bars.iter().all(|v| *v > 0.08 && *v < 1.0));
        let attack = bars[0];
        smooth_bars(&mut bars, &[0.08; BAR_COUNT], 0.016, false);
        assert!(bars[0] < attack && bars[0] > 0.08);
        smooth_bars(&mut bars, &[0.42; BAR_COUNT], 0.016, true);
        assert_eq!(bars, [0.42; BAR_COUNT]);
    }

    #[test]
    fn logical_sizes_are_compact_single_row() {
        // 2026-08-27 feedback rounds: Pill is a MINI bars-only indicator
        // (no text — words show up where they paste); Live is one slim row.
        assert_eq!(logical_size(HudStyle::Pill), PILL_LOGICAL);
        assert_eq!(logical_size(HudStyle::None), PILL_LOGICAL);
        assert_eq!(logical_size(HudStyle::Live), LIVE_LOGICAL);
        assert!(
            PILL_LOGICAL.0 <= 80.0 && PILL_LOGICAL.1 <= 30.0,
            "mini pill"
        );
        assert!(LIVE_LOGICAL.1 <= 44.0, "capsule must stay one slim row");
        assert!(LIVE_LOGICAL.0 <= 420.0);
        // Window = body + hover action strip, and wide enough for 3 buttons.
        let (ww, wh) = window_logical_size(HudStyle::Pill);
        assert_eq!(wh, PILL_LOGICAL.1 + ACTION_ROW_LOGICAL);
        assert!(ww >= ACTION_ROW_MIN_W);
        assert_eq!(
            window_logical_size(HudStyle::Live),
            (LIVE_LOGICAL.0, LIVE_LOGICAL.1 + ACTION_ROW_LOGICAL)
        );
    }
}
