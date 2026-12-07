// SPDX-License-Identifier: MIT
//! Provider-specific read-only transcript parsers for the Core 5 local tools.
//! Every parser strips reasoning/thinking blocks and tool calls/results and
//! emits only human-visible `user` / `assistant` turns.

pub mod claude;
pub mod codex;
pub mod gemini;
pub mod grok_bot;
pub mod grok_cli;

use crate::types::{
    IndexedMessage, ParsedSession, ProviderId, Role, SourceFile, MAX_ASK_CHARS,
    MAX_SOURCE_FILE_BYTES, MAX_TITLE_CHARS,
};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

pub fn parse_source(file: &SourceFile) -> Option<ParsedSession> {
    match file.provider {
        ProviderId::Claude => claude::parse(file),
        ProviderId::Codex => codex::parse(file),
        ProviderId::Gemini => gemini::parse(file),
        ProviderId::Grok => grok_cli::parse(file),
        ProviderId::GrokBot => grok_bot::parse(file),
    }
}

/// Read a regular (non-symlink) file up to `limit` bytes as UTF-8 lossy text.
pub(crate) fn read_bounded_file(path: &Path, limit: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > limit {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    file.take(limit + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > limit {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn read_source_text(file: &SourceFile) -> Option<String> {
    read_bounded_file(&file.path, MAX_SOURCE_FILE_BYTES)
}

pub(crate) fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string()
}

pub(crate) fn project_basename(raw: &str) -> Option<String> {
    let cleaned = raw.trim().replace('\\', "/");
    let trimmed = cleaned.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed).trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

pub(crate) fn compress_whitespace(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut cut: String = taken.chars().take(max_chars.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        taken
    }
}

/// Strip injected `<system-reminder>...</system-reminder>` and
/// `<session_context>...</session_context>` wrapper blocks so scaffolding
/// never pollutes user prompts or search results.
pub(crate) fn strip_scaffolding(text: &str) -> String {
    let mut current = text.to_string();
    for tag in [
        "system-reminder",
        "session_context",
        "session_instructions",
        "user_info",
        "environment_context",
        "rules",
    ] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        loop {
            let lower = current.to_ascii_lowercase();
            let Some(start) = lower.find(&open) else {
                break;
            };
            if let Some(rel_end) = lower[start..].find(&close) {
                let end = start + rel_end + close.len();
                current.replace_range(start..end, "");
            } else {
                // Unclosed scaffolding tag at start of string: drop the rest of that line/block.
                current.truncate(start);
                break;
            }
        }
    }
    for wrapper in ["<user_query>", "</user_query>"] {
        current = current.replace(wrapper, "");
    }
    current.trim().to_string()
}

pub(crate) fn finalize_session(
    provider: ProviderId,
    native_id: String,
    project_raw: Option<String>,
    explicit_title: Option<String>,
    is_subagent: bool,
    mut messages: Vec<IndexedMessage>,
    fallback_started: Option<String>,
    fallback_last: Option<String>,
) -> Option<ParsedSession> {
    if messages.is_empty() {
        return None;
    }
    for (idx, msg) in messages.iter_mut().enumerate() {
        msg.ordinal = idx as u32;
    }
    let first_user = messages
        .iter()
        .find(|m| m.role == Role::User && !m.text.trim().is_empty())
        .map(|m| m.text.as_str())
        .or_else(|| messages.first().map(|m| m.text.as_str()))
        .unwrap_or("");
    let ask = compress_whitespace(first_user, MAX_ASK_CHARS);
    let raw_title = explicit_title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            if !ask.is_empty() {
                ask.clone()
            } else {
                native_id.clone()
            }
        });
    let mut title = compress_whitespace(&raw_title, MAX_TITLE_CHARS);
    if is_subagent && !title.starts_with("Subagent:") {
        title = compress_whitespace(&format!("Subagent: {title}"), MAX_TITLE_CHARS);
    }
    let started_at = messages
        .iter()
        .find_map(|m| m.at.clone())
        .or(fallback_started);
    let last_at = messages
        .iter()
        .rev()
        .find_map(|m| m.at.clone())
        .or(fallback_last)
        .or_else(|| started_at.clone());
    let project = project_raw
        .as_deref()
        .and_then(project_basename)
        .filter(|p| !p.is_empty());
    Some(ParsedSession {
        id: format!("{}:{}", provider.as_str(), native_id),
        provider,
        project,
        project_raw,
        title,
        ask,
        started_at,
        last_at,
        is_subagent,
        messages,
    })
}
