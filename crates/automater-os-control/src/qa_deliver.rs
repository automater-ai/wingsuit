// SPDX-License-Identifier: MPL-2.0
//! Native desktop Q&A answer delivery for Claude Code Desktop, OpenAI Codex Desktop
//! (`ChatGPT.exe` / `Codex.exe`), Antigravity / Gemini, Grok Bot / Grok, and IDE host windows.
//!
//! Safety-fenced: never moves the mouse cursor and never clicks blindly. Before
//! interacting with any desktop window via Windows UI Automation (`TogglePattern` /
//! `SelectionItemPattern` / `InvokePattern` / `LegacyIAccessiblePattern` / `ValuePattern`),
//! verifies that the window belongs to a matching provider/host AND that the actual
//! question text or option labels are currently rendered in its UIA tree (auto-switching
//! to the matching sidebar chat tab first when the app is open on another conversation).
//! Falls back honestly to focusing the matching window (never faking success).

use automater_json::{JsonDeserialize, JsonSerialize};

#[derive(Clone, Debug, JsonDeserialize, JsonSerialize, Eq, PartialEq)]
#[json(rename_all = "camelCase")]
pub struct QaQuestionAnswer {
    pub question_id: String,
    pub question_text: String,
    #[json(default)]
    pub selected_options: Vec<String>,
    #[json(default)]
    pub custom_text: Option<String>,
}

