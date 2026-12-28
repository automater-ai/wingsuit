// SPDX-License-Identifier: Apache-2.0
//! Anchored **Confirmation Countdown Pill** state machine.
//!
//! Security invariants:
//! - Rejects synthetic events stamped with [`WINGSUIT_EVENT_TAG`] so the agent
//!   can never self-approve its own confirmation dialog.
//! - Enforces a minimum **500 ms settle window** (`DEFAULT_SETTLE_MS`) after
//!   appearance before accepting any click.
//! - Pauses the countdown while the user hovers the pill.

use automater_json::{JsonDeserialize, JsonSerialize};

pub const WINGSUIT_EVENT_TAG: u64 = 0x5749_4E47_5355_4954; // "WINGSUIT"
pub const DEFAULT_SETTLE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum ConfirmDecision {
    Pending,
    Approved,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ConfirmPill {
    pub confirm_id: String,
    pub summary: String,
    pub reason: String,
    pub remaining_ms: u64,
    pub elapsed_ms: u64,
    pub settle_ms: u64,
    pub hovered: bool,
    pub decision: ConfirmDecision,
}

impl ConfirmPill {
    pub fn new(
        confirm_id: impl Into<String>,
        summary: impl Into<String>,
        reason: impl Into<String>,
        timeout_secs: u64,
    ) -> Self {
        Self {
            confirm_id: confirm_id.into(),
            summary: summary.into(),
            reason: reason.into(),
            remaining_ms: timeout_secs.clamp(1, 60) * 1_000,
            elapsed_ms: 0,
            settle_ms: DEFAULT_SETTLE_MS,
            hovered: false,
            decision: ConfirmDecision::Pending,
        }
    }

    pub fn tick(&mut self, dt_ms: u64) -> ConfirmDecision {
        if self.decision != ConfirmDecision::Pending {
            return self.decision;
        }
        self.elapsed_ms = self.elapsed_ms.saturating_add(dt_ms);
        if !self.hovered {
            self.remaining_ms = self.remaining_ms.saturating_sub(dt_ms);
            if self.remaining_ms == 0 {
                // Fail-closed: no answer means no (timeout cancels).
                self.decision = ConfirmDecision::TimedOut;
            }
        }
        self.decision
    }

    /// Processes a user click on `Allow Now` (`approve = true`) or `Cancel` (`approve = false`).
    /// Drops clicks carrying [`WINGSUIT_EVENT_TAG`] or arriving during the 500 ms settle window.
    pub fn handle_click(&mut self, approve: bool, event_tag: Option<u64>) -> bool {
        if self.decision != ConfirmDecision::Pending {
            return false;
        }
        if event_tag == Some(WINGSUIT_EVENT_TAG) {
            return false;
        }
        if approve && self.elapsed_ms < self.settle_ms {
            return false;
        }
        self.decision = if approve {
            ConfirmDecision::Approved
        } else {
            ConfirmDecision::Cancelled
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_synthetic_self_approval_and_early_settle_clicks() {
        let mut pill = ConfirmPill::new("c1", "Send Email", "irreversible", 10);
        // Synthetic click always rejected.
        assert!(!pill.handle_click(true, Some(WINGSUIT_EVENT_TAG)));
        // Human click before 500ms settle window rejected for Approve, allowed for Cancel.
        pill.tick(200);
        assert!(!pill.handle_click(true, None));
        assert_eq!(pill.decision, ConfirmDecision::Pending);

        // Hover pauses countdown, then settle completes -> human approve succeeds.
        pill.hovered = true;
        pill.tick(400);
        assert_eq!(pill.remaining_ms, 9_800);
        assert!(pill.handle_click(true, None));
        assert_eq!(pill.decision, ConfirmDecision::Approved);
    }

    #[test]
    fn timeout_fails_closed() {
        let mut pill = ConfirmPill::new("c2", "Delete File", "irreversible", 1);
        assert_eq!(pill.tick(1_000), ConfirmDecision::TimedOut);
    }
}
