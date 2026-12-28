// SPDX-License-Identifier: Apache-2.0
//! Zero-model, sub-millisecond **Instant Local Command Engine**.
//!
//! Matches high-frequency desktop, browser, routine, and Boss-mode commands in
//! microseconds with zero LLM call, passing them through the exact same
//! [`crate::safety::SafetyGate`] and mode enforcement as planner-generated lines.

use automater_json::{JsonDeserialize, JsonSerialize};
use std::time::{Duration, Instant};

use crate::grammar::{BossVerb, Command, MouseButton};

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum HostPlatform {
    Windows,
    Macos,
    Linux,
}

impl HostPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    pub fn primary_mod(self) -> &'static str {
        match self {
            Self::Macos => "cmd",
            Self::Windows | Self::Linux => "ctrl",
        }
    }
}

#[derive(Clone, Debug)]
pub struct InstantContext {
    pub platform: HostPlatform,
    pub pointer: (i32, i32),
    pub screen_center: (i32, i32),
    pub frontmost_app: Option<String>,
    pub private_mode: bool,
}

impl Default for InstantContext {
    fn default() -> Self {
        Self {
            platform: HostPlatform::Windows,
            pointer: (640, 360),
            screen_center: (640, 360),
            frontmost_app: None,
            private_mode: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstantMatch {
    Commands(Vec<Command>),
    RunRoutine { name: String, explicit: bool },
}

// Native drivers use 120 units per notch, positive down. Keep repeat
// amounts in whole notches until we construct the actual command.
const WHEEL_DELTA: i32 = 120;

#[derive(Clone, Copy, Debug)]
struct LastScroll {
    x: i32,
    y: i32,
    notches: i32,
    at: Instant,
}

#[derive(Default)]
pub struct InstantEngine {
    last_scroll: Option<LastScroll>,
}

const KNOWN_BROWSERS: &[&str] = &[
    "chrome",
    "google chrome",
    "msedge",
    "microsoft edge",
    "edge",
    "firefox",
    "safari",
    "brave",
    "arc",
    "vivaldi",
    "opera",
    "chromium",
    "zen",
];

impl InstantEngine {
    pub fn is_known_browser(app_name: Option<&str>) -> bool {
        let Some(name) = app_name else { return false };
        let lower = name.trim().to_ascii_lowercase();
        KNOWN_BROWSERS.iter().any(|b| lower == *b || lower.contains(b))
    }

    pub fn try_match(&mut self, utterance: &str, ctx: &InstantContext) -> Option<InstantMatch> {
        let trimmed = utterance.trim();
        if trimmed.is_empty() {
            return None;
        }
        let cleaned = trimmed.trim_end_matches(|c| c == '.' || c == '!' || c == '?').trim();
        let lower = cleaned.to_ascii_lowercase();
        let modifier = ctx.platform.primary_mod();

        // 1. Saved routine trigger (`run <name>`)
        if let Some(rest) = lower.strip_prefix("run ") {
            let name = rest.trim();
            if !name.is_empty() {
                return Some(InstantMatch::RunRoutine {
                    name: name.to_string(),
                    explicit: false,
                });
            }
        }

        // 2. Boss AI-Fleet instant commands
        match lower.as_str() {
            "show dots"
            | "list agents"
            | "which ais are waiting"
            | "show waiting agents"
            | "which ais need me"
            | "check my ais"
            | "status of my ais"
            | "ai status" => {
                return Some(InstantMatch::Commands(vec![Command::Boss(
                    BossVerb::ListAgents {
                        filter: if lower.contains("waiting") {
                            Some("waiting".into())
                        } else {
                            None
                        },
                    },
                )]));
            }
            _ => {}
        }

        // 3. Repeat scroll (`again` / `a little more`) within 15 s
        if matches!(lower.as_str(), "again" | "more" | "a little more") {
            if let Some(prev) = self.last_scroll {
                if prev.at.elapsed() <= Duration::from_secs(15) {
                    let scale = if lower == "a little more" { 2 } else { 1 };
                    let notches = (prev.notches.abs() / scale).max(1) * prev.notches.signum();
                    return Some(InstantMatch::Commands(vec![Command::Scroll {
                        x: prev.x,
                        y: prev.y,
                        dx: 0,
                        dy: notches * WHEEL_DELTA,
                    }]));
                }
            }
            return None;
        }

        // 4. Scroll commands
        if let Some(cmd) = self.match_scroll(&lower, ctx) {
            return Some(InstantMatch::Commands(vec![cmd]));
        }

        // 5. Universal navigation, editing, window controls, zoom, undo, and pointer clicks
        match lower.as_str() {
            "next tab" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: "ctrl+tab".into(),
                }]));
            }
            "previous tab" | "prev tab" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: "ctrl+shift+tab".into(),
                }]));
            }
            "zoom in" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+="),
                }]));
            }
            "zoom out" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+-"),
                }]));
            }
            "undo" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+z"),
                }]));
            }
            "copy" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+c"),
                }]));
            }
            "paste" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+v"),
                }]));
            }
            "cut" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+x"),
                }]));
            }
            "select all" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+a"),
                }]));
            }
            "save" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: format!("{modifier}+s"),
                }]));
            }
            "minimize" | "minimize window" => {
                let chord = match ctx.platform {
                    HostPlatform::Windows => "win+down",
                    HostPlatform::Macos => "cmd+m",
                    HostPlatform::Linux => "super+h",
                };
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: chord.into(),
                }]));
            }
            "maximize" | "maximize window" => {
                let chord = match ctx.platform {
                    HostPlatform::Windows => "win+up",
                    HostPlatform::Macos => "ctrl+cmd+f",
                    HostPlatform::Linux => "super+up",
                };
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: chord.into(),
                }]));
            }
            "switch window" => {
                let chord = match ctx.platform {
                    HostPlatform::Macos => "cmd+tab",
                    HostPlatform::Windows | HostPlatform::Linux => "alt+tab",
                };
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: chord.into(),
                }]));
            }
            "press enter" | "hit enter" | "enter" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: "enter".into(),
                }]));
            }
            "press escape" | "escape" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: "escape".into(),
                }]));
            }
            "backspace" | "press backspace" => {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: "backspace".into(),
                }]));
            }
            "click" => {
                return Some(InstantMatch::Commands(vec![Command::Click {
                    x: ctx.pointer.0,
                    y: ctx.pointer.1,
                    button: MouseButton::Left,
                    count: 1,
                }]));
            }
            "double click" => {
                return Some(InstantMatch::Commands(vec![Command::Click {
                    x: ctx.pointer.0,
                    y: ctx.pointer.1,
                    button: MouseButton::Left,
                    count: 2,
                }]));
            }
            "right click" => {
                return Some(InstantMatch::Commands(vec![Command::Click {
                    x: ctx.pointer.0,
                    y: ctx.pointer.1,
                    button: MouseButton::Right,
                    count: 1,
                }]));
            }
            _ => {}
        }

        // 6. Browser-only shortcuts (prevents misfiring in non-browser apps)
        if Self::is_known_browser(ctx.frontmost_app.as_deref()) {
            let chord = match lower.as_str() {
                "find" | "find on page" | "buscar" => Some(format!("{modifier}+f")),
                "new tab" | "nueva pestaña" => Some(format!("{modifier}+t")),
                "close tab" | "cerrar pestaña" => Some(format!("{modifier}+w")),
                "reopen tab" | "reopen closed tab" => Some(format!("{modifier}+shift+t")),
                "address bar" | "focus address bar" => Some(format!("{modifier}+l")),
                "reload" | "refresh" | "recargar" => Some(format!("{modifier}+r")),
                "back" | "go back" | "atrás" => Some(if ctx.platform == HostPlatform::Macos {
                    "cmd+[".into()
                } else {
                    "alt+left".into()
                }),
                "forward" | "go forward" | "adelante" => {
                    Some(if ctx.platform == HostPlatform::Macos {
                        "cmd+]".into()
                    } else {
                        "alt+right".into()
                    })
                }
                _ => None,
            };
            if let Some(chord) = chord {
                return Some(InstantMatch::Commands(vec![Command::Press { chord }]));
            }
        }

        // 7. Explicit `press <chord>`, `type <text>`, `open <target>`
        if let Some(chord) = lower.strip_prefix("press ") {
            let chord = chord.trim();
            if is_keyboard_chord(chord) {
                return Some(InstantMatch::Commands(vec![Command::Press {
                    chord: chord.to_string(),
                }]));
            }
        }
        if let Some(raw_text) = strip_prefix_case_insensitive(trimmed, "type ") {
            let text = raw_text.trim().trim_matches('"').to_string();
            if !text.is_empty() {
                return Some(InstantMatch::Commands(vec![Command::Type { text }]));
            }
        }
        if let Some(raw_target) = strip_prefix_case_insensitive(cleaned, "open ") {
            if let Some(target) = normalize_open_target(raw_target.trim(), ctx.platform) {
                if ctx.private_mode && target.starts_with("mailto:") {
                    return None;
                }
                return Some(InstantMatch::Commands(vec![Command::Open { target }]));
            }
        }

        None
    }

    fn match_scroll(&mut self, lower: &str, ctx: &InstantContext) -> Option<Command> {
        let (dir, rest) = if let Some(r) = lower.strip_prefix("scroll down") {
            (1i32, r.trim())
        } else if let Some(r) = lower.strip_prefix("scroll up") {
            (-1i32, r.trim())
        } else {
            return None;
        };
        let amount = if rest.is_empty() {
            5
        } else if rest == "a bit" || rest == "a little" {
            2
        } else if rest == "a lot" {
            12
        } else if let Ok(n) = rest.parse::<i32>() {
            n.clamp(1, 20)
        } else {
            return None;
        };
        let notches = dir * amount;
        let (x, y) = if ctx.pointer != (0, 0) {
            ctx.pointer
        } else {
            ctx.screen_center
        };
        self.last_scroll = Some(LastScroll { x, y, notches, at: Instant::now() });
        Some(Command::Scroll { x, y, dx: 0, dy: notches * WHEEL_DELTA })
    }
}