#[derive(Clone, Debug, JsonSerialize, Eq, PartialEq)]
#[json(rename_all = "camelCase")]
pub struct QaAnswerDeliveryResult {
    pub delivered: bool,
    /// `windows-uia` | `focused-window` | `unavailable`
    pub method: String,
    pub message: String,
    pub answered_count: usize,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_text(raw: &str) -> String {
    raw.replace(['`', '*'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Strips trailing keyboard-hint badges rendered inside button labels (such as Codex
/// Desktop's `"Submit ⏎"`, `"Submit⏎"`, `"Continue ⏎"`, or `"Dismiss ESC"`).
#[cfg_attr(not(windows), allow(dead_code))]
fn strip_button_shortcut_badge(norm_name: &str) -> &str {
    let mut s = norm_name.trim();
    for suffix in [" ⏎", "⏎", " ↵", "↵", " enter", " esc", " →", "→", " ←", "←"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                s = trimmed;
                break;
            }
        }
    }
    s
}

#[cfg_attr(not(windows), allow(dead_code))]
fn question_anchors(question_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let full = normalize_text(question_text);
    let head: String = full.chars().take(42).collect();
    if head.chars().count() >= 8 {
        out.push(head);
    }
    // Also extract clean contiguous text spans between backticks/punctuation so questions
    // containing inline `<code>` spans (which Chromium splits into multiple UIA Text nodes)
    // still match reliably.
    for seg in question_text.split(['`', '\n']) {
        let norm_seg = normalize_text(seg);
        if norm_seg.chars().count() >= 14 {
            let clip: String = norm_seg.chars().take(40).collect();
            if !out.contains(&clip) {
                out.push(clip);
            }
        }
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_nav_or_action_label(norm_name: &str) -> bool {
    let clean = strip_button_shortcut_badge(norm_name);
    matches!(
        clean,
        "next"
            | "next question"
            | "continue"
            | "previous"
            | "previous question"
            | "prev"
            | "back"
            | "skip"
            | "skipping…"
            | "skipping..."
            | "submit"
            | "submit all"
            | "submit answers"
            | "submit answer"
            | "send"
            | "send all"
            | "send answer"
            | "send answers"
            | "confirm"
            | "cancel"
            | "close"
            | "dismiss"
            | "done"
    )
}

/// Priority score for final Q&A submit buttons across Claude Desktop (`Send all` / `Send`),
/// Codex Desktop (`Submit ⏎` / `Submit`), Antigravity / Gemini, and IDE prompts
/// (`Submit` / `Submit answers` / `Confirm`).
/// Strictly excludes chat composer buttons like `"send message"`, `"send prompt"`, or `"send feedback"`.
#[cfg_attr(not(windows), allow(dead_code))]
fn submit_button_score(norm_name: &str) -> Option<u32> {
    let clean = strip_button_shortcut_badge(norm_name);
    match clean {
        "send all" | "submit all" | "submit answers" | "submit answer" => Some(100),
        "submit" | "send answers" | "send answer" => Some(95),
        "send" => Some(80),
        "confirm" => Some(70),
        _ if clean.starts_with("send all ")
            || clean.starts_with("submit ")
            || clean.starts_with("send answer") =>
        {
            Some(90)
        }
        _ => None,
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_submit_button_label(norm_name: &str) -> bool {
    submit_button_score(norm_name).is_some()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_next_button_label(norm_name: &str) -> bool {
    let clean = strip_button_shortcut_badge(norm_name);
    matches!(clean, "next question" | "next" | "continue") || clean.starts_with("next question")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_prev_button_label(norm_name: &str) -> bool {
    let clean = strip_button_shortcut_badge(norm_name);
    matches!(clean, "previous question" | "previous" | "prev")
        || clean.starts_with("previous question")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_custom_edit_label(norm_name: &str) -> bool {
    norm_name.contains("something else")
        || norm_name.contains("other")
        || norm_name.contains("type your answer")
        || norm_name.contains("custom")
        || norm_name.contains("your answer")
        || norm_name.contains("freeform")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_chat_composer_edit_label(norm_name: &str) -> bool {
    norm_name == "prompt"
        || norm_name.starts_with("ask ")
        || norm_name.starts_with("message ")
        || norm_name.starts_with("reply")
        || norm_name.contains("type a message")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn strip_option_prefixes_and_badges(norm: &str) -> &str {
    let mut s = norm.trim();
    // Strip leading numeric (`"1. "`, `"2) "`) or single-letter (`"a. "`, `"b) "`) prefixes.
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=2).contains(&digits) {
        let rest = &s[digits..];
        if let Some(after_sep) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            let trimmed = after_sep.trim_start();
            if !trimmed.is_empty() && trimmed.len() < after_sep.len() {
                s = trimmed;
            }
        }
    } else if s.len() >= 3 && s.as_bytes()[0].is_ascii_alphabetic() {
        let sep = s.as_bytes()[1];
        if (sep == b'.' || sep == b')') && s.as_bytes()[2] == b' ' {
            let trimmed = s[2..].trim_start();
            if !trimmed.is_empty() {
                s = trimmed;
            }
        }
    }
    // Strip leading `(recommended)` / `[recommended]` (Antigravity `ask_question` format).
    for prefix in ["(recommended)", "[recommended]"] {
        if let Some(after) = s.strip_prefix(prefix) {
            let trimmed = after.trim_start_matches([' ', ':', '-', '–', '—']);
            if !trimmed.is_empty() {
                s = trimmed;
                break;
            }
        }
    }
    // Strip trailing `(recommended)` / `[recommended]` / `recommended` (Claude & Codex format).
    for suffix in [" (recommended)", " [recommended]", " recommended"] {
        if let Some(before) = s.strip_suffix(suffix) {
            let trimmed = before.trim_end_matches([' ', ':', '-', '–', '—']);
            if !trimmed.is_empty() {
                s = trimmed;
                break;
            }
        }
    }
    s
}

/// Scores how well a UIA control name matches a requested option label.
/// Returns `None` for non-matches or navigation/action buttons.
#[cfg_attr(not(windows), allow(dead_code))]
fn score_option_match(control_name: &str, option_label: &str, is_primary_role: bool) -> Option<u32> {
    let name = normalize_text(control_name);
    let target = normalize_text(option_label);
    if name.is_empty() || target.is_empty() || is_nav_or_action_label(&name) {
        return None;
    }
    let role_bonus = if is_primary_role { 20 } else { 0 };
    if name == target {
        return Some(100 + role_bonus);
    }
    let clean_name = strip_option_prefixes_and_badges(&name);
    let clean_target = strip_option_prefixes_and_badges(&target);
    if !clean_name.is_empty() && clean_name == clean_target {
        return Some(98 + role_bonus);
    }
    for cand_name in [name.as_str(), clean_name] {
        if cand_name.starts_with(clean_target) {
            let rest = &cand_name[clean_target.len()..];
            if rest.is_empty()
                || rest.starts_with(' ')
                || rest.starts_with(':')
                || rest.starts_with('(')
                || rest.starts_with('[')
                || rest.starts_with("recommended")
            {
                return Some(88 + role_bonus);
            }
        }
    }
    if clean_target.len() >= 4 && clean_name.contains(clean_target) {
        return Some(60 + role_bonus);
    }
    None
}

/// Scores how well a sidebar conversation/bot button matches `session_title` for safe auto-tab-switching.
/// Strictly excludes context-menu (`More options for ...`), rename (`..., rename session`),
/// pin/archive/delete, and message-action buttons.
#[cfg_attr(not(windows), allow(dead_code))]
fn score_sidebar_thread_match(control_name: &str, session_title: &str, is_button_or_tab: bool) -> Option<u32> {
    let name = normalize_text(control_name);
    let target = normalize_text(session_title);
    if name.is_empty() || target.chars().count() < 4 || is_nav_or_action_label(&name) {
        return None;
    }
    // Never touch context menus, session rename triggers, or destructive actions!
    for forbidden_prefix in [
        "more options for ",
        "show message actions",
        "new session in ",
        "group and sort",
        "pin ",
        "unpin ",
        "archive ",
        "delete ",
        "remove ",
        "close ",
        "share ",
        "fork ",
    ] {
        if name.starts_with(forbidden_prefix) {
            return None;
        }
    }
    if name.ends_with(", rename session") || name.contains("rename session") {
        return None;
    }

    let role_bonus = if is_button_or_tab { 20 } else { 0 };
    if name == target {
        return Some(110 + role_bonus);
    }

    // Strip common sidebar status suffixes (Codex `"Needs input"`, Grok Bot `", Unread activity"`, Claude `"Unread response"`).
    let mut trimmed = name.as_str();
    for suffix in [
        " needs input",
        "needs input",
        ", needs input",
        ", unread activity",
        " unread activity",
        ", unread response",
        " unread response",
    ] {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            trimmed = rest.trim();
        }
    }
    // Strip Claude Desktop nested-session prefixes (`"hide nested sessions <title>"` or `"show N nested sessions... <title>"`).
    if let Some(rest) = trimmed.strip_prefix("hide nested sessions ") {
        trimmed = rest.trim();
    }
    if trimmed == target {
        return Some(100 + role_bonus);
    }
    if trimmed.ends_with(&target) && target.chars().count() >= 8 {
        let prefix = trimmed[..trimmed.len() - target.len()].trim();
        if prefix.starts_with("show ") && prefix.contains("nested session") {
            return Some(95 + role_bonus);
        }
    }
    if target.chars().count() >= 10 && trimmed.starts_with(&target) {
        return Some(82 + role_bonus);
    }
    None
}

/// Scores a visible top-level desktop window for how likely it hosts `(provider, title)`.
#[cfg_attr(not(windows), allow(dead_code))]
fn score_provider_window_with_path(
    exe_stem: &str,
    full_path: &str,
    window_title: &str,
    provider: &str,
    session_title: &str,
) -> u32 {
    let exe = exe_stem.to_ascii_lowercase();
    if exe == "automater-mini" {
        return 0;
    }
    let path_lower = full_path.to_ascii_lowercase();
    let wt = normalize_text(window_title);
    let st = normalize_text(session_title);
    let prov = provider.to_ascii_lowercase();

    let mut score = 0u32;
    if prov.contains("claude") {
        if exe == "claude" {
            score += 110;
        } else if matches!(exe.as_str(), "automater" | "cursor" | "code" | "windsurf" | "antigravity") {
            score += 40;
        }
        if wt.contains("claude") {
            score += 20;
        }
    } else if prov.contains("codex") {
        // OpenAI Codex Desktop MSIX runs as `ChatGPT.exe` under `WindowsApps\OpenAI.Codex_*`!
        if exe == "codex" {
            score += 110;
        } else if exe == "chatgpt" {
            score += if path_lower.contains("openai.codex") { 115 } else { 95 };
        } else if matches!(exe.as_str(), "automater" | "cursor" | "code" | "windsurf" | "antigravity") {
            score += 45;
        }
        if wt.contains("codex") || wt.contains("chatgpt") {
            score += 20;
        }
    } else if prov.contains("antigravity") || prov.contains("gemini") || prov == "agy" {
        if exe == "antigravity" {
            score += 115;
        } else if exe == "gemini" {
            score += 100;
        } else if matches!(exe.as_str(), "automater" | "cursor" | "code" | "windsurf") {
            score += 45;
        }
        if wt.contains("antigravity") || wt.contains("gemini") {
            score += 20;
        }
    } else if prov.contains("grok") {
        if exe == "grok bot" {
            score += if prov.contains("bot") { 120 } else { 95 };
        } else if exe == "grok" {
            score += 110;
        } else if matches!(
            exe.as_str(),
            "windowsterminal" | "wt" | "automater" | "cursor" | "code" | "antigravity"
        ) {
            score += 40;
        }
        if wt.contains("grok") {
            score += 20;
        }
    } else if matches!(exe.as_str(), "automater" | "cursor" | "code" | "antigravity") {
        score += 35;
    }

    if score > 0 && !st.is_empty() && st.chars().count() >= 4 {
        let prefix: String = st.chars().take(24).collect();
        if wt.contains(&prefix) {
            score += 80;
        }
    }
    score
}

#[cfg_attr(not(windows), allow(dead_code))]
fn score_provider_window(
    exe_stem: &str,
    window_title: &str,
    provider: &str,
    session_title: &str,
) -> u32 {
    score_provider_window_with_path(exe_stem, "", window_title, provider, session_title)
}

pub fn provider_display_name(provider: &str) -> String {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return "your AI app".into();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => "Claude".into(),
        "codex" => "Codex".into(),
        "antigravity" | "antigravity-desktop" | "agy" => "Antigravity".into(),
        "gemini" => "Gemini".into(),
        "grok-bot" => "Grok Bot".into(),
        "grok" => "Grok".into(),
        _ => {
            let mut chars = trimmed.chars();
            match chars.next() {
                Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                None => "your AI app".into(),
            }
        }
    }
}

/// Attempts to deliver structured Q&A answers to the live desktop agent window.
/// Always honest: returns `delivered: false` with a clear message if the open
/// question dialog cannot be verified and submitted.
pub fn deliver_qa_answers(
    provider: &str,
    session_title: &str,
    answers: &[QaQuestionAnswer],
) -> QaAnswerDeliveryResult {
    if answers.is_empty() {
        return QaAnswerDeliveryResult {
            delivered: false,
            method: "unavailable".into(),
            message: "Select at least one answer before submitting.".into(),
            answered_count: 0,
        };
    }

    #[cfg(windows)]
    {
        win32_deliver::deliver(provider, session_title, answers)
    }
    #[cfg(not(windows))]
    {
        let _ = (session_title, answers);
        let label = provider_display_name(provider);
        QaAnswerDeliveryResult {
            delivered: false,
            method: "unavailable".into(),
            message: format!("Open {label} to submit your answers directly."),
            answered_count: 0,
        }
    }
}

/// Brings the app of an AI that waits for a yes or no to the front, on Windows only,
/// and presses nothing in it: a "Continue" there may mean yes to what was just denied.
pub fn bring_to_front(provider: &str, session_title: &str) -> bool {
    #[cfg(windows)]
    {
        win32_deliver::bring_to_front(provider, session_title)
    }
    #[cfg(not(windows))]
    {
        let _ = (provider, session_title);
        false
    }
}

#[cfg(windows)]
mod win32_deliver {
    use super::*;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        core::{BOOL, BSTR, PWSTR},
        Win32::{
            Foundation::{CloseHandle, HWND, LPARAM},
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                },
                Threading::{
                    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
                    PROCESS_QUERY_LIMITED_INFORMATION,
                },
            },
            UI::{
                Accessibility::{
                    CUIAutomation, IUIAutomation, IUIAutomationElement,
                    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
                    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
                    IUIAutomationValuePattern, ToggleState_On, TreeScope_Descendants,
                    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_CustomControlTypeId,
                    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId,
                    UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
                    UIA_ListItemControlTypeId, UIA_RadioButtonControlTypeId,
                    UIA_SelectionItemPatternId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
                    UIA_TogglePatternId, UIA_TreeItemControlTypeId, UIA_ValuePatternId,
                },
                WindowsAndMessaging::{
                    AllowSetForegroundWindow, EnumWindows, GetWindowTextW,
                    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
                    ShowWindow, ASFW_ANY, SW_RESTORE,
                },
            },
        },
    };

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    #[derive(Clone, Debug)]
    #[allow(dead_code)]
    struct WindowCandidate {
        hwnd: isize,
        exe_stem: String,
        full_path: String,
        title: String,
        score: u32,
    }

    fn process_exe_info(pid: u32) -> Option<(String, String)> {
        if pid == 0 {
            return None;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(handle);
            if !ok || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            let file = full.rsplit(['\\', '/']).next()?;
            let stem = file
                .trim_end_matches(".exe")
                .trim_end_matches(".EXE")
                .to_string();
            Some((stem, full))
        }
    }

    fn find_candidate_windows(provider: &str, session_title: &str) -> Vec<WindowCandidate> {
        struct EnumCtx<'a> {
            provider: &'a str,
            session_title: &'a str,
            found: Vec<WindowCandidate>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumCtx<'_>);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return BOOL(1);
            }
            let mut tbuf = [0u16; 512];
            let tlen = GetWindowTextW(hwnd, &mut tbuf);
            if tlen <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&tbuf[..tlen as usize]);
            let Some((exe_stem, full_path)) = process_exe_info(pid) else {
                return BOOL(1);
            };
            let score = score_provider_window_with_path(
                &exe_stem,
                &full_path,
                &title,
                ctx.provider,
                ctx.session_title,
            );
            if score > 0 {
                ctx.found.push(WindowCandidate {
                    hwnd: hwnd.0 as isize,
                    exe_stem,
                    full_path,
                    title,
                    score,
                });
            }
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            provider,
            session_title,
            found: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
        }
        ctx.found.sort_by(|a, b| b.score.cmp(&a.score));
        ctx.found
    }

    fn focus_hwnd(hwnd_raw: isize) -> bool {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            SetForegroundWindow(hwnd).as_bool()
        }
    }

    struct UiaNode {
        idx: usize,
        element: IUIAutomationElement,
        ctrl_id: i32,
        name: String,
        norm: String,
        enabled: bool,
    }

    fn snapshot_window_nodes(uia: &IUIAutomation, hwnd_raw: isize) -> Vec<UiaNode> {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        unsafe {
            let Ok(root) = uia.ElementFromHandle(hwnd) else {
                return Vec::new();
            };
            let Ok(cond) = uia.CreateTrueCondition() else {
                return Vec::new();
            };
            let Ok(arr) = root.FindAll(TreeScope_Descendants, &cond) else {
                return Vec::new();
            };
            let len = arr.Length().unwrap_or(0).min(4500);
            let mut out = Vec::with_capacity(len as usize);
            for i in 0..len {
                let Ok(el) = arr.GetElement(i) else {
                    continue;
                };
                let ctrl_id = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
                let name = el.CurrentName().map(|b| b.to_string()).unwrap_or_default();
                let enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
                let norm = normalize_text(&name);
                out.push(UiaNode {
                    idx: i as usize,
                    element: el,
                    ctrl_id,
                    name,
                    norm,
                    enabled,
                });
            }
            out
        }
    }

    fn find_question_text_idx(nodes: &[UiaNode], ans: &QaQuestionAnswer) -> Option<usize> {
        let anchors = question_anchors(&ans.question_text);
        if anchors.is_empty() {
            return None;
        }
        for n in nodes {
            if (n.ctrl_id == UIA_TextControlTypeId.0
                || n.ctrl_id == UIA_GroupControlTypeId.0
                || n.ctrl_id == UIA_CustomControlTypeId.0)
                && !n.norm.starts_with("claude is asking ")
                && anchors.iter().any(|a| n.norm.contains(a))
            {
                return Some(n.idx);
            }
        }
        // Fallback for inline `<code>` / `<strong>` spans split across consecutive Text nodes.
        let mut combined = String::new();
        let mut first_text_idx = 0usize;
        let mut run_len = 0usize;
        for n in nodes {
            if n.ctrl_id == UIA_TextControlTypeId.0 && !n.norm.starts_with("claude is asking ") {
                if run_len == 0 {
                    first_text_idx = n.idx;
                }
                if !n.norm.is_empty() {
                    if !combined.is_empty() {
                        combined.push(' ');
                    }
                    combined.push_str(&n.norm);
                    run_len += 1;
                    if anchors.iter().any(|a| combined.contains(a)) {
                        return Some(first_text_idx);
                    }
                    if combined.len() > 360 {
                        combined.drain(..180);
                    }
                }
            } else if run_len > 0 && n.ctrl_id != UIA_CustomControlTypeId.0 {
                combined.clear();
                run_len = 0;
            }
        }
        None
    }

    fn has_question_text(nodes: &[UiaNode], ans: &QaQuestionAnswer) -> bool {
        find_question_text_idx(nodes, ans).is_some()
    }

    fn has_active_qa_controls(nodes: &[UiaNode], answers: &[QaQuestionAnswer]) -> bool {
        for n in nodes {
            if !n.enabled {
                continue;
            }
            if n.ctrl_id == UIA_EditControlTypeId.0 && is_custom_edit_label(&n.norm) {
                return true;
            }
            if n.ctrl_id == UIA_ButtonControlTypeId.0
                && (is_submit_button_label(&n.norm)
                    || is_next_button_label(&n.norm)
                    || is_prev_button_label(&n.norm)
                    || strip_button_shortcut_badge(&n.norm) == "skip")
            {
                return true;
            }
        }
        answers.iter().any(|a| {
            a.selected_options
                .iter()
                .any(|opt| find_option_node(nodes, opt).is_some())
        })
    }

    fn nodes_match_question(nodes: &[UiaNode], ans: &QaQuestionAnswer) -> bool {
        let text_hit = has_question_text(nodes, ans);
        let opt_hit = ans
            .selected_options
            .iter()
            .any(|opt| find_option_node(nodes, opt).is_some());
        let custom_edit_hit = nodes
            .iter()
            .any(|n| n.enabled && n.ctrl_id == UIA_EditControlTypeId.0 && is_custom_edit_label(&n.norm));

        if !ans.selected_options.is_empty() {
            return (text_hit && opt_hit) || opt_hit;
        }
        text_hit && custom_edit_hit
    }

    fn nodes_match_any_question(nodes: &[UiaNode], answers: &[QaQuestionAnswer]) -> bool {
        has_active_qa_controls(nodes, answers)
            && (answers.iter().any(|a| nodes_match_question(nodes, a))
                || answers.iter().any(|a| has_question_text(nodes, a)))
    }

    fn is_qa_prompt_still_open(
        nodes: &[UiaNode],
        answers: &[QaQuestionAnswer],
        min_card_idx: usize,
    ) -> bool {
        if !has_active_qa_controls(nodes, answers) {
            return false;
        }
        if answers.iter().any(|a| nodes_match_question(nodes, a)) {
            return true;
        }
        // Only treat a submit button or "Needs your input" pill inside/after the Q&A card region
        // as keeping the Q&A prompt open (never an unrelated "Send" button earlier in the thread!).
        nodes.iter().any(|n| {
            n.idx >= min_card_idx.saturating_sub(8)
                && ((n.ctrl_id == UIA_TextControlTypeId.0 && n.norm == "needs your input")
                    || (n.enabled
                        && n.ctrl_id == UIA_ButtonControlTypeId.0
                        && is_submit_button_label(&n.norm)))
        })
    }

    fn find_option_node<'a>(nodes: &'a [UiaNode], option_label: &str) -> Option<&'a UiaNode> {
        let mut best: Option<(u32, &'a UiaNode)> = None;
        for n in nodes {
            if !n.enabled {
                continue;
            }
            let is_primary = n.ctrl_id == UIA_ButtonControlTypeId.0
                || n.ctrl_id == UIA_RadioButtonControlTypeId.0
                || n.ctrl_id == UIA_CheckBoxControlTypeId.0;
            let is_secondary = n.ctrl_id == UIA_ListItemControlTypeId.0;
            if !is_primary && !is_secondary {
                continue;
            }
            if let Some(score) = score_option_match(&n.name, option_label, is_primary) {
                // On equal score, prefer the later DOM node (live Q&A card sits at bottom of chat).
                if best.is_none_or(|(b, prev)| score > b || (score == b && n.idx > prev.idx)) {
                    best = Some((score, n));
                }
            }
        }
        best.map(|(_, n)| n)
    }

