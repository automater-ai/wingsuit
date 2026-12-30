// SPDX-License-Identifier: Apache-2.0
//! Monitor grants and screenshots use logical coordinates. Mutter's absolute
//! input path expects pixels in the monitor stream. KWin's workspace stream
//! and pointer both use the logical desktop, even with mixed output scales.
use super::{layout, WaylandMonitor};
use automater_std::{
    dbus::{Connection, Value as V},
    err::{bail, Context, Result},
};

const MUTTER: &str = "org.gnome.Mutter.DisplayConfig";
const UNKNOWN: &str = "Lite cannot verify the shared monitor's scale. Stop sharing and select the monitor again.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Desktop { Mutter, KWin, Other }

impl Desktop {
    pub(super) fn detect(conn: &mut Connection) -> Result<Self> {
        let mut owns = |name: &str| -> Result<bool> {
            let reply = conn.call_method("org.freedesktop.DBus", "/org/freedesktop/DBus",
                "org.freedesktop.DBus", "NameHasOwner", &[V::String(name.into())])?;
            let [V::Bool(owned)] = reply.as_slice() else { bail!(UNKNOWN) };
            Ok(*owned)
        };
        if owns(MUTTER)? { return Ok(Self::Mutter) }
        if owns("org.kde.KWin")? && owns("org.freedesktop.impl.portal.desktop.kde")? {
            return Ok(Self::KWin);
        }
        Ok(Self::Other)
    }
}

/// A GTK scale of 2 can represent 125%, 150%, 175% or 200%. Read the
/// compositor's actual logical scale for the output identified by the grant.
/// Mutter can keep the same serial through a scale change. Check the
/// selected logical monitor again before sending absolute coordinates.
#[derive(Debug, PartialEq)]
pub(super) struct MutterScale {
    serial: u32,
    origin: (i32, i32),
    count: usize,
    factor: f64,
}

impl MutterScale {
    pub(super) fn read(conn: &mut Connection, position: Option<(i32, i32)>, outputs: &[WaylandMonitor]) -> Result<Self> {
        let origin = position.or_else(|| match outputs {
            [only] => Some((only.x, only.y)),
            _ => None,
        }).context(UNKNOWN)?;
        let state = Self::state(conn)?;
        Self::from_state(&state, origin, outputs.len()).context(UNKNOWN)
    }

    fn state(conn: &mut Connection) -> Result<Vec<V>> {
        conn.call_method(MUTTER, "/org/gnome/Mutter/DisplayConfig", MUTTER, "GetCurrentState", &[])
            .context(UNKNOWN)
    }

    fn from_state(reply: &[V], origin: (i32, i32), count: usize) -> Option<Self> {
        let [V::Uint32(serial), _, V::Array(_, monitors), V::Dict(_, _, props)] = reply else { return None };
        if count != monitors.len() { return None }
        let mode = props.iter().find_map(|(k, v)| match k {
            V::String(s) if s == "layout-mode" => Some(v),
            _ => None,
        })?;
        let V::Variant(mode) = mode else { return None };
        let mut selected = None;
        for monitor in monitors {
            let V::Struct(fields) = monitor else { return None };
            let [V::Int32(x), V::Int32(y), V::Double(scale), ..] = fields.as_slice() else { return None };
            if (*x, *y) != origin { continue }
            if selected.is_some() || !(1.0..=8.0).contains(scale) { return None }
            let factor = match mode.as_ref() {
                V::Uint32(1) => *scale, // logical stage
                V::Uint32(2) => 1.0,    // physical stage
                _ => return None,
            };
            selected = Some(Self { serial: *serial, origin, count, factor });
        }
        selected
    }

    pub(super) fn validate(&self, conn: &mut Connection) -> Result<()> {
        let state = Self::state(conn)?;
        if Self::from_state(&state, self.origin, self.count).as_ref() != Some(self) {
            bail!(layout::CHANGED);
        }
        Ok(())
    }

