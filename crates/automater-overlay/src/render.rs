// SPDX-License-Identifier: Apache-2.0
//! Pure-Rust `tiny-skia` software rasterizer for **Automater Wingsuit** native overlays.
//!
//! Renders into premultiplied RGBA8888 `Pixmap` buffers ready for direct zero-webview
//! presentation (`UpdateLayeredWindow` + `WDA_EXCLUDEFROMCAPTURE` on Windows,
//! `.screenSaver` `NSPanel` with `sharingType = .none` on macOS, or Wayland/X11 layer):
//! - **Wingsuit Glider** (animated winged cursor + slipstream trail + audio RMS rings)
//! - **15-Shape Guide Ink Layer** (boxes, circles, arrows, highlights, callouts, badges)
//! - **Breathing Control Border** & **Anchored Confirmation Pill**

use automater_wingsuit_core::DrawShape;
use automater_image::canvas::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect as SkRect, Stroke, Transform};

use crate::{
    companion::{CompanionState, WingsuitGlider},
    confirm::{ConfirmDecision, ConfirmPill},
    ink::InkLayer,
};

#[derive(Clone, Copy, Debug)]
pub struct OverlayTheme {
    /// Default Automater Mini Mint `#62DEC0` or active Lite accent.
    pub accent_rgba: (u8, u8, u8, u8),
    pub warn_rgba: (u8, u8, u8, u8),
    pub danger_rgba: (u8, u8, u8, u8),
    pub surface_rgba: (u8, u8, u8, u8),
}

impl Default for OverlayTheme {
    fn default() -> Self {
        Self {
            accent_rgba: (0x62, 0xDE, 0xC0, 0xFF),
            warn_rgba: (0xF5, 0x9E, 0x0B, 0xFF),
            danger_rgba: (0xEF, 0x44, 0x44, 0xFF),
            surface_rgba: (0x11, 0x16, 0x22, 0xE8),
        }
    }
}

