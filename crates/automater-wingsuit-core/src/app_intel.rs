// SPDX-License-Identifier: Apache-2.0
//! Bundled compact **App Familiarity Cheatsheets** (derived from Automater's
//! audited `docs/app-intel/` matrix).
//!
//! Injected *only* for the exact target/foreground app on active Wingsuit turns,
//! keeping prompt overhead tiny (<250 chars) and fail-closed.

#[derive(Clone, Copy, Debug)]
pub struct AppCheatsheet {
    pub app_id: &'static str,
    pub match_names: &'static [&'static str],
    pub cheatsheet: &'static str,
}

const BUILTIN_CHEATSHEETS: &[AppCheatsheet] = &[
    AppCheatsheet {
        app_id: "claude-code",
        match_names: &["claude", "claude code"],
        cheatsheet: "Claude Code CLI: Esc cancels turn; Ctrl+C interrupts; approve tool prompts via y/n or Enter; `/clear` resets context; `/compact` summarizes.",
    },
    AppCheatsheet {
        app_id: "codex-cli",
        match_names: &["codex", "openai codex"],
        cheatsheet: "Codex CLI: interactive TUI in terminal; Ctrl+C cancels; approvals use arrow+Enter; prefer Boss `agent send` / `agent approve` over raw clicks.",
    },
    AppCheatsheet {
        app_id: "cursor",
        match_names: &["cursor"],
        cheatsheet: "Cursor IDE: Ctrl/Cmd+K inline edit; Ctrl/Cmd+L chat sidebar; Ctrl/Cmd+I composer; Ctrl/Cmd+P quick file open; Ctrl/Cmd+Shift+P command palette.",
    },
    AppCheatsheet {
        app_id: "vscode",
        match_names: &["code", "visual studio code", "vs code"],
        cheatsheet: "VS Code: Ctrl/Cmd+P open file; Ctrl/Cmd+Shift+P command palette; Ctrl+` toggle terminal; Ctrl/Cmd+F find; Ctrl/Cmd+S save.",
    },
    AppCheatsheet {
        app_id: "chrome",
        match_names: &["chrome", "google chrome", "chromium"],
        cheatsheet: "Chrome: Ctrl/Cmd+L address bar; Ctrl/Cmd+T new tab; Ctrl/Cmd+F find; Ctrl+Tab next tab; prefer Tier-0 `dom` verbs when Browser Bridge is active.",
    },
    AppCheatsheet {
        app_id: "edge",
        match_names: &["msedge", "microsoft edge", "edge"],
        cheatsheet: "Edge: Ctrl+L address bar; Ctrl+T new tab; Ctrl+F find; Alt+Left/Right back/forward; Ctrl+Tab next tab.",
    },
    AppCheatsheet {
        app_id: "slack",
        match_names: &["slack"],
        cheatsheet: "Slack: Ctrl/Cmd+K quick switcher; message composer at bottom; sending a message is irreversible (requires confirmation).",
    },
    AppCheatsheet {
        app_id: "discord",
        match_names: &["discord"],
        cheatsheet: "Discord: Ctrl/Cmd+K quick switcher; message box at bottom; sending a message is irreversible (requires confirmation).",
    },
    AppCheatsheet {
        app_id: "outlook",
        match_names: &["outlook", "olk"],
        cheatsheet: "Outlook: Ctrl+N new email; Ctrl+E search; Send button is irreversible (requires confirmation).",
    },
    AppCheatsheet {
        app_id: "windows-terminal",
        match_names: &["windowsterminal", "windows terminal", "wt", "powershell", "cmd"],
        cheatsheet: "Terminal: Ctrl+Shift+T new tab; Ctrl+Tab switch tab; prefer Boss `agent read/send/approve` for running AI CLIs; shell injection is hard-denied.",
    },
    AppCheatsheet {
        app_id: "automater-desktop",
        match_names: &["automater", "automater desktop", "automater lite"],
        cheatsheet: "Automater: Ctrl+K Search Everything; `/surfaces/desktops` & `/surfaces/panels` support native `surface space|panel|tile|sticky` verbs.",
    },
    AppCheatsheet {
        app_id: "lm-studio",
        match_names: &["lm studio", "lmstudio"],
        cheatsheet: "LM Studio: local server default http://127.0.0.1:1234/v1; Ctrl+N new chat; model selector in top bar.",
    },
];

pub fn lookup_cheatsheet(app_name: &str) -> Option<&'static str> {
    let lower = app_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    BUILTIN_CHEATSHEETS
        .iter()
        .find(|entry| entry.match_names.iter().any(|m| lower == *m || lower.contains(m)))
        .map(|entry| entry.cheatsheet)
}

pub fn builtin_count() -> usize {
    BUILTIN_CHEATSHEETS.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_app_cheatsheets_and_omits_unknown() {
        assert!(lookup_cheatsheet("Google Chrome").unwrap().contains("address bar"));
        assert!(lookup_cheatsheet("Cursor").unwrap().contains("Ctrl/Cmd+K"));
        assert!(lookup_cheatsheet("TotallyUnknownApp99").is_none());
    }
}
