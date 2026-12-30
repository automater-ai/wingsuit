// SPDX-License-Identifier: Apache-2.0
//! Rootless XWayland can read its clients, but has no image of the Wayland desktop.
//! Leave everything outside the checked, exposed client areas black.

use crate::{linux_tree::uncovered, picked_app::Layer};
use automater_std::err::{bail, Result};
use automater_wingsuit_core::Rect;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt as _, GetImageReply, ImageFormat, ImageOrder},
};

#[derive(PartialEq)]
pub(crate) struct Source {
    window: u32,
    pid: u32,
    place: Rect,
    exposed: Vec<Rect>,
}

impl Source {
    /// Called only for apps that answered the accessibility check. Even with an answer,
    /// two clients sharing a frame cannot tell us which one the person sees.
    pub(crate) fn checked(layers: &[Layer], i: usize, place: Rect, seen: Vec<Rect>) -> Option<Self> {
        let layer = &layers[i];
        let (window, pid) = (layer.client?, layer.pid?);
        if pid == std::process::id() || !layer.is_solid || layers.iter().filter(|l| l.outer == layer.outer).count() != 1 {
            return None;
        }
        // The password check already subtracted solid windows. Exclude translucent
        // overlays too, since reading a client directly would see through them.
        let over = layers[i + 1..].iter().filter(|above| !above.is_solid);
        let exposed = over.flat_map(|above| &above.parts).fold(seen, uncovered);
        (!exposed.is_empty()).then_some(Self { window, pid, place, exposed })
    }
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = (a.x + a.width as i32).min(b.x + b.width as i32);
    let bottom = (a.y + a.height as i32).min(b.y + b.height as i32);
    (right > x && bottom > y).then(|| Rect { x, y, width: (right - x) as u32, height: (bottom - y) as u32 })
}

pub(crate) fn capture(conn: &impl Connection, width: u32, height: u32, sources: &[Source]) -> Result<Vec<u8>> {
    if conn.setup().image_byte_order != ImageOrder::LSB_FIRST {
        bail!("unsupported XWayland image order");
    }
    assemble(width, height, sources, |window, part| {
        let image = conn.get_image(
            ImageFormat::Z_PIXMAP, window, part.x.try_into()?, part.y.try_into()?,
            part.width.try_into()?, part.height.try_into()?, !0,
        )?;
        Ok(image.reply()?)
    })
}

fn assemble(
    width: u32,
    height: u32,
    sources: &[Source],
    mut read: impl FnMut(u32, Rect) -> Result<GetImageReply>,
) -> Result<Vec<u8>> {
    let screen = Rect { x: 0, y: 0, width, height };
    // Bound both the allocation and the number of round trips for complex window shapes.
    if u64::from(width) * u64::from(height) > 8192 * 8192 || sources.is_empty() {
        bail!("no usable XWayland display");
    }
    let mut rgba = vec![0; width as usize * height as usize * 4];
    for alpha in rgba.iter_mut().skip(3).step_by(4) {
        *alpha = 255;
    }
    let mut requests = 0;
    for source in sources {
        let Some(inside) = intersection(screen, source.place) else { continue };
        for &area in &source.exposed {
            let Some(part) = intersection(inside, area) else { continue };
            requests += 1;
            if requests > 256 {
                bail!("too many XWayland window fragments");
            }
            let image = read(source.window, Rect { x: part.x - source.place.x, y: part.y - source.place.y, ..part })?;
            let stride = part.width as usize * 4;
            if !matches!(image.depth, 24 | 32) || image.data.len() != stride * part.height as usize {
                bail!("unsupported XWayland client image");
            }
            for (row, pixels) in image.data.chunks_exact(stride).enumerate() {
                let start = ((part.y as usize + row) * width as usize + part.x as usize) * 4;
                let line = &mut rgba[start..start + stride];
                for (src, dst) in pixels.chunks_exact(4).zip(line.chunks_exact_mut(4)) {
                    // A transparent pixel may still have RGB data in the client's buffer.
                    if image.depth == 24 || src[3] == 255 {
                        dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
                    }
                }
            }
        }
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unambiguous_app_can_supply_pixels_and_overlays_stay_out() {
        let place = Rect { x: 0, y: 0, width: 12, height: 8 };
        let cover = Rect { x: 4, width: 8, ..place };
        let mut layers = [
            Layer { outer: 5, client: Some(7), pid: Some(std::process::id().wrapping_add(1)), parts: vec![place], is_solid: true },
            Layer { outer: 6, client: None, pid: None, parts: vec![cover], is_solid: false },
        ];
        let checked = |layers: &[Layer]| Source::checked(layers, 0, place, vec![place]);
        let source = checked(&layers).unwrap();
        assert_eq!(source.exposed, vec![Rect { width: 4, ..place }]);
        assert!(Source::checked(&layers, 1, place, vec![cover]).is_none());
        layers[1].outer = 5;
        assert!(checked(&layers).is_none());
        layers[1].outer = 6;
        layers[0].pid = Some(std::process::id());
        assert!(checked(&layers).is_none());
        layers[0].pid = None;
        assert!(checked(&layers).is_none());
    }

    #[test]
    fn only_the_exposed_client_pixels_are_read_and_keep_their_screen_coordinates() {
        let left = Rect { x: -1, y: 1, width: 5, height: 2 };
        let right = Rect { x: 3, y: 1, width: 3, height: 1 };
        let sources = [
            Source { window: 7, pid: 10, place: left, exposed: vec![Rect { width: 3, ..left }] },
            Source { window: 8, pid: 11, place: right, exposed: vec![right] },
        ];
        let pixels = assemble(5, 3, &sources, |window, part| {
            if window == 7 {
                assert_eq!(part, Rect { x: 1, y: 0, width: 2, height: 2 });
                Ok(GetImageReply { depth: 24, data: [1, 2, 3, 0].repeat(4), ..Default::default() })
            } else {
                assert_eq!(part, Rect { x: 0, y: 0, width: 2, height: 1 });
                Ok(GetImageReply { depth: 32, data: vec![5, 6, 7, 0, 8, 9, 10, 255], ..Default::default() })
            }
        }).unwrap();
        let black = [0, 0, 0, 255];
        let lit = [3, 2, 1, 255];
        assert_eq!(pixels, [
            black, black, black, black, black,
            lit, lit, black, black, [10, 9, 8, 255],
            lit, lit, black, black, black,
        ].concat());
    }

    #[test]
    fn a_lost_window_or_short_reply_never_publishes_a_partial_frame() {
        let place = Rect { x: 0, y: 0, width: 2, height: 2 };
        let sources = [Source { window: 7, pid: 10, place, exposed: vec![place] }];
        assert!(assemble(2, 2, &sources, |_, _| bail!("window closed")).is_err());
        assert!(assemble(2, 2, &sources, |_, _| {
            Ok(GetImageReply { depth: 24, data: vec![0; 12], ..Default::default() })
        }).is_err());
    }
}
