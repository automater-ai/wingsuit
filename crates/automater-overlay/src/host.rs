// SPDX-License-Identifier: Apache-2.0
//! Native layered-window presentation contract (`UpdateLayeredWindow` BGRA
//! premultiplied pixel conversion + `WDA_EXCLUDEFROMCAPTURE` / `sharingType = .none`).

use automater_image::canvas::Pixmap;
use automater_json::{JsonDeserialize, JsonSerialize};

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct NativeOverlayHostConfig {
    pub exclude_from_capture: bool,
    pub click_through_interior: bool,
    pub non_activating: bool,
    pub topmost: bool,
}

impl Default for NativeOverlayHostConfig {
    fn default() -> Self {
        Self {
            exclude_from_capture: true,
            click_through_interior: true,
            non_activating: true,
            topmost: true,
        }
    }
}

/// Converts a `tiny-skia` premultiplied RGBA8888 [`Pixmap`] into Windows
/// `UpdateLayeredWindow` (`AC_SRC_ALPHA`) premultiplied BGRA8888 bytes.
pub fn pixmap_to_win32_bgra(pixmap: &Pixmap) -> Vec<u8> {
    let src = pixmap.data();
    let mut dst = vec![0u8; src.len()];
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        d[0] = s[2]; // B
        d[1] = s[1]; // G
        d[2] = s[0]; // R
        d[3] = s[3]; // A (already premultiplied by tiny-skia)
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_image::canvas::Color;

    #[test]
    fn converts_rgba_pixmap_to_win32_premultiplied_bgra() {
        let mut pm = Pixmap::new(1, 1).unwrap();
        pm.fill(Color::from_rgba8(0x62, 0xDE, 0xC0, 0xFF));
        let bgra = pixmap_to_win32_bgra(&pm);
        assert_eq!(bgra, vec![0xC0, 0xDE, 0x62, 0xFF]);
    }
}