    /// The portal checks absolute events against the logical width and
    /// height, but Mutter interprets them as stream pixels. Anchor at the
    /// closest whole logical point both accept. The remaining motion uses
    /// logical units and stays inside this monitor on both axes.
    pub(super) fn motion(&self, x: i32, y: i32, width: i32, height: i32) -> ((f64, f64), (i32, i32)) {
        let anchor = |point: i32, extent: i32| point.min((f64::from(extent - 1) / self.factor) as i32);
        let a = anchor(x, width);
        let b = anchor(y, height);
        ((f64::from(a) * self.factor, f64::from(b) * self.factor), (x - a, y - b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(mode: u32, second_x: i32, second_scale: f64) -> Vec<V> {
        let output = |x, scale| V::Struct(vec![V::Int32(x), V::Int32(0), V::Double(scale)]);
        vec![V::Uint32(17), V::Array("".into(), vec![]),
            V::Array("".into(), vec![output(0, 1.25), output(second_x, second_scale)]),
            V::Dict("s".into(), "v".into(), vec![
                (V::String("layout-mode".into()), V::Variant(Box::new(V::Uint32(mode)))),
            ])]
    }

    #[test]
    fn mutter_projects_only_the_selected_monitors_local_point() {
        for factor in [1.0, 1.5, 1.7518248558044434, 2.0] {
            let logical = state(1, 1536, factor);
            let left = MutterScale::from_state(&logical, (0, 0), 2).unwrap();
            assert_eq!(left.motion(350, 470, 1536, 960).0, (437.5, 587.5));
            let right = MutterScale::from_state(&logical, (1536, 0), 2).unwrap();
            assert_eq!(right.motion(0, 0, 1280, 1080).0, (0.0, 0.0));
            assert_eq!(right.motion(351, 471, 1280, 1080).0, (351.0 * factor, 471.0 * factor));
        }
        let physical = MutterScale::from_state(&state(2, 1920, 2.0), (1920, 0), 2).unwrap();
        assert_eq!(physical.motion(350, 470, 1920, 1200).0, (350.0, 470.0));
    }

    #[test]
    fn mutter_reaches_the_far_edges_without_an_invalid_absolute_event() {
        for (w, h, scale) in [(1536, 960, 1.25), (1280, 720, 1.5), (1096, 685, 1.7518248558044434), (960, 600, 2.0)] {
            let m = MutterScale::from_state(&state(1, 1536, scale), (1536, 0), 2).unwrap();
            for (x, y) in [(0, 0), (350, 470), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                let ((a, b), (dx, dy)) = m.motion(x, y, w, h);
                assert!(a >= 0.0 && a < f64::from(w) && b >= 0.0 && b < f64::from(h));
                assert!((a / scale + f64::from(dx) - f64::from(x)).abs() < 1e-8);
                assert!((b / scale + f64::from(dy) - f64::from(y)).abs() < 1e-8);
            }
        }
    }

    #[test]
    fn scale_or_position_changes_invalidate_the_mapping_even_with_the_same_serial() {
        let selected = |x, scale| MutterScale::from_state(&state(1, x, scale), (1536, 0), 2);
        let grant = selected(1536, 1.5).unwrap();
        assert_ne!(selected(1536, 1.25).as_ref(), Some(&grant));
        assert_ne!(selected(1280, 1.5).as_ref(), Some(&grant));
    }

    #[test]
    fn missing_ambiguous_and_invalid_scales_are_not_guessed() {
        let read = |mode, x, scale| MutterScale::from_state(&state(mode, x, scale), (1536, 0), 2);
        for scale in [0.0, f64::NAN, f64::INFINITY, -1.5] {
            assert!(read(1, 1536, scale).is_none());
        }
        assert!(read(5, 1536, 1.25).is_none());
        assert!(read(1, 2000, 1.5).is_none());
        assert!(MutterScale::from_state(&state(1, 0, 1.5), (0, 0), 2).is_none());
        assert!(MutterScale::from_state(&state(1, 1536, 1.5), (0, 0), 1).is_none());
    }
}
