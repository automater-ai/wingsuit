// SPDX-License-Identifier: Apache-2.0
//! Pure Win32 GDI text shaping and anti-aliased bitmap rendering for the native HUD
//! (Segoe UI + Windows system font fallback), replacing `cosmic-text` + `tiny-skia`.

use super::scene::Rgba;
use automater_image::canvas::Pixmap;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, ExtTextOutW,
    GetTextExtentPoint32W, SelectObject, SetBkColor, SetBkMode, SetTextColor, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, ETO_CLIPPED, ETO_OPAQUE, FF_SWISS, FW_NORMAL, HGDIOBJ,
    OUT_TT_PRECIS, TRANSPARENT,
};

pub(crate) struct TextRenderer;

impl TextRenderer {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn draw_single_line(
        &mut self,
        pixmap: &mut Pixmap,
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
        let clip = (
            x as i32,
            y as i32,
            (x + max_w) as i32,
            (y + font_px * 1.56) as i32,
        );
        draw_gdi_spans(pixmap, &[(text, color)], x, y, font_px, clip);
    }

    pub(crate) fn draw_line_tail(
        &mut self,
        pixmap: &mut Pixmap,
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
        let total_w = measure_spans_width(spans, font_px);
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
        draw_gdi_spans(pixmap, spans, x + offset_x, y, font_px, clip);
        offset_x < 0.0
    }
}

fn measure_spans_width(spans: &[(&str, Rgba)], font_px: f32) -> f32 {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return 0.0;
        }
        let font = create_ui_font(font_px);
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let mut total = 0i32;
        for (text, _) in spans {
            if text.is_empty() {
                continue;
            }
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            if GetTextExtentPoint32W(hdc, &wide, &mut size).as_bool() {
                total += size.cx;
            }
        }
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(hdc);
        total as f32
    }
}

fn draw_gdi_spans(
    pixmap: &mut Pixmap,
    spans: &[(&str, Rgba)],
    start_x: f32,
    y: f32,
    font_px: f32,
    clip: (i32, i32, i32, i32),
) {
    let cw = (clip.2 - clip.0).max(0);
    let ch = (clip.3 - clip.1).max(0);
    if cw <= 0 || ch <= 0 {
        return;
    }
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: cw,
            biHeight: -ch, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return;
        };
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(hdc);
            return;
        }
        let old_bmp = SelectObject(hdc, HGDIOBJ(dib.0));
        let font = create_ui_font(font_px);
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetBkColor(hdc, windows::Win32::Foundation::COLORREF(0));

        let mut cursor_x = start_x.round() as i32 - clip.0;
        let baseline_y = y.round() as i32 - clip.1;
        let dib_slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (cw * ch * 4) as usize);
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;

        for &(text, color) in spans {
            if text.is_empty() || color.3 == 0 {
                continue;
            }
            dib_slice.fill(0);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
            let _ = SetTextColor(hdc, windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
            let clip_rect = RECT {
                left: 0,
                top: 0,
                right: cw,
                bottom: ch,
            };
            let _ = ExtTextOutW(
                hdc,
                cursor_x,
                baseline_y,
                ETO_OPAQUE,
                Some(&clip_rect),
                PCWSTR(wide.as_ptr()),
                wide.len() as u32,
                None,
            );
            // Redraw transparent over black-cleared DIB for crisp anti-aliased luminance.
            dib_slice.fill(0);
            let _ = ExtTextOutW(
                hdc,
                cursor_x,
                baseline_y,
                ETO_CLIPPED,
                Some(&clip_rect),
                PCWSTR(wide.as_ptr()),
                wide.len() as u32,
                None,
            );

            let dst = pixmap.data_mut();
            let base_a = color.3 as u32;
            for dy in 0..ch {
                let py = clip.1 + dy;
                if py < 0 || py >= ph {
                    continue;
                }
                for dx in 0..cw {
                    let px = clip.0 + dx;
                    if px < 0 || px >= pw {
                        continue;
                    }
                    let src_off = ((dy * cw + dx) * 4) as usize;
                    let cov = dib_slice[src_off]
                        .max(dib_slice[src_off + 1])
                        .max(dib_slice[src_off + 2]) as u32;
                    if cov == 0 {
                        continue;
                    }
                    let a = (cov * base_a + 127) / 255;
                    if a == 0 {
                        continue;
                    }
                    let sr = color.0 as u32 * a / 255;
                    let sg = color.1 as u32 * a / 255;
                    let sb = color.2 as u32 * a / 255;
                    let inv = 255 - a;
                    let dst_off = ((py * pw + px) * 4) as usize;
                    dst[dst_off] = (sr + dst[dst_off] as u32 * inv / 255) as u8;
                    dst[dst_off + 1] = (sg + dst[dst_off + 1] as u32 * inv / 255) as u8;
                    dst[dst_off + 2] = (sb + dst[dst_off + 2] as u32 * inv / 255) as u8;
                    dst[dst_off + 3] = (a + dst[dst_off + 3] as u32 * inv / 255) as u8;
                }
            }
            cursor_x += size.cx;
        }

        SelectObject(hdc, old_font);
        SelectObject(hdc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(hdc);
    }
}

unsafe fn create_ui_font(font_px: f32) -> windows::Win32::Graphics::Gdi::HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    CreateFontW(
        -(font_px.round() as i32),
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_TT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(face.as_ptr()),
    )
}