fn strip_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len()).filter(|start| start.eq_ignore_ascii_case(prefix)).map(|_| &s[prefix.len()..])
}

/// Returns true when `raw` looks like a real keyboard key or modifier chord
/// (e.g. `enter`, `escape`, `f5`, `ctrl+t`, `alt+f4`, `win+up`) rather than a
/// UI element label like `Refresh` or `Submit`.
pub fn is_keyboard_chord(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('+').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return false;
    }
    let is_mod = |p: &str| {
        matches!(
            p,
            "ctrl"
                | "control"
                | "alt"
                | "option"
                | "shift"
                | "cmd"
                | "command"
                | "super"
                | "win"
                | "meta"
        )
    };
    let is_named_key = |p: &str| {
        if p.len() == 1 && p.bytes().all(|b| b.is_ascii_graphic()) {
            return true;
        }
        if let Some(num) = p.strip_prefix('f') {
            if let Ok(n) = num.parse::<u8>() {
                if (1..=24).contains(&n) {
                    return true;
                }
            }
        }
        matches!(
            p,
            "enter"
                | "return"
                | "esc"
                | "escape"
                | "tab"
                | "space"
                | "backspace"
                | "bksp"
                | "del"
                | "delete"
                | "ins"
                | "insert"
                | "up"
                | "down"
                | "left"
                | "right"
                | "arrowup"
                | "arrowdown"
                | "arrowleft"
                | "arrowright"
                | "home"
                | "end"
                | "pageup"
                | "pgup"
                | "pagedown"
                | "pgdn"
                | "capslock"
                | "printscreen"
                | "plus"
                | "minus"
        )
    };
    if parts.len() == 1 {
        return is_named_key(parts[0]);
    }
    parts[..parts.len() - 1].iter().all(|p| is_mod(p))
        && (is_named_key(parts[parts.len() - 1]) || is_mod(parts[parts.len() - 1]))
}

