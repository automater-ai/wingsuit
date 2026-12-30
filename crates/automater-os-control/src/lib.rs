// SPDX-License-Identifier: Apache-2.0
//! Cross-platform `LocalDesktopTarget` for **Automater Wingsuit**.
//!
//! Provides fail-closed Private-mode [`FrameGuard`], cross-OS pixel-level
//! password blackout ([`blackout_rgba_rects`]), detached-display black-frame
//! detection ([`is_all_black_rgba`]), [`ReadinessReport`] diagnostics, secret
//! redaction, and the [`PlatformDriver`] seam for Windows, macOS, and Linux.

mod accessibility;
mod background;
pub mod driver;
#[cfg(any(windows, target_os = "linux", test))]
mod held;
#[cfg(target_os = "linux")]
mod linux_keys;
#[cfg(any(target_os = "linux", test))]
mod linux_tree;
#[cfg(any(target_os = "macos", test))]
mod mac_input;
#[cfg(any(target_os = "macos", test))]
mod mac_tree;
pub mod native_driver;
mod picked_app;
pub mod platforms;
pub mod privacy;
#[cfg(target_os = "linux")]
mod xwayland;

pub use accessibility::{accessibility_on, turn_on_accessibility};
pub use background::BackgroundApp;
pub use picked_app::{count_as_app, APP_OUT_OF_REACH, MINI_IN_THE_WAY};
pub use driver::{
    encode_rgba_to_jpeg, LocalDesktopTarget, MockPlatformDriver, PlatformDriver, RawFrame, PICTURE_HELD,
};
#[cfg(target_os = "macos")]
pub use mac_input::escape_is_down;
#[cfg(target_os = "linux")]
pub use linux_keys::escape_is_down;
pub use native_driver::{
    decode_png_to_rgba, normalize_xdotool_chord, parse_linux_proc_starttime, probe_live_readiness,
    process_identity, read_linux_process_identity, NativePlatformDriver,
};
pub use platforms::{
    is_all_black_rgba, HostOs, PermissionReadiness, ReadinessReport, MAC_INPUT_NOT_ALLOWED,
};
pub use privacy::{blackout_rgba_rects, redact_secrets, FrameGuard, ProcessIdentity};

/// Whether this app may press things and read their names. Only a Mac has a permission for it,
/// and shows its own question about it the first time.
pub fn input_allowed() -> bool {
    #[cfg(target_os = "macos")]
    return mac_input::input_allowed();
    #[cfg(not(target_os = "macos"))]
    true
}
