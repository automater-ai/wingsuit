// SPDX-License-Identifier: Apache-2.0
//! Cross-platform OS readiness checks, black-frame detection (generalized from
//! `apps/companion/native/automater-controld/src/black_frame.rs`), and native
//! host diagnostics (`readiness.json`) for Windows, macOS, and Linux.

use automater_json::{JsonDeserialize, JsonSerialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum HostOs {
    Windows,
    Macos,
    Linux,
}

impl HostOs {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Self::Linux
        }
    }
}

/// The driver's error while macOS does not let this app send input. Nothing was done then.
pub const MAC_INPUT_NOT_ALLOWED: &str = "macOS does not let this app use the mouse and keyboard yet. \
     Allow it in System Settings > Privacy & Security > Accessibility, then try again.";

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct PermissionReadiness {
    pub screen_capture: bool,
    pub accessibility: bool,
    pub microphone: bool,
    pub input_monitoring: bool,
    pub elevated_foreground_blocked: bool,
}

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ReadinessReport {
    pub os: HostOs,
    pub ready: bool,
    pub permissions: PermissionReadiness,
    pub problems: Vec<String>,
    pub overlay_capture_excluded: bool,
    pub pixel_password_blackout: bool,
}

impl ReadinessReport {
    pub fn evaluate(os: HostOs, perms: PermissionReadiness) -> Self {
        let mut problems = Vec::new();
        if !perms.screen_capture {
            problems.push(match os {
                HostOs::Macos => "Enable Screen & System Audio Recording for Automater in System Settings > Privacy & Security, then Quit & Reopen.".into(),
                HostOs::Linux => "Grant ScreenCast portal permission or verify X11 DISPLAY access.".into(),
                HostOs::Windows => "Display capture unavailable (session may be detached or locked).".into(),
            });
        }
        if !perms.accessibility {
            problems.push(match os {
                HostOs::Macos => "Enable Accessibility (or System & App Protection Override on macOS 27.3+) in System Settings > Privacy & Security.".into(),
                HostOs::Linux => "Enable AT-SPI2 accessibility bus (`at-spi2-core`).".into(),
                HostOs::Windows => "Windows UI Automation unavailable for current desktop session.".into(),
            });
        }
        if !perms.microphone {
            problems.push("Grant Microphone permission for push-to-talk and Live mode.".into());
        }
        if perms.elevated_foreground_blocked {
            problems.push("Foreground window is elevated (UIPI): Drive mode paused so 2x Esc stays reliable.".into());
        }
        Self {
            os,
            ready: problems.is_empty(),
            permissions: perms,
            problems,
            overlay_capture_excluded: true,
            pixel_password_blackout: true,
        }
    }
}

/// Samples an RGBA8888 frame to detect an all-black / detached-display capture
/// (e.g., locked RDP session) so Wingsuit never plans clicks against blank frames.
pub fn is_all_black_rgba(rgba: &[u8], width: u32, height: u32) -> bool {
    let total_pixels = (width as usize).saturating_mul(height as usize);
    if total_pixels == 0 || rgba.len() < total_pixels * 4 {
        return true;
    }
    let stride = (total_pixels / 256).max(1);
    for px in (0..total_pixels).step_by(stride) {
        let i = px * 4;
        if rgba[i] > 2 || rgba[i + 1] > 2 || rgba[i + 2] > 2 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_black_detached_frames_and_builds_readiness_diagnostics() {
        let black = vec![0u8; 32 * 32 * 4];
        assert!(is_all_black_rgba(&black, 32, 32));

        let mut lit = black;
        lit[64] = 120;
        assert!(!is_all_black_rgba(&lit, 32, 32));

        let report = ReadinessReport::evaluate(
            HostOs::Windows,
            PermissionReadiness {
                screen_capture: true,
                accessibility: true,
                microphone: true,
                input_monitoring: true,
                elevated_foreground_blocked: false,
            },
        );
        assert!(report.ready);
        assert!(report.pixel_password_blackout);
    }
}
