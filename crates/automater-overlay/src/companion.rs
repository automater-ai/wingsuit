// SPDX-License-Identifier: Apache-2.0
//! 8-state animated **Wingsuit Glider** companion cursor with damped-spring
//! motion, banking angle, slipstream comet trail, audio RMS rings, and click ripples.

use automater_json::{JsonDeserialize, JsonSerialize};
use std::collections::VecDeque;

pub const TRAIL_CAP: usize = 16;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum CompanionState {
    #[default]
    Idle,
    Listening,
    Thinking,
    Working,
    Guiding,
    Confirming,
    Paused,
    Done,
    Error,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct WingsuitGlider {
    pub state: CompanionState,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub target_x: f32,
    pub target_y: f32,
    pub bank_rad: f32,
    pub audio_rms: f32,
    pub label: Option<String>,
    pub exclude_from_capture: bool,
    pub trail: VecDeque<(f32, f32)>,
}

impl Default for WingsuitGlider {
    fn default() -> Self {
        Self {
            state: CompanionState::Idle,
            x: 0.0,
            y: 0.0,
            vx: 0.0,
            vy: 0.0,
            target_x: 0.0,
            target_y: 0.0,
            bank_rad: 0.0,
            audio_rms: 0.0,
            label: None,
            exclude_from_capture: true,
            trail: VecDeque::with_capacity(TRAIL_CAP),
        }
    }
}

impl WingsuitGlider {
    pub fn fly_to(&mut self, tx: f32, ty: f32, state: CompanionState, label: Option<String>) {
        self.target_x = tx;
        self.target_y = ty;
        self.state = state;
        self.label = label;
    }

    /// Advances critically damped spring flight by `dt_secs` (e.g. `1.0 / 60.0`).
    pub fn step(&mut self, dt_secs: f32) {
        let dt = dt_secs.clamp(0.001, 0.05);
        let stiffness = 180.0_f32;
        let damping = 24.0_f32;
        let ax = (self.target_x - self.x) * stiffness - self.vx * damping;
        let ay = (self.target_y - self.y) * stiffness - self.vy * damping;
        self.vx += ax * dt;
        self.vy += ay * dt;
        self.x += self.vx * dt;
        self.y += self.vy * dt;
        self.bank_rad = (self.vx / 900.0).clamp(-0.45, 0.45);
        if self.trail.len() >= TRAIL_CAP {
            self.trail.pop_front();
        }
        self.trail.push_back((self.x, self.y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glider_converges_smoothly_to_target_and_excludes_capture_by_default() {
        let mut glider = WingsuitGlider::default();
        assert!(glider.exclude_from_capture);
        glider.fly_to(400.0, 300.0, CompanionState::Working, Some("Click Search".into()));
        for _ in 0..90 {
            glider.step(1.0 / 60.0);
        }
        assert!((glider.x - 400.0).abs() < 2.0);
        assert!((glider.y - 300.0).abs() < 2.0);
    }
}