    fn invoke_generic_element(el: &IUIAutomationElement) -> bool {
        unsafe {
            if let Ok(inv) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            {
                if inv.Invoke().is_ok() {
                    return true;
                }
            }
            if let Ok(sel) = el
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            {
                if sel.Select().is_ok() {
                    return true;
                }
            }
            if let Ok(leg) = el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                UIA_LegacyIAccessiblePatternId,
            ) {
                if leg.DoDefaultAction().is_ok() {
                    return true;
                }
            }
            if let Ok(toggle) =
                el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            {
                if toggle.Toggle().is_ok() {
                    return true;
                }
            }
            false
        }
    }

    fn activate_option_node(node: &UiaNode) -> bool {
        unsafe {
            // Codex Desktop `[role="radio"]` pre-highlights option 1 (`aria-checked="true"`) on mount
            // while waiting for an explicit click to confirm/submit (`ew(e)`). Always dispatch a real
            // UIA click/default-action on RadioButton controls!
            if node.ctrl_id == UIA_RadioButtonControlTypeId.0 {
                if let Ok(inv) =
                    node.element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                {
                    if inv.Invoke().is_ok() {
                        return true;
                    }
                }
                if let Ok(leg) =
                    node.element
                        .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                            UIA_LegacyIAccessiblePatternId,
                        )
                {
                    if leg.DoDefaultAction().is_ok() {
                        return true;
                    }
                }
                if let Ok(sel) = node
                    .element
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                {
                    if sel.Select().is_ok() {
                        return true;
                    }
                }
                return false;
            }

            // CheckBox / toggleable Button (Claude Desktop `AskUserQuestion` & multi-select options):
            // check `ToggleState_On` first so we never untoggle an already-checked box.
            if let Ok(toggle) =
                node.element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
            {
                let already_on = toggle
                    .CurrentToggleState()
                    .map(|s| s == ToggleState_On)
                    .unwrap_or(false);
                if already_on {
                    return true;
                }
                if toggle.Toggle().is_ok() {
                    return true;
                }
            }
            invoke_generic_element(&node.element)
        }
    }

    fn invoke_submit_button(nodes: &[UiaNode], min_after_idx: usize) -> bool {
        let mut best: Option<(u32, usize, &UiaNode)> = None;
        for n in nodes {
            if !n.enabled || n.ctrl_id != UIA_ButtonControlTypeId.0 {
                continue;
            }
            if let Some(base_score) = submit_button_score(&n.norm) {
                // Strongly prefer the Submit / Send all / Send button situated INSIDE/AFTER the
                // matched Q&A card in DOM order so an earlier card higher up in the chat is never clicked.
                let order_bonus = if n.idx >= min_after_idx { 30 } else { 0 };
                let total_score = base_score + order_bonus;
                if best.is_none_or(|(b_score, b_idx, _)| {
                    total_score > b_score || (total_score == b_score && n.idx > b_idx)
                }) {
                    best = Some((total_score, n.idx, n));
                }
            }
        }
        let Some((_, _, target)) = best else {
            return false;
        };
        invoke_generic_element(&target.element)
    }

    fn invoke_button(nodes: &[UiaNode], min_idx: usize, pred: impl Fn(&str) -> bool) -> bool {
        let mut best: Option<&UiaNode> = None;
        for n in nodes {
            if !n.enabled || n.ctrl_id != UIA_ButtonControlTypeId.0 {
                continue;
            }
            if pred(&n.norm) {
                if n.idx >= min_idx {
                    best = Some(n);
                    break;
                } else if best.is_none() {
                    best = Some(n);
                }
            }
        }
        best.is_some_and(|n| invoke_generic_element(&n.element))
    }

    fn fill_custom_edit(nodes: &[UiaNode], text: &str) -> Option<usize> {
        for n in nodes.iter().rev() {
            if !n.enabled || n.ctrl_id != UIA_EditControlTypeId.0 {
                continue;
            }
            if !is_custom_edit_label(&n.norm) {
                continue;
            }
            unsafe {
                if let Ok(val) =
                    n.element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                {
                    let bstr = BSTR::from(text);
                    if val.SetValue(&bstr).is_ok() {
                        return Some(n.idx);
                    }
                }
            }
        }
        None
    }

    /// Safely fills an empty main chat composer `Edit` box (e.g. Grok Bot `Prompt`) without
    /// ever overwriting an existing draft or clicking ambiguous email/card Send buttons.
    fn prefill_empty_chat_composer(nodes: &[UiaNode], text: &str) -> bool {
        for n in nodes.iter().rev() {
            if !n.enabled || n.ctrl_id != UIA_EditControlTypeId.0 {
                continue;
            }
            if !is_chat_composer_edit_label(&n.norm) {
                continue;
            }
            unsafe {
                if let Ok(val) =
                    n.element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                {
                    let existing = val
                        .CurrentValue()
                        .map(|b| b.to_string())
                        .unwrap_or_default();
                    if !existing.trim().is_empty() && existing.trim() != text.trim() {
                        return false;
                    }
                    let bstr = BSTR::from(text);
                    if val.SetValue(&bstr).is_ok() {
                        let _ = n.element.SetFocus();
                        return true;
                    }
                }
            }
        }
        false
    }

    /// If a provider desktop app (`ChatGPT.exe`, `claude.exe`, `Antigravity.exe`, `Grok Bot.exe`)
    /// is open on a different conversation tab, finds the matching sidebar thread button and switches
    /// to it via background UIA (`InvokePattern`) so Q&A delivery succeeds without manual tab hunting.
    fn try_switch_to_session_tab(
        uia: &IUIAutomation,
        hwnd: isize,
        nodes: &[UiaNode],
        session_title: &str,
    ) -> Option<Vec<UiaNode>> {
        let mut best: Option<(u32, &UiaNode)> = None;
        for n in nodes {
            if !n.enabled {
                continue;
            }
            let is_btn_or_tab = n.ctrl_id == UIA_ButtonControlTypeId.0
                || n.ctrl_id == UIA_TabItemControlTypeId.0
                || n.ctrl_id == UIA_TreeItemControlTypeId.0
                || n.ctrl_id == UIA_HyperlinkControlTypeId.0;
            let is_list_item = n.ctrl_id == UIA_ListItemControlTypeId.0;
            if !is_btn_or_tab && !is_list_item {
                continue;
            }
            if let Some(score) = score_sidebar_thread_match(&n.name, session_title, is_btn_or_tab) {
                if best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, n));
                }
            }
        }
        let (_, target) = best?;
        if !invoke_generic_element(&target.element) {
            return None;
        }
        thread::sleep(Duration::from_millis(450));
        Some(snapshot_window_nodes(uia, hwnd))
    }

    fn navigate_to_question(
        uia: &IUIAutomation,
        hwnd: isize,
        ans: &QaQuestionAnswer,
        max_steps: usize,
        min_card_idx: usize,
    ) -> Option<Vec<UiaNode>> {
        let mut nodes = snapshot_window_nodes(uia, hwnd);
        if nodes_match_question(&nodes, ans) {
            return Some(nodes);
        }
        // Step forward first (usual wizard flow).
        for _ in 0..max_steps {
            if !invoke_button(&nodes, min_card_idx, is_next_button_label) {
                break;
            }
            thread::sleep(Duration::from_millis(180));
            nodes = snapshot_window_nodes(uia, hwnd);
            if nodes_match_question(&nodes, ans) {
                return Some(nodes);
            }
        }
        // Step backward if the user had already advanced past this question in the app.
        for _ in 0..(max_steps + 2) {
            if !invoke_button(&nodes, min_card_idx, is_prev_button_label) {
                break;
            }
            thread::sleep(Duration::from_millis(180));
            nodes = snapshot_window_nodes(uia, hwnd);
            if nodes_match_question(&nodes, ans) {
                return Some(nodes);
            }
        }
        None
    }

    pub(super) fn bring_to_front(provider: &str, session_title: &str) -> bool {
        // From 80 it is the AI's own app, or a window that names this very chat.
        find_candidate_windows(provider, session_title)
            .iter()
            .find(|window| window.score >= 80)
            .is_some_and(|window| focus_hwnd(window.hwnd))
    }

    pub(super) fn deliver(
        provider: &str,
        session_title: &str,
        answers: &[QaQuestionAnswer],
    ) -> QaAnswerDeliveryResult {
        let label = provider_display_name(provider);
        let candidates = find_candidate_windows(provider, session_title);
        if candidates.is_empty() {
            return QaAnswerDeliveryResult {
                delivered: false,
                method: "unavailable".into(),
                message: format!(
                    "No open {label} window found — answer directly in your {label} session."
                ),
                answered_count: 0,
            };
        }

        let _com = ComGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() });
        let uia: IUIAutomation =
            match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
                Ok(u) => u,
                Err(_) => {
                    let _ = focus_hwnd(candidates[0].hwnd);
                    return QaAnswerDeliveryResult {
                        delivered: false,
                        method: "focused-window".into(),
                        message: format!("Focused {label} — submit your answers directly there."),
                        answered_count: 0,
                    };
                }
            };

        // Pass 1: check if any candidate window ALREADY shows the Q&A card on its active tab.
        let mut matched_window: Option<(&WindowCandidate, Vec<UiaNode>)> = None;
        let mut initial_snapshots: Vec<(&WindowCandidate, Vec<UiaNode>)> = Vec::new();
        for cand in &candidates {
            let nodes = snapshot_window_nodes(&uia, cand.hwnd);
            if nodes_match_any_question(&nodes, answers) {
                matched_window = Some((cand, nodes));
                break;
            }
            initial_snapshots.push((cand, nodes));
        }

        // Pass 2: if not visible yet, auto-switch to the matching sidebar thread tab in the
        // native provider desktop app (`score >= 80`, e.g. Codex `ChatGPT.exe`, `claude.exe`,
        // `Antigravity.exe`, `Grok Bot.exe`) and re-check!
        let mut switched_tab_win: Option<(&WindowCandidate, Vec<UiaNode>)> = None;
        if matched_window.is_none() && !session_title.trim().is_empty() {
            for (cand, nodes) in &initial_snapshots {
                if cand.score < 80 {
                    continue;
                }
                if let Some(after_switch) =
                    try_switch_to_session_tab(&uia, cand.hwnd, nodes, session_title)
                {
                    if nodes_match_any_question(&after_switch, answers) {
                        matched_window = Some((cand, after_switch));
                        break;
                    }
                    if switched_tab_win.is_none() {
                        switched_tab_win = Some((cand, after_switch));
                    }
                }
            }
        }

        let Some((win, initial_nodes)) = matched_window else {
            // Free-text chat reply fallback (e.g. Grok Bot `awaitingUserResponse`):
            // switch to the bot's tab, pre-fill its empty Prompt composer safely, and focus!
            if answers.len() == 1 && answers[0].selected_options.is_empty() {
                if let Some(reply) = answers[0]
                    .custom_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let target_pair = switched_tab_win
                        .as_ref()
                        .or_else(|| initial_snapshots.first());
                    if let Some((cand, nodes)) = target_pair {
                        let prefilled = prefill_empty_chat_composer(nodes, reply);
                        let _ = focus_hwnd(cand.hwnd);
                        return QaAnswerDeliveryResult {
                            delivered: false,
                            method: "focused-window".into(),
                            message: if prefilled {
                                format!(
                                    "Opened \"{session_title}\" in {label} with your reply ready — press Enter to send."
                                )
                            } else {
                                format!(
                                    "Focused {label} — press Enter or paste your reply in \"{session_title}\"."
                                )
                            },
                            answered_count: 0,
                        };
                    }
                }
            }

            let target_hwnd = switched_tab_win
                .map(|(c, _)| c.hwnd)
                .unwrap_or(candidates[0].hwnd);
            let focused = focus_hwnd(target_hwnd);
            let thread_hint = if session_title.trim().is_empty() {
                "this chat tab".to_string()
            } else {
                format!("\"{}\"", session_title.trim())
            };
            return QaAnswerDeliveryResult {
                delivered: false,
                method: if focused { "focused-window" } else { "unavailable" }.into(),
                message: format!(
                    "Focused {label} — open {thread_hint} and click Submit again (or answer in {label})."
                ),
                answered_count: 0,
            };
        };

        let mut applied = 0usize;
        let total = answers.len();
        let mut min_card_idx = answers
            .iter()
            .filter_map(|a| find_question_text_idx(&initial_nodes, a))
            .min()
            .unwrap_or(0);

        for (idx, ans) in answers.iter().enumerate() {
            let Some(nodes) =
                navigate_to_question(&uia, win.hwnd, ans, total + 1, min_card_idx)
            else {
                continue;
            };
            if let Some(q_idx) = find_question_text_idx(&nodes, ans) {
                min_card_idx = min_card_idx.max(q_idx);
            }
            let mut step_ok = false;
            if !ans.selected_options.is_empty() {
                for opt in &ans.selected_options {
                    if let Some(node) = find_option_node(&nodes, opt) {
                        min_card_idx = min_card_idx.max(node.idx);
                        if activate_option_node(node) {
                            step_ok = true;
                            thread::sleep(Duration::from_millis(160));
                        }
                    }
                }
            } else if let Some(custom) = ans
                .custom_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(edit_idx) = fill_custom_edit(&nodes, custom) {
                    min_card_idx = min_card_idx.max(edit_idx);
                    step_ok = true;
                    thread::sleep(Duration::from_millis(160));
                }
            }
            if step_ok {
                applied += 1;
            }

            // If another question remains and the UI didn't auto-advance after a short settle delay
            // (Codex Desktop auto-advances single-select after 180ms), click Next / Continue.
            if idx + 1 < total {
                thread::sleep(Duration::from_millis(320));
                let after = snapshot_window_nodes(&uia, win.hwnd);
                if !nodes_match_question(&after, &answers[idx + 1]) {
                    let _ = invoke_button(&after, min_card_idx, is_next_button_label);
                    thread::sleep(Duration::from_millis(220));
                }
            }
        }

        if applied == 0 {
            let _ = focus_hwnd(win.hwnd);
            return QaAnswerDeliveryResult {
                delivered: false,
                method: "focused-window".into(),
                message: format!(
                    "Focused {label} — couldn't match those option controls automatically."
                ),
                answered_count: 0,
            };
        }

        // Final submit: settle past Codex Desktop's 180ms single-select auto-submit timer, then
        // invoke the highest-priority enabled Submit / Submit ⏎ / Send all / Send button inside
        // the Q&A card if still visible, and verify the interactive Q&A controls actually cleared.
        thread::sleep(Duration::from_millis(280));
        let deadline = Instant::now() + Duration::from_millis(3_200);
        let mut submit_invoked = false;
        let mut prompt_cleared = false;

        while Instant::now() < deadline {
            let nodes = snapshot_window_nodes(&uia, win.hwnd);
            if !is_qa_prompt_still_open(&nodes, answers, min_card_idx) {
                prompt_cleared = true;
                break;
            }
            if !submit_invoked && invoke_submit_button(&nodes, min_card_idx) {
                submit_invoked = true;
                thread::sleep(Duration::from_millis(320));
                continue;
            }
            thread::sleep(Duration::from_millis(180));
        }

        if prompt_cleared {
            return QaAnswerDeliveryResult {
                delivered: true,
                method: "windows-uia".into(),
                message: format!(
                    "Submitted {} {} to {label}",
                    applied,
                    if applied == 1 { "answer" } else { "answers" }
                ),
                answered_count: applied,
            };
        }

        // Honest partial outcome: selections were applied in the app, but the dialog stayed open.
        let _ = focus_hwnd(win.hwnd);
        let cta = if total > 1 {
            "Send all / Submit"
        } else {
            "Send / Submit"
        };
        QaAnswerDeliveryResult {
            delivered: false,
            method: "focused-window".into(),
            message: format!(
                "Selected {applied}/{total} in {label} — finish or click {cta} in {label}."
            ),
            answered_count: applied,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa_ipc_preserves_camel_case_and_optional_answer_defaults() {
        let answers: Vec<QaQuestionAnswer> = automater_json::from_str(
            r#"[
                {"questionId":"a","questionText":"Choose"},
                {"questionId":"b","questionText":"Why?","selectedOptions":["Other"],"customText":"More"}
            ]"#,
        )
        .unwrap();
        assert_eq!(answers[0].question_id, "a");
        assert!(answers[0].selected_options.is_empty());
        assert_eq!(answers[0].custom_text, None);
        assert_eq!(answers[1].question_text, "Why?");
        assert_eq!(answers[1].selected_options, ["Other"]);
        assert_eq!(answers[1].custom_text.as_deref(), Some("More"));
        assert!(automater_json::from_str::<QaQuestionAnswer>(r#"{"questionText":"Choose"}"#).is_err());

        let reply = QaAnswerDeliveryResult {
            delivered: true,
            method: "hook".into(),
            message: "Sent".into(),
            answered_count: 2,
        };
        let expected: automater_json::Value = automater_json::from_str(
            r#"{"delivered":true,"method":"hook","message":"Sent","answeredCount":2}"#,
        )
        .unwrap();
        assert_eq!(automater_json::to_value(reply).unwrap(), expected);
    }

    #[test]
    fn scores_claude_codex_and_antigravity_option_names_and_excludes_nav_buttons() {
        let claude_opt_a =
            "Dark text Recommended Contrast goes from 1.8-2.9 to 4.7-8.6; 4.5 is the usual minimum.";
        let claude_opt_b =
            "Keep white text Nothing changes. These seven stay below the minimum.";
        assert!(score_option_match(claude_opt_a, "Dark text", true).unwrap() >= 100);
        assert!(score_option_match(claude_opt_b, "Keep white text", true).unwrap() >= 100);
        assert!(score_option_match(claude_opt_a, "Keep white text", true).is_none());

        // Codex Desktop `{option} (Recommended)` accessibilityLabel
        let codex_opt =
            "Keep it protected until the screenshot session releases it (Recommended)";
        assert!(
            score_option_match(
                codex_opt,
                "Keep it protected until the screenshot session releases it",
                true
            )
            .unwrap()
                >= 100
        );

        // Primary Button/RadioButton role outranks secondary ListItem wrapper
        let btn = score_option_match(claude_opt_a, "Dark text", true).unwrap();
        let li = score_option_match(claude_opt_a, "Dark text", false).unwrap();
        assert!(btn > li);

        // Navigation & shortcut-badged buttons never match options
        assert!(score_option_match("Next question", "Next", true).is_none());
        assert!(score_option_match("Skip", "Skip", true).is_none());
        assert!(score_option_match("Submit", "Submit", true).is_none());
        assert!(score_option_match("Submit ⏎", "Submit", true).is_none());
        assert!(score_option_match("Submit⏎", "Submit", true).is_none());
        assert!(score_option_match("Continue ⏎", "Continue", true).is_none());
        assert!(score_option_match("Dismiss ESC", "Dismiss", true).is_none());
    }

    #[test]
    fn scores_provider_windows_across_all_four_ecosystems() {
        assert_eq!(
            score_provider_window("automater-mini", "Automater Mini", "claude", "Lite: make accent"),
            0
        );
        // Claude
        let exact_claude = score_provider_window(
            "claude",
            "Lite: make accent button text readable in dark themes - Claude",
            "claude",
            "Lite: make accent button text readable in dark themes",
        );
        let other_claude =
            score_provider_window("claude", "Other thread - Claude", "claude", "Lite: make accent");
        let cursor =
            score_provider_window("Cursor", "automater - Cursor", "claude", "Lite: make accent");
        assert!(exact_claude > other_claude);
        assert!(other_claude > cursor);

        // OpenAI Codex Desktop MSIX runs as `ChatGPT.exe` under `WindowsApps\OpenAI.Codex_*`!
        let codex_msix = score_provider_window_with_path(
            "ChatGPT",
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1218.5643.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
            "ChatGPT",
            "codex",
            "IMPROVEMENTS - LITE APP",
        );
        let codex_ide = score_provider_window_with_path(
            "Cursor",
            r"C:\Users\alice\AppData\Local\Programs\cursor\Cursor.exe",
            "automater - Cursor",
            "codex",
            "IMPROVEMENTS - LITE APP",
        );
        assert!(codex_msix >= 115);
        assert!(codex_msix > codex_ide);

        // Antigravity & Grok Bot
        let agy_win = score_provider_window_with_path(
            "Antigravity",
            r"C:\Users\alice\AppData\Local\Programs\Antigravity\Antigravity.exe",
            "Forecast App Integration (WSL: ubuntu)",
            "antigravity",
            "Forecast App Integration",
        );
        assert!(agy_win >= 180);

        let grok_bot_win = score_provider_window_with_path(
            "Grok Bot",
            r"C:\Users\alice\AppData\Local\Programs\Grok Bot\Grok Bot.exe",
            "Grok Bot",
            "grok-bot",
            "Marketing · Head of Marketing",
        );
        assert!(grok_bot_win >= 120);
        assert_eq!(provider_display_name("grok-bot"), "Grok Bot");
        assert_eq!(provider_display_name("antigravity"), "Antigravity");
    }

    #[test]
    fn matches_sidebar_thread_buttons_safely_across_codex_claude_and_grok_bot() {
        // Codex Desktop sidebar button & ListItem
        assert!(
            score_sidebar_thread_match("IMPROVEMENTS - LITE APP", "IMPROVEMENTS - LITE APP", true)
                .unwrap()
                >= 120
        );
        assert!(
            score_sidebar_thread_match(
                "IMPROVEMENTS - LITE APPNeeds input",
                "IMPROVEMENTS - LITE APP",
                false
            )
            .is_some()
        );

        // Claude Desktop nested-session sidebar button MUST match, while `More options` & `rename session` MUST NOT!
        assert!(
            score_sidebar_thread_match(
                "Hide nested sessions Automater Mobile intro video",
                "Automater Mobile intro video",
                true
            )
            .unwrap()
                >= 110
        );
        assert!(
            score_sidebar_thread_match(
                "Show 3 nested sessions, 1 unread, 2 working Phone says 'Delivery is unclear' after a sent reply",
                "Phone says 'Delivery is unclear' after a sent reply",
                true
            )
            .is_some()
        );
        assert!(
            score_sidebar_thread_match(
                "More options for Automater Mobile intro video",
                "Automater Mobile intro video",
                true
            )
            .is_none()
        );
        assert!(
            score_sidebar_thread_match(
                "Automater Mobile intro video, rename session",
                "Automater Mobile intro video",
                true
            )
            .is_none()
        );

        // Grok Bot sidebar button with `, Unread activity` suffix
        assert!(
            score_sidebar_thread_match(
                "Marketing · Head of Markering, Unread activity",
                "Marketing · Head of Markering",
                true
            )
            .unwrap()
                >= 110
        );
    }

    #[test]
    fn recognizes_submit_next_prev_and_shortcut_badged_labels() {
        assert!(is_submit_button_label("send all"));
        assert!(is_submit_button_label("send"));
        assert!(submit_button_score("send all").unwrap() > submit_button_score("send").unwrap());
        // Codex Desktop `Submit ⏎` & `Submit⏎` & `Continue ⏎`
        assert!(is_submit_button_label("submit"));
        assert!(is_submit_button_label("submit ⏎"));
        assert!(is_submit_button_label("submit⏎"));
        assert!(is_submit_button_label("submit answers"));
        assert!(is_submit_button_label("send answer"));
        assert!(is_next_button_label("continue ⏎"));
        assert!(is_next_button_label("continue⏎"));
        assert!(is_next_button_label("next question"));
        assert!(is_next_button_label("next"));
        assert!(is_prev_button_label("previous question"));
        assert!(is_custom_edit_label("something else"));
        // Never match chat composer or unrelated buttons
        assert!(!is_submit_button_label("send message"));
        assert!(!is_submit_button_label("send feedback"));
        assert!(!is_submit_button_label("skip"));
        assert!(score_option_match("Send all", "Send all", true).is_none());

        // Antigravity leading `(Recommended)` & numbered/lettered UIA options match at full priority!
        assert!(
            score_option_match(
                "(Recommended) Wire JEV Pre-Flight into Hosted AI Gateway",
                "Wire JEV Pre-Flight into Hosted AI Gateway",
                true
            )
            .unwrap()
                >= 115
        );
        assert!(
            score_option_match(
                "1. (Recommended) Wire JEV Pre-Flight into Hosted AI Gateway",
                "Wire JEV Pre-Flight into Hosted AI Gateway",
                true
            )
            .unwrap()
                >= 115
        );
        assert!(
            score_option_match(
                "A. Eight icons Automate joins once it is installed",
                "Eight icons",
                true
            )
            .unwrap()
                >= 105
        );
    }
}
