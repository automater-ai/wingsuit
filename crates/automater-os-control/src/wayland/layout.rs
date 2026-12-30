// SPDX-License-Identifier: Apache-2.0
//! The portal can grant an entire desktop as a single "monitor". All
//! coordinates below are logical. An ambiguous layout must never fall back
//! to sharing the whole stream.

use super::coordinates::Desktop;
use automater_std::err::{bail, Context, Result};
use automater_wingsuit_core::Rect;

pub(super) const CHANGED: &str = "The screen layout changed. Stop sharing, then choose a screen again.";
const UNKNOWN: &str = "Lite cannot isolate one screen. Share a single monitor or disconnect the extra displays.";

/// A snapshot from GTK. Identity is opaque and used only to detect a replaced
/// output. It never leaves the local driver.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WaylandMonitor {
    pub identity: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: i32,
}

impl WaylandMonitor {
    fn valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.scale > 0
            && self.x.checked_add(self.width).is_some() && self.y.checked_add(self.height).is_some()
    }
}

pub(super) fn layout(monitors: Option<Vec<WaylandMonitor>>) -> Result<Vec<WaylandMonitor>> {
    let mut monitors = monitors.context(UNKNOWN)?;
    if monitors.is_empty() || !monitors.iter().all(WaylandMonitor::valid) { bail!(UNKNOWN) }
    monitors.sort_by_key(|m| (m.y, m.x));
    Ok(monitors)
}

/// A stream confined by the desktop needs no transformation. On a unified
/// desktop require a second, explicit local choice, then keep the same crop
/// for every picture and absolute input event until the grant ends.
pub(super) fn select(
    monitors: &[WaylandMonitor], size: (i32, i32), position: Option<(i32, i32)>,
    desktop: Desktop, choose: impl FnOnce() -> Option<usize>,
) -> Result<Rect> {
    let (width, height) = size;
    if monitors.is_empty() || width <= 0 || height <= 0 { bail!(UNKNOWN) }
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for (i, m) in monitors.iter().enumerate() {
        if !m.valid() { bail!(UNKNOWN) }
        if monitors[..i].iter().any(|other| {
            m.x < other.x + other.width && other.x < m.x + m.width
                && m.y < other.y + other.height && other.y < m.y + m.height
        }) { bail!(UNKNOWN) }
        left = left.min(m.x);
        top = top.min(m.y);
        right = right.max(m.x + m.width);
        bottom = bottom.max(m.y + m.height);
    }
    if monitors.iter().any(|m| (m.width, m.height) == size && position.is_none_or(|p| p == (m.x, m.y))) {
        return Ok(Rect { x: 0, y: 0, width: width as u32, height: height as u32 });
    }
    // KWin requests its workspace stream at scale 1. The capture pipeline
    // independently requires these exact input caps before cropping. Never
    // infer fractional boundaries from the rounded GTK scale.
    if monitors.len() < 2 || right.checked_sub(left) != Some(width) || bottom.checked_sub(top) != Some(height)
        || position.is_some_and(|p| p != (left, top))
        || (desktop != Desktop::KWin && monitors.iter().any(|m| m.scale != 1))
    {
        bail!(UNKNOWN);
    }
    let index = choose().context("No monitor selected. Nothing was shared with the planner.")?;
    let m = monitors.get(index).context(UNKNOWN)?;
    Ok(Rect { x: m.x - left, y: m.y - top, width: m.width as u32, height: m.height as u32 })
}

pub(super) fn point(area: Rect, x: i32, y: i32) -> Result<(i32, i32)> {
    if x < 0 || y < 0 || x as u32 >= area.width || y as u32 >= area.height {
        bail!("That point is outside the shared screen.");
    }
    Ok((area.x + x, area.y + y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(x: i32, y: i32, width: i32, height: i32) -> WaylandMonitor {
        WaylandMonitor { identity: 1, x, y, width, height, scale: 1 }
    }

    #[test]
    fn a_single_portal_monitor_uses_stream_relative_coordinates() {
        let screens = [output(0, 0, 1280, 800), output(1280, 0, 1040, 720)];
        let area = select(&screens, (1040, 720), Some((1280, 0)), Desktop::Other, || panic!("already picked")).unwrap();
        assert_eq!(point(area, 0, 0).unwrap(), (0, 0));
        assert_eq!(point(area, 1039, 719).unwrap(), (1039, 719));
        assert!(select(&screens, (1040, 720), Some((0, 0)), Desktop::Other, || Some(0)).is_err());
    }

    #[test]
    fn composite_stream_needs_a_choice_and_maps_only_that_screen() {
        let screens = [output(0, 0, 1040, 720), output(1040, 0, 1040, 720)];
        let pick = |index| select(&screens, (2080, 720), None, Desktop::Other, || index);
        assert!(pick(None).is_err());
        assert!(pick(Some(2)).is_err());
        let left = pick(Some(0)).unwrap();
        let right = pick(Some(1)).unwrap();
        assert_eq!(point(left, 350, 470).unwrap(), (350, 470));
        assert_eq!(point(right, 350, 470).unwrap(), (1390, 470));
        for area in [left, right] {
            assert!(point(area, -1, 0).is_err());
            assert!(point(area, 1040, 0).is_err());
            assert!(point(area, 0, 720).is_err());
        }
    }

    #[test]
    fn kwin_workspace_uses_logical_bounds_even_when_gtk_rounds_both_scales_up() {
        let screens = [
            WaylandMonitor { scale: 2, ..output(0, 0, 1536, 960) },
            WaylandMonitor { scale: 2, ..output(1536, 0, 1280, 800) },
        ];
        assert!(select(&screens, (2816, 960), None, Desktop::Other, || Some(1)).is_err());
        let right = select(&screens, (2816, 960), None, Desktop::KWin, || Some(1)).unwrap();
        assert_eq!(point(right, 350, 470).unwrap(), (1886, 470));
        assert!(point(right, 1280, 0).is_err());
        assert!(select(&screens, (2816, 960), None, Desktop::KWin, || None).is_err());
        assert!(select(&screens, (3840, 1200), None, Desktop::KWin, || Some(0)).is_err());
    }

    #[test]
    fn geometry_handles_vertical_offsets_and_rejects_ambiguous_bounds() {
        let screens = [output(0, -900, 1600, 900), output(0, 0, 1280, 800)];
        let area = select(&screens, (1600, 1700), Some((0, -900)), Desktop::Other, || Some(1)).unwrap();
        assert_eq!(point(area, 10, 0).unwrap(), (10, 900));
        assert!(select(&screens, (1600, 1699), None, Desktop::Other, || Some(0)).is_err());
        assert!(select(&screens, (1600, 1700), Some((1, 0)), Desktop::Other, || Some(1)).is_err());
        assert!(select(&[screens[0], screens[0]], (1600, 900), None, Desktop::Other, || Some(0)).is_err());
        let scaled = WaylandMonitor { scale: 2, ..screens[0] };
        assert!(select(&[scaled, screens[1]], (1600, 1700), None, Desktop::Other, || Some(0)).is_err());
        assert!(layout(None).is_err());
        assert!(layout(Some(vec![])).is_err());
        assert!(layout(Some(vec![output(i32::MAX, 0, 1, 1)])).is_err());
    }
}
