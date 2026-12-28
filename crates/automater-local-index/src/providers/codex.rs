// SPDX-License-Identifier: MIT
//! OpenAI Codex JSONL transcript reader (`~/.codex/sessions/**/rollout-*.jsonl`
//! and `archived_sessions`). Reads `session_meta` for id/cwd and `response_item`
//! user/assistant text messages; skips reasoning and tool calls/outputs.

use crate::discover::iso_from_millis;
use crate::providers::{file_stem, finalize_session, read_source_text, strip_scaffolding};
use crate::types::{IndexedMessage, ParsedSession, ProviderId, Role, SourceFile};
use automater_json::Value;

fn id_from_filename(stem: &str) -> String {
    // Matches `^rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-(.+)$`
    let b = stem.as_bytes();
    if b.len() > 28
        && b.starts_with(b"rollout-")
        && b[8..12].iter().all(u8::is_ascii_digit)
        && b[12] == b'-'
        && b[13..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'-'
        && b[16..18].iter().all(u8::is_ascii_digit)
        && b[18] == b'T'
        && b[19..21].iter().all(u8::is_ascii_digit)
        && b[21] == b'-'
        && b[22..24].iter().all(u8::is_ascii_digit)
        && b[24] == b'-'
        && b[25..27].iter().all(u8::is_ascii_digit)
        && b[27] == b'-'
    {
        return stem[28..].to_string();
    }
    stem.to_string()
}

fn extract_parts(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => {
            let clean = strip_scaffolding(s);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                if !matches!(kind, "input_text" | "output_text" | "text") {
                    continue;
                }
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    let clean = strip_scaffolding(text);
                    if !clean.is_empty() {
                        out.push(clean);
                    }
                }
            }
            let joined = out.join("\n\n");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

pub fn parse(file: &SourceFile) -> Option<ParsedSession> {
    let raw = read_source_text(file)?;
    let mut session_id: Option<String> = None;
    let mut project_raw: Option<String> = None;
    let mut messages = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(row) = automater_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        let at = row
            .get("timestamp")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        match row_type {
            "session_meta" => {
                if let Some(payload) = row.get("payload") {
                    if session_id.is_none() {
                        session_id = payload
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                    }
                    if project_raw.is_none() {
                        project_raw = payload
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                    }
                }
            }
            "response_item" => {
                let Some(payload) = row.get("payload") else {
                    continue;
                };
                if payload.get("type").and_then(Value::as_str) != Some("message") {
                    continue;
                }
                let role = match payload.get("role").and_then(Value::as_str) {
                    Some("user") => Role::User,
                    Some("assistant") => Role::Assistant,
                    _ => continue,
                };
                let Some(text) = payload.get("content").and_then(extract_parts) else {
                    continue;
                };
                messages.push(IndexedMessage {
                    ordinal: 0,
                    role,
                    text,
                    at,
                });
            }
            "event_msg" => {
                // Fallback for older Codex event_msg-only logs if no response_item emitted.
                let Some(payload) = row.get("payload") else {
                    continue;
                };
                let role = match payload.get("type").and_then(Value::as_str) {
                    Some("user_message") => Role::User,
                    Some("agent_message") => Role::Assistant,
                    _ => continue,
                };
                let text = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .map(strip_scaffolding)
                    .filter(|s| !s.is_empty());
                if let Some(text) = text {
                    // Avoid duplicating identical consecutive turn already emitted by response_item.
                    if messages
                        .last()
                        .is_some_and(|prev| prev.role == role && prev.text == text)
                    {
                        continue;
                    }
                    messages.push(IndexedMessage {
                        ordinal: 0,
                        role,
                        text,
                        at,
                    });
                }
            }
            _ => {}
        }
    }

    let native_id = session_id.unwrap_or_else(|| id_from_filename(&file_stem(&file.path)));
    let fallback_ts = iso_from_millis(file.mtime_ms);
    finalize_session(
        ProviderId::Codex,
        native_id,
        project_raw,
        None,
        false,
        messages,
        fallback_ts.clone(),
        fallback_ts,
    )
}
