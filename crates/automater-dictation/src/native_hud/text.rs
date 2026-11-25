//! cosmic-text rendering for the native HUD: shaping + system-font fallback
//! (CJK via fontdb; emoji render monochrome via swash — accepted v1).
//!
//! `FontSystem::new()` enumerates system fonts (~100-300 ms) — constructed
//! lazily on the render thread so the cost lands once, off every hot path.

use super::scene::Rgba;
use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Wrap};

pub(crate) struct TextRenderer {
    font_system: FontSystem,
    cache: SwashCache,
}

/// src-over blend of a straight-alpha color rect into the premultiplied
/// RGBA pixmap, clipped to `clip` (l, t, r, b) in pixmap space.
fn blend_rect(
    pixmap: &mut tiny_skia::Pixmap,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    color: Color,
    clip: (i32, i32, i32, i32),
) {
    let a = color.a() as u32;
    if a == 0 {
        return;
    }
    let (cl, ct, cr, cb) = clip;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = x.max(cl).max(0);
    let y0 = y.max(ct).max(0);
    let x1 = (x + w as i32).min(cr).min(pw);
    let y1 = (y + h as i32).min(cb).min(ph);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let sr = color.r() as u32 * a / 255;
    let sg = color.g() as u32 * a / 255;
    let sb = color.b() as u32 * a / 255;
    let inv = 255 - a;
    let data = pixmap.data_mut();
    for py in y0..y1 {
        let row = (py * pw + x0) as usize * 4;
        let row_end = (py * pw + x1) as usize * 4;
        let Some(slice) = data.get_mut(row..row_end) else {
            continue;
        };
        for px in slice.chunks_exact_mut(4) {
            px[0] = (sr + px[0] as u32 * inv / 255) as u8;
            px[1] = (sg + px[1] as u32 * inv / 255) as u8;
            px[2] = (sb + px[2] as u32 * inv / 255) as u8;
            px[3] = (a + px[3] as u32 * inv / 255) as u8;
        }
    }
}

fn to_color(c: Rgba) -> Color {
    Color::rgba(c.0, c.1, c.2, c.3)
}

impl TextRenderer {
    pub(crate) fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            cache: SwashCache::new(),
        }
    }

    /// One clipped, non-wrapping line anchored at (x, y) top-left.
    pub(crate) fn draw_single_line(
        &mut self,
        pixmap: &mut tiny_skia::Pixmap,
        text: &str,
        x: f32,
        y: f32,
        font_px: f32,
        max_w: f32,
        color: Rgba,
    ) {
        if text.is_empty() || font_px <= 1.0 || max_w <= 1.0 {
            return;
        }
        let line_h = font_px * 1.3;
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_px, line_h));
        buffer.set_size(&mut self.font_system, Some(max_w), Some(line_h * 1.2));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_text(
            &mut self.font_system,
            text,
            &Attrs::new().family(Family::SansSerif),
            Shaping::Advanced,
        );
        let clip = (
            x as i32,
            y as i32,
            (x + max_w) as i32,
            (y + line_h * 1.2) as i32,
        );
        buffer.draw(
            &mut self.font_system,
            &mut self.cache,
            to_color(color),
            |dx, dy, w, h, c| {
                blend_rect(pixmap, x as i32 + dx, y as i32 + dy, w, h, c, clip);
            },
        );
    }

    /// One unwrapped line of rich-text spans, TAIL-anchored: when the text is
    /// wider than the box, the start scrolls out to the LEFT so the newest
    /// words stay visible (Wispr-Flow-style live caption). Spans carry their
    /// own colors (committed vs tentative). Returns true when the text
    /// overflowed (caller may paint a leading fade over the cut edge).
    pub(crate) fn draw_line_tail(
        &mut self,
        pixmap: &mut tiny_skia::Pixmap,
        spans: &[(&str, Rgba)],
        x: f32,
        y: f32,
        font_px: f32,
        max_w: f32,
    ) -> bool {
        if spans.iter().all(|(t, _)| t.is_empty()) || font_px <= 1.0 || max_w <= 1.0 {
            return false;
        }
        let line_h = font_px * 1.3;
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_px, line_h));
        // Unbounded width, single line: shape the whole string, then slide it
        // left so its end sits inside the box.
        buffer.set_size(&mut self.font_system, None, Some(line_h * 1.2));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        let default_attrs = Attrs::new().family(Family::SansSerif);
        buffer.set_rich_text(
            &mut self.font_system,
            spans
                .iter()
                .filter(|(t, _)| !t.is_empty())
                .map(|(t, c)| (*t, default_attrs.clone().color(to_color(*c)))),
            &default_attrs,
            Shaping::Advanced,
            None,
        );
        let total_w = buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0f32, f32::max);
        let offset_x = if total_w > max_w {
            max_w - total_w
        } else {
            0.0
        };
        let clip = (
            x as i32,
            (y - line_h * 0.2) as i32,
            (x + max_w) as i32,
            (y + line_h * 1.2) as i32,
        );
        buffer.draw(
            &mut self.font_system,
            &mut self.cache,
            to_color(
                spans
                    .first()
                    .map(|(_, c)| *c)
                    .unwrap_or(Rgba(255, 255, 255, 255)),
            ),
            |dx, dy, w, h, c| {
                blend_rect(
                    pixmap,
                    (x + offset_x) as i32 + dx,
                    y as i32 + dy,
                    w,
                    h,
                    c,
                    clip,
                );
            },
        );
        offset_x < 0.0
    }
}
