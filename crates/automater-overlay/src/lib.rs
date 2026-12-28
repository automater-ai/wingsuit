// SPDX-License-Identifier: Apache-2.0
//! Cross-platform native overlay scene & `tiny-skia` software rasterizer for **Automater Wingsuit**.

pub mod companion;
pub mod confirm;
pub mod host;
pub mod ink;
pub mod render;

pub use companion::{CompanionState, WingsuitGlider};
pub use confirm::{ConfirmDecision, ConfirmPill, DEFAULT_SETTLE_MS, WINGSUIT_EVENT_TAG};
pub use host::{pixmap_to_win32_bgra, NativeOverlayHostConfig};
pub use ink::{AnswerCard, InkItem, InkLayer, BORDER_HIT_SLOP_PX};
pub use render::{render_overlay_frame, OverlayTheme};