fn resolve_known_app(lower: &str, platform: HostPlatform) -> Option<&'static str> {
    let target = match lower {
        "notepad" => match platform {
            HostPlatform::Windows => "notepad",
            HostPlatform::Macos => "TextEdit",
            HostPlatform::Linux => "gedit",
        },
        "chrome" | "google chrome" => match platform {
            HostPlatform::Windows => "chrome",
            HostPlatform::Macos => "Google Chrome",
            HostPlatform::Linux => "google-chrome",
        },
        "edge" | "microsoft edge" | "msedge" => match platform {
            HostPlatform::Windows => "msedge",
            HostPlatform::Macos => "Microsoft Edge",
            HostPlatform::Linux => "microsoft-edge",
        },
        "calculator" | "calc" => match platform {
            HostPlatform::Windows => "calc",
            HostPlatform::Macos => "Calculator",
            HostPlatform::Linux => "gnome-calculator",
        },
        "settings" | "windows settings" | "system settings" => match platform {
            HostPlatform::Windows => "ms-settings:",
            HostPlatform::Macos => "System Settings",
            HostPlatform::Linux => "gnome-control-center",
        },
        "terminal" | "windows terminal" | "wt" => match platform {
            HostPlatform::Windows => "wt",
            HostPlatform::Macos => "Terminal",
            HostPlatform::Linux => "x-terminal-emulator",
        },
        "powershell" | "pwsh" => match platform {
            HostPlatform::Windows => "powershell",
            HostPlatform::Macos | HostPlatform::Linux => "pwsh",
        },
        "file explorer" | "explorer" | "finder" | "files" => match platform {
            HostPlatform::Windows => "explorer",
            HostPlatform::Macos => "Finder",
            HostPlatform::Linux => "files",
        },
        "vs code" | "vscode" | "visual studio code" | "code" => match platform {
            HostPlatform::Macos => "Visual Studio Code",
            HostPlatform::Windows | HostPlatform::Linux => "code",
        },
        "spotify" => match platform {
            HostPlatform::Macos => "Spotify",
            HostPlatform::Windows | HostPlatform::Linux => "spotify",
        },
        "discord" => match platform {
            HostPlatform::Macos => "Discord",
            HostPlatform::Windows | HostPlatform::Linux => "discord",
        },
        "slack" => match platform {
            HostPlatform::Macos => "Slack",
            HostPlatform::Windows | HostPlatform::Linux => "slack",
        },
        "paint" | "ms paint" | "mspaint" => match platform {
            HostPlatform::Windows => "mspaint",
            HostPlatform::Macos => "Preview",
            HostPlatform::Linux => "gimp",
        },
        "task manager" | "taskmgr" | "activity monitor" => match platform {
            HostPlatform::Windows => "taskmgr",
            HostPlatform::Macos => "Activity Monitor",
            HostPlatform::Linux => "gnome-system-monitor",
        },
        _ => return None,
    };
    Some(target)
}

