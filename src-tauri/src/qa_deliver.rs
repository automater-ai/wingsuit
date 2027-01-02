// SPDX-License-Identifier: MPL-2.0
//! Re-exports the shared safety-fenced native Q&A answer delivery engine from
//! `automater-os-control` so Mini, Lite, and Core use one single implementation.
pub use automater_os_control::qa_deliver::*;
