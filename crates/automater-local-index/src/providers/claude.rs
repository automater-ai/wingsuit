// SPDX-License-Identifier: MIT
//! Claude Code JSONL transcript reader (`~/.claude/projects/**/*.jsonl`).
//! Skips `thinking`, `redacted_thinking`, `tool_use`, `tool_result`, and
//! metadata/summary scaffolding lines. Truncated last lines are skipped cleanly.

use crate::discover::iso_from_millis;
use crate::providers::{file_stem, finalize_session, read_source_text, strip_scaffolding};
use crate::types::{IndexedMessage, ParsedSession, ProviderId, Role, SourceFile};
use automater_json::Value;

fn extract_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => {
            let clean = strip_scaffolding(s);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    let clean = strip_scaffolding(text);
                    if !clean.is_empty() {
                        parts.push(clean);
                    }
                }
            }
            let joined = parts.join("\n\n");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn subagent_info(file: &SourceFile) -> Option<(String, String)> {
    let normalized = file.path.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let pos = parts.iter().rposition(|p| *p == "subagents")?;
    let parent_id = parts.get(pos.checked_sub(1)?)?;
    let stem = file_stem(&file.path);
    Some(((*parent_id).to_string(), stem))
}

pub fn parse(file: &SourceFile) -> Option<ParsedSession> {
    let raw = read_source_text(file)?;
    let subagent = subagent_info(file);
    let mut session_id: Option<String> = None;
    let mut project_raw: Option<String> = None;
    let mut explicit_title: Option<(u8, String)> = None;
    let mut messages = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(row) = automater_json::from_str::<Value>(trimmed) else {
            continue; // half-written trailing line or non-JSON line
        };
        if row.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        match row_type {
            "custom-title" => {
                if let Some(t) = row
                    .get("customTitle")
                    .or_else(|| row.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some((3, t.to_string()));
                }
                continue;
            }
            "ai-title" => {
                if explicit_title.as_ref().is_none_or(|(p, _)| *p <= 2) {
                    if let Some(t) = row
                        .get("aiTitle")
                        .or_else(|| row.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        explicit_title = Some((2, t.to_string()));
                    }
                }
                continue;
            }
            "summary" => {
                if explicit_title.as_ref().is_none_or(|(p, _)| *p <= 1) {
                    if let Some(t) = row
                        .get("summary")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        explicit_title = Some((1, t.to_string()));
                    }
                }
                continue;
            }
            _ => {}
        }
        if session_id.is_none() {
            session_id = row
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        if project_raw.is_none() {
            project_raw = row
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }

        let role = match row_type {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            _ => continue,
        };
        let content = row
            .get("message")
            .and_then(|m| m.get("content"))
            .or_else(|| row.get("content"));
        let Some(text) = content.and_then(extract_text) else {
            continue;
        };
        let at = row
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        messages.push(IndexedMessage {
            ordinal: 0,
            role,
            text,
            at,
        });
    }

    let (native_id, is_subagent) = if let Some((parent, stem)) = subagent {
        (format!("{parent}/{stem}"), true)
    } else {
        (session_id.unwrap_or_else(|| file_stem(&file.path)), false)
    };
    let fallback_ts = iso_from_millis(file.mtime_ms);
    finalize_session(
        ProviderId::Claude,
        native_id,
        project_raw,
        explicit_title.map(|(_, t)| t),
        is_subagent,
        messages,
        fallback_ts.clone(),
        fallback_ts,
    )
}
