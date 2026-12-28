// SPDX-License-Identifier: Apache-2.0
//! UpdateLayeredWindow presenter — CPU present of premultiplied BGRA.
//!
//! Push-mode GDI: no swapchain, no device-lost states, immune to DWM
//! occlusion throttling, works over RDP. The DIB section is reused and only
//! recreated when the frame size changes (DPI/style switch).

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use super::present::{Frame, Present, PresentError};
use super::window_win32::HudWindow;

struct Dib {
    memdc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    size: (u32, u32),
}

// The DIB is only touched from the render thread; raw pointers block the
// auto-impl, so assert the single-thread ownership contract here.
unsafe impl Send for Dib {}

impl Dib {
    fn new(size: (u32, u32)) -> Result<Self, PresentError> {
        let (w, h) = size;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err(PresentError(format!("bad dib size {w}x{h}")));
        }
        unsafe {
            let screen = GetDC(None);
            let memdc = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let created = CreateDIBSection(Some(memdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
            ReleaseDC(None, screen);
            let bitmap = match created {
                Ok(b) if !bits.is_null() => b,
                Ok(_) => {
                    let _ = DeleteDC(memdc);
                    return Err(PresentError("CreateDIBSection: null bits".into()));
                }
                Err(error) => {
                    let _ = DeleteDC(memdc);
                    return Err(PresentError(format!("CreateDIBSection: {error}")));
                }
            };
            let old = SelectObject(memdc, bitmap.into());
            Ok(Self {
                memdc,
                bitmap,
                old,
                bits: bits as *mut u8,
                size,
            })
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.memdc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.memdc);
        }
    }
}

pub(crate) struct UlwPresenter {
    window: HudWindow,
    dib: Option<Dib>,
}

impl UlwPresenter {
    pub(crate) fn new(window: HudWindow) -> Self {
        Self { window, dib: None }
    }

    pub(crate) fn reset_surface(&mut self) {
        self.dib = None;
    }

    pub(crate) fn window(&self) -> &HudWindow {
        &self.window
    }
}

impl Present for UlwPresenter {
    fn commit(&mut self, frame: &Frame<'_>) -> Result<(), PresentError> {
        let (w, h) = frame.size_px;
        let need = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PresentError("frame size overflow".into()))?;
        if frame.bgra_premul.len() < need {
            return Err(PresentError(format!(
                "frame buffer {} < needed {need}",
                frame.bgra_premul.len()
            )));
        }
        if self.dib.as_ref().map(|d| d.size) != Some(frame.size_px) {
            self.dib = Some(Dib::new(frame.size_px)?);
        }
        let Some(dib) = self.dib.as_ref() else {
            return Err(PresentError("dib missing after ensure".into()));
        };
        unsafe {
            std::ptr::copy_nonoverlapping(frame.bgra_premul.as_ptr(), dib.bits, need);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let dst = frame.origin_px.map(|(x, y)| POINT { x, y });
            let src = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: w as i32,
                cy: h as i32,
            };
            UpdateLayeredWindow(
                self.window.hwnd(),
                None,
                dst.as_ref().map(|point| point as *const POINT),
                Some(&size),
                Some(dib.memdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .map_err(|error| PresentError(format!("UpdateLayeredWindow: {error}")))
        }
    }
}
