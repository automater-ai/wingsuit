// SPDX-License-Identifier: Apache-2.0
//! Dictation building blocks with no Automater Core coupling, shared by
//! Automater Lite (`apps/companion`) and Automater Mini (`apps/mini`).
//!
//! - [`audio`]: first-party zero-external-crate audio I/O (WASAPI, CoreAudio, ALSA).
//! - [`native_paste`]: in-process Windows paste, typing and backspaces.
//! - `native_hud` (Windows): the dictation pill, driven through a `HudHost`.
//! - [`hud_style`]: the pill's style file name and the surface it records.
//! - [`history`]: the append-only `dictation-history.jsonl` ledger.
//! - [`owner_lock`]: the machine-wide `dictation-owner.lock` seat.

pub mod audio;
pub mod history;
pub mod hud_style;
#[cfg(windows)]
pub mod native_hud;
pub mod native_paste;
pub mod owner_lock;