pub fn render_overlay_frame(
    width: u32,
    height: u32,
    glider: &WingsuitGlider,
    ink: &InkLayer,
    confirm: Option<&ConfirmPill>,
    breathing_border_alpha: f32,
    theme: OverlayTheme,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;

    // 1. Optional breathing perimeter border while Background/Drive acts.
    if breathing_border_alpha > 0.01 {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        let (r, g, b, _) = theme.accent_rgba;
        paint.set_color(Color::from_rgba8(
            r,
            g,
            b,
            (breathing_border_alpha.clamp(0.0, 1.0) * 210.0) as u8,
        ));
        let mut pb = PathBuilder::new();
        if let Some(rect) = SkRect::from_xywh(3.0, 3.0, (width as f32 - 6.0).max(1.0), (height as f32 - 6.0).max(1.0)) {
            pb.push_rect(rect);
            if let Some(path) = pb.finish() {
                let stroke = Stroke { width: 4.0, ..Stroke::default() };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
    }

    // 2. Guide / Ink shapes.
    for item in &ink.items {
        let (r, g, b, a) = parse_hex_color(&item.color).unwrap_or(theme.accent_rgba);
        let mut paint = Paint::default();
        paint.anti_alias = true;
        let bx = item.bounds.x as f32;
        let by = item.bounds.y as f32;
        let bw = item.bounds.width.max(1) as f32;
        let bh = item.bounds.height.max(1) as f32;

        match item.shape {
            DrawShape::Highlight | DrawShape::Shade | DrawShape::Dim => {
                paint.set_color(Color::from_rgba8(r, g, b, 72));
                if let Some(rect) = SkRect::from_xywh(bx, by, bw, bh) {
                    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
                }
            }
            DrawShape::Circle | DrawShape::Oval | DrawShape::Badge | DrawShape::Step => {
                paint.set_color(Color::from_rgba8(r, g, b, a));
                let cx = bx + bw * 0.5;
                let cy = by + bh * 0.5;
                let radius = (bw.min(bh) * 0.5).max(2.0);
                if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
                    let stroke = Stroke { width: 3.0, ..Stroke::default() };
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
            DrawShape::Arrow | DrawShape::Line | DrawShape::Underline => {
                paint.set_color(Color::from_rgba8(r, g, b, a));
                let mut pb = PathBuilder::new();
                pb.move_to(bx, by);
                pb.line_to(bx + bw, by + bh);
                if let Some(path) = pb.finish() {
                    let stroke = Stroke {
                        width: 3.5,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                }
            }
            _ => {
                paint.set_color(Color::from_rgba8(r, g, b, a));
                let mut pb = PathBuilder::new();
                if let Some(rect) = SkRect::from_xywh(bx, by, bw, bh) {
                    pb.push_rect(rect);
                    if let Some(path) = pb.finish() {
                        let stroke = Stroke { width: 2.5, ..Stroke::default() };
                        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
                    }
                }
            }
        }
    }

    // 3. Wingsuit Glider slipstream trail + winged dart icon + voice RMS ring.
    let (gr, gg, gb, ga) = match glider.state {
        CompanionState::Paused | CompanionState::Confirming => theme.warn_rgba,
        CompanionState::Error => theme.danger_rgba,
        _ => theme.accent_rgba,
    };
    if glider.trail.len() >= 2 {
        let mut pb = PathBuilder::new();
        for (i, &(tx, ty)) in glider.trail.iter().enumerate() {
            if i == 0 {
                pb.move_to(tx, ty);
            } else {
                pb.line_to(tx, ty);
            }
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            paint.set_color(Color::from_rgba8(gr, gg, gb, 110));
            let stroke = Stroke { width: 3.0, line_cap: LineCap::Round, ..Stroke::default() };
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
    if glider.state == CompanionState::Listening || glider.audio_rms > 0.02 {
        let radius = 16.0 + (glider.audio_rms.clamp(0.0, 1.0) * 28.0);
        if let Some(ring) = PathBuilder::from_circle(glider.x, glider.y, radius) {
            let mut paint = Paint::default();
            paint.anti_alias = true;
            paint.set_color(Color::from_rgba8(gr, gg, gb, 140));
            pixmap.stroke_path(&ring, &paint, &Stroke { width: 2.0, ..Stroke::default() }, Transform::identity(), None);
        }
    }
    // Crisp winged glider chevron centered at (glider.x, glider.y).
    let mut wing = PathBuilder::new();
    wing.move_to(glider.x, glider.y - 12.0);
    wing.line_to(glider.x + 14.0, glider.y + 10.0);
    wing.line_to(glider.x, glider.y + 4.0);
    wing.line_to(glider.x - 14.0, glider.y + 10.0);
    wing.close();
    if let Some(path) = wing.finish() {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(Color::from_rgba8(gr, gg, gb, ga));
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    // 4. Anchored Confirmation Countdown Pill backdrop (when Pending).
    if confirm.is_some_and(|p| p.decision == ConfirmDecision::Pending) {
        let px = (glider.x + 20.0).clamp(12.0, (width as f32 - 260.0).max(12.0));
        let py = (glider.y - 18.0).clamp(12.0, (height as f32 - 64.0).max(12.0));
        if let Some(rect) = SkRect::from_xywh(px, py, 240.0, 48.0) {
            let mut bg = Paint::default();
            let (sr, sg, sb, sa) = theme.surface_rgba;
            bg.set_color(Color::from_rgba8(sr, sg, sb, sa));
            pixmap.fill_rect(rect, &bg, Transform::identity(), None);
        }
    }

    Some(pixmap)
}

fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8, u8)> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some((r, g, b, 255))
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_wingsuit_core::DrawCommand;

    #[test]
    fn rasterizes_wingsuit_glider_ink_and_confirm_pill_into_non_empty_pixmap() {
        let mut glider = WingsuitGlider::default();
        glider.fly_to(120.0, 120.0, CompanionState::Working, None);
        glider.step(1.0 / 60.0);
        glider.step(1.0 / 60.0);

        let mut ink = InkLayer::default();
        ink.apply(
            DrawCommand::Shape {
                shape: DrawShape::Circle,
                x1: 80,
                y1: 80,
                x2: 160,
                y2: 160,
                label: Some("Target".into()),
                color: Some("#62DEC0".into()),
            },
            &[],
        );
        let pill = ConfirmPill::new("c1", "Send?", "irreversible", 10);
        let pixmap = render_overlay_frame(320, 240, &glider, &ink, Some(&pill), 0.7, OverlayTheme::default())
            .expect("pixmap");
        let non_zero = pixmap.data().iter().filter(|&&b| b != 0).count();
        assert!(non_zero > 500);
    }
}
