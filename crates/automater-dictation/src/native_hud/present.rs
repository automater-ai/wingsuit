// SPDX-License-Identifier: Apache-2.0
//! Present abstraction — the per-OS seam of the native HUD.
//!
//! The scene/raster core is OS-free; a `Present` impl owns the last mile of
//! putting a premultiplied frame on screen. Windows ships `present_windows`
//! (UpdateLayeredWindow); macOS/Linux providers slot in here when those lanes
//! promote — until then those platforms stay on the legacy webview HUD.

use std::fmt;

/// One frame: premultiplied BGRA pixels plus physical-pixel geometry.
/// `origin_px` is the top-left of the window on the virtual screen; ULW
/// commits position+size+pixels atomically, so moves ride along for free.
/// `None` means LEAVE THE WINDOW WHERE IT IS — required once the widget is
/// user-draggable, or every frame would yank it back to the computed spot.
pub(crate) struct Frame<'a> {
    pub bgra_premul: &'a [u8],
    pub size_px: (u32, u32),
    pub origin_px: Option<(i32, i32)>,
}

#[derive(Debug)]
pub(crate) struct PresentError(pub String);

impl fmt::Display for PresentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) trait Present {
    fn commit(&mut self, frame: &Frame<'_>) -> Result<(), PresentError>;
}
