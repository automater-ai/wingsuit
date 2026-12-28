// SPDX-License-Identifier: Apache-2.0
//! The dictation pill's style file, shared by the Windows pill
//! ([`crate::native_hud`]) and each host's choice of what the dictation
//! shortcut opens. Cross-platform: a host reads `surface` on every OS.

/// Single source for the style/theme settings file name — `native_hud`
/// reads the same file; only one writer exists per platform.
pub const HUD_STYLE_FILE: &str = "dictation-hud-style.json";

/// What the dictation shortcut opens: `surface` in `HUD_STYLE_FILE`. Absent
/// (every file written before this field) means the Voice mini-app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, automater_json::JsonSerialize, automater_json::JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub enum DictationSurface {
    #[default]
    Mini,
    Hud,
}

impl DictationSurface {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "mini" => Some(Self::Mini),
            "hud" => Some(Self::Hud),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mini => "mini",
            Self::Hud => "hud",
        }
    }
}
