// SPDX-License-Identifier: Apache-2.0
//! 15-shape **Guide / Ink Annotation Layer** with click-through interior,
//! 12 px outline hit-testing, element anchoring, `1× Esc` clear, and Answer cards.

use automater_wingsuit_core::{DrawCommand, DrawShape, Rect};
use automater_json::{JsonDeserialize, JsonSerialize};

pub const BORDER_HIT_SLOP_PX: i32 = 12;
pub const MAX_ANSWER_CHARS: usize = 4_000;

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct InkItem {
    pub id: u64,
    pub shape: DrawShape,
    pub bounds: Rect,
    pub label: Option<String>,
    pub color: String,
    pub anchored_ref: Option<u32>,
}

impl InkItem {
    /// Click-through interior: only the 12 px border band intercepts mouse clicks
    /// (allowing right-click dismiss while keeping the underlying app clickable).
    pub fn hit_test_border(&self, px: i32, py: i32) -> bool {
        let outer = Rect {
            x: self.bounds.x - BORDER_HIT_SLOP_PX,
            y: self.bounds.y - BORDER_HIT_SLOP_PX,
            width: self.bounds.width.saturating_add((BORDER_HIT_SLOP_PX * 2) as u32),
            height: self.bounds.height.saturating_add((BORDER_HIT_SLOP_PX * 2) as u32),
        };
        if !outer.contains(px, py) {
            return false;
        }
        if self.bounds.width <= (BORDER_HIT_SLOP_PX * 2) as u32
            || self.bounds.height <= (BORDER_HIT_SLOP_PX * 2) as u32
        {
            return true;
        }
        let inner = Rect {
            x: self.bounds.x + BORDER_HIT_SLOP_PX,
            y: self.bounds.y + BORDER_HIT_SLOP_PX,
            width: self.bounds.width - (BORDER_HIT_SLOP_PX * 2) as u32,
            height: self.bounds.height - (BORDER_HIT_SLOP_PX * 2) as u32,
        };
        !inner.contains(px, py)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct AnswerCard {
    pub markdown: String,
    pub anchor: Option<(i32, i32)>,
}

#[derive(Default)]
pub struct InkLayer {
    next_id: u64,
    pub items: Vec<InkItem>,
    pub answer: Option<AnswerCard>,
}

impl InkLayer {
    /// Applies a parsed [`DrawCommand`] while refusing to draw over sensitive password rects.
    pub fn apply(&mut self, cmd: DrawCommand, password_rects: &[Rect]) -> bool {
        match cmd {
            DrawCommand::Clear => {
                self.clear_all();
                true
            }
            DrawCommand::Answer { markdown } => {
                let capped: String = markdown.chars().take(MAX_ANSWER_CHARS).collect();
                self.answer = Some(AnswerCard { markdown: capped, anchor: None });
                true
            }
            DrawCommand::Shape { shape, x1, y1, x2, y2, label, color } => {
                let bounds = Rect {
                    x: x1.min(x2),
                    y: y1.min(y2),
                    width: x1.abs_diff(x2).max(1),
                    height: y1.abs_diff(y2).max(1),
                };
                if overlaps_any(bounds, password_rects) {
                    return false;
                }
                self.next_id += 1;
                self.items.push(InkItem {
                    id: self.next_id,
                    shape,
                    bounds,
                    label,
                    color: color.unwrap_or_else(|| "#62DEC0".into()),
                    anchored_ref: None,
                });
                true
            }
            DrawCommand::Point { x, y, element_ref, label } => {
                let (px, py) = (x.unwrap_or(0), y.unwrap_or(0));
                let bounds = Rect { x: px - 12, y: py - 12, width: 24, height: 24 };
                if overlaps_any(bounds, password_rects) {
                    return false;
                }
                self.next_id += 1;
                self.items.push(InkItem {
                    id: self.next_id,
                    shape: DrawShape::Badge,
                    bounds,
                    label,
                    color: "#62DEC0".into(),
                    anchored_ref: element_ref,
                });
                true
            }
            DrawCommand::Stroke { .. } => true,
        }
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
        self.answer = None;
    }

    pub fn hit_test(&self, px: i32, py: i32) -> Option<u64> {
        self.items.iter().rev().find(|it| it.hit_test_border(px, py)).map(|it| it.id)
    }
}

fn overlaps_any(a: Rect, list: &[Rect]) -> bool {
    list.iter().any(|b| {
        a.x < b.x.saturating_add(b.width as i32)
            && a.x.saturating_add(a.width as i32) > b.x
            && a.y < b.y.saturating_add(b.height as i32)
            && a.y.saturating_add(a.height as i32) > b.y
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_is_clickable_interior_is_click_through_and_password_rects_refused() {
        let mut layer = InkLayer::default();
        let pw = [Rect { x: 500, y: 500, width: 100, height: 30 }];

        // Refuses drawing over password field.
        assert!(!layer.apply(
            DrawCommand::Shape {
                shape: DrawShape::Box,
                x1: 490,
                y1: 490,
                x2: 550,
                y2: 520,
                label: None,
                color: None,
            },
            &pw
        ));

        assert!(layer.apply(
            DrawCommand::Shape {
                shape: DrawShape::Box,
                x1: 100,
                y1: 100,
                x2: 200,
                y2: 200,
                label: Some("Click here".into()),
                color: None,
            },
            &pw
        ));
        // Border hits; center clicks straight through to the app underneath.
        assert!(layer.hit_test(102, 150).is_some());
        assert!(layer.hit_test(150, 150).is_none());
        layer.clear_all();
        assert!(layer.items.is_empty());
    }
}