fn normalize_open_target(raw: &str, platform: HostPlatform) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("mailto:")
        || trimmed.starts_with("ms-settings:")
    {
        return Some(trimmed.to_string());
    }
    let bare = trimmed.trim_end_matches('.');
    if bare.is_empty() {
        return None;
    }
    if let Some(app) = resolve_known_app(&bare.to_ascii_lowercase(), platform) {
        return Some(app.to_string());
    }
    // Auto-add https:// for bare domains with a common TLD (e.g. "github.com/trending").
    let host_part = bare.split('/').next().unwrap_or("");
    let looks_like_domain = host_part.contains('.')
        && !host_part.contains(' ')
        && [".com", ".org", ".io", ".ai", ".dev", ".net", ".app", ".co"]
            .iter()
            .any(|tld| host_part.to_ascii_lowercase().ends_with(tld));
    if looks_like_domain {
        Some(format!("https://{bare}"))
    } else if !bare.contains(' ') {
        Some(bare.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_scroll_and_repeat_within_window() {
        let mut engine = InstantEngine::default();
        let ctx = InstantContext::default();
        let first = engine.try_match("scroll down", &ctx).unwrap();
        assert_eq!(
            first,
            InstantMatch::Commands(vec![Command::Scroll { x: 640, y: 360, dx: 0, dy: 600 }])
        );
        let half = engine.try_match("a little more", &ctx).unwrap();
        assert_eq!(
            half,
            InstantMatch::Commands(vec![Command::Scroll { x: 640, y: 360, dx: 0, dy: 240 }])
        );
        for phrase in ["scroll up 1", "a little more", "again"] {
            assert_eq!(
                engine.try_match(phrase, &ctx).unwrap(),
                InstantMatch::Commands(vec![Command::Scroll { x: 640, y: 360, dx: 0, dy: -120 }])
            );
        }
    }

    #[test]
    fn an_order_in_another_language_is_no_problem() {
        for order in ["Gr\u{fc}\u{df}e schreiben", "\u{65e5}\u{672c}\u{8a9e}", "\u{1f600}\u{1f600}\u{1f600}", "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}"] {
            assert_eq!(InstantEngine::default().try_match(order, &InstantContext::default()), None, "{order}");
        }
    }

    #[test]
    fn gates_browser_shortcuts_strictly_to_browsers() {
        let mut engine = InstantEngine::default();
        let non_browser = InstantContext {
            frontmost_app: Some("FixtureApp".into()),
            ..Default::default()
        };
        assert!(engine.try_match("find", &non_browser).is_none());

        let chrome = InstantContext {
            frontmost_app: Some("Google Chrome".into()),
            ..Default::default()
        };
        assert_eq!(
            engine.try_match("find", &chrome),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "ctrl+f".into() }]))
        );
    }

    #[test]
    fn matches_boss_and_open_domain_and_routine() {
        let mut engine = InstantEngine::default();
        let ctx = InstantContext::default();
        assert_eq!(
            engine.try_match("which AIs are waiting?", &ctx),
            Some(InstantMatch::Commands(vec![Command::Boss(BossVerb::ListAgents {
                filter: Some("waiting".into())
            })]))
        );
        assert_eq!(
            engine.try_match("Open github.com/trending.", &ctx),
            Some(InstantMatch::Commands(vec![Command::Open {
                target: "https://github.com/trending".into()
            }]))
        );
        assert_eq!(
            engine.try_match("run morning standup", &ctx),
            Some(InstantMatch::RunRoutine {
                name: "morning standup".into(),
                explicit: false
            })
        );
    }

    #[test]
    fn matches_zero_llm_app_launches_editing_window_and_boss_controls() {
        let mut engine = InstantEngine::default();
        let win = InstantContext {
            platform: HostPlatform::Windows,
            ..Default::default()
        };

        // App launches
        for (utterance, expected) in [
            ("open notepad", "notepad"),
            ("open chrome", "chrome"),
            ("open edge", "msedge"),
            ("open calculator", "calc"),
            ("open calc", "calc"),
            ("open settings", "ms-settings:"),
            ("open terminal", "wt"),
            ("open powershell", "powershell"),
            ("open file explorer", "explorer"),
            ("open explorer", "explorer"),
            ("open vs code", "code"),
            ("open vscode", "code"),
            ("open code", "code"),
            ("open spotify", "spotify"),
            ("open discord", "discord"),
            ("open slack", "slack"),
            ("open paint", "mspaint"),
            ("open task manager", "taskmgr"),
        ] {
            assert_eq!(
                engine.try_match(utterance, &win),
                Some(InstantMatch::Commands(vec![Command::Open { target: expected.into() }])),
                "failed for {utterance}"
            );
        }

        // Multi-word natural language open should fall through to planner
        assert!(engine.try_match("open the budget file and check totals", &win).is_none());

        // Universal editing & window controls
        for (utterance, expected_chord) in [
            ("copy", "ctrl+c"),
            ("paste", "ctrl+v"),
            ("cut", "ctrl+x"),
            ("select all", "ctrl+a"),
            ("save", "ctrl+s"),
            ("minimize", "win+down"),
            ("maximize", "win+up"),
            ("switch window", "alt+tab"),
            ("press enter", "enter"),
            ("hit enter", "enter"),
            ("press escape", "escape"),
            ("escape", "escape"),
            ("backspace", "backspace"),
        ] {
            assert_eq!(
                engine.try_match(utterance, &win),
                Some(InstantMatch::Commands(vec![Command::Press { chord: expected_chord.into() }])),
                "failed for {utterance}"
            );
        }

        // macOS window controls
        let mac = InstantContext {
            platform: HostPlatform::Macos,
            frontmost_app: Some("Safari".into()),
            ..Default::default()
        };
        assert_eq!(
            engine.try_match("open vs code", &mac),
            Some(InstantMatch::Commands(vec![Command::Open { target: "Visual Studio Code".into() }]))
        );
        assert_eq!(
            engine.try_match("minimize", &mac),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "cmd+m".into() }]))
        );
        assert_eq!(
            engine.try_match("switch window", &mac),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "cmd+tab".into() }]))
        );
        assert_eq!(
            engine.try_match("close tab", &mac),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "cmd+w".into() }]))
        );
        assert_eq!(
            engine.try_match("reopen tab", &mac),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "cmd+shift+t".into() }]))
        );
        assert_eq!(
            engine.try_match("address bar", &mac),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "cmd+l".into() }]))
        );

        // Direct typing
        assert_eq!(
            engine.try_match("type hello world!", &win),
            Some(InstantMatch::Commands(vec![Command::Type { text: "hello world!".into() }]))
        );

        // Boss AI Fleet quick checks
        for q in ["which AIs need me?", "check my AIs", "status of my AIs", "AI status"] {
            assert_eq!(
                engine.try_match(q, &win),
                Some(InstantMatch::Commands(vec![Command::Boss(BossVerb::ListAgents {
                    filter: None
                })])),
                "failed for {q}"
            );
        }

        // Non-chord `press <label>` passes through for Direct UIA Semantic Match
        assert!(engine.try_match("press Refresh", &win).is_none());
        assert!(engine.try_match("press Settings", &win).is_none());
        assert_eq!(
            engine.try_match("press ctrl+shift+p", &win),
            Some(InstantMatch::Commands(vec![Command::Press { chord: "ctrl+shift+p".into() }]))
        );
    }
}
