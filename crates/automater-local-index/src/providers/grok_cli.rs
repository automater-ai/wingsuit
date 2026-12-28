// SPDX-License-Identifier: MIT
//! Grok CLI transcript reader (`~/.grok/sessions/**`).
//! Reads `chat_history` (JSON array or JSONL), sibling `summary.json` /
//! `prompt_context.json`, and `compaction/segment_<n>.md` verbatim turns.
//! Drops synthetic system/context scaffolding and tool request/function turns.

use crate::discover::iso_from_millis;
use crate::providers::{
    file_stem, finalize_session, read_bounded_file, read_source_text, strip_scaffolding,
};
use crate::types::{IndexedMessage, ParsedSession, ProviderId, Role, SourceFile};
use automater_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const SIDECAR_MAX_BYTES: u64 = 2 * 1024 * 1024;
const CONTINUATION_PREFIX: &str = "This session is being continued from a previous conversation";

fn parse_turn_heading(line: &str) -> Option<(usize, &'static str)> {
    let (num, role) = line.strip_prefix("### Turn ")?.split_once(" (")?;
    let role = role.strip_suffix(')')?;
    let idx: usize = num.parse().ok()?;
    let known = ["System", "Human", "Assistant", "Function"]
        .into_iter()
        .find(|k| *k == role)?;
    Some((idx, known))
}

fn read_compaction_segments(session_dir: &Path) -> Vec<Vec<(&'static str, String)>> {
    let dir = session_dir.join("compaction");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut numbered: Vec<(u64, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(digits) = s
            .strip_prefix("segment_")
            .and_then(|rest| rest.strip_suffix(".md"))
        else {
            continue;
        };
        if let Ok(n) = digits.parse::<u64>() {
            numbered.push((n, entry.path()));
        }
    }
    numbered.sort_by_key(|(n, _)| *n);

    let mut out = Vec::new();
    for (_, path) in numbered {
        let Some(text) = read_bounded_file(&path, SIDECAR_MAX_BYTES) else {
            continue;
        };
        let mut turns: Vec<(&'static str, Vec<&str>)> = Vec::new();
        let mut in_verbatim = false;
        for raw in text.lines() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if !in_verbatim {
                if line == "## Verbatim turns" {
                    in_verbatim = true;
                }
                continue;
            }
            if let Some((n, role)) = parse_turn_heading(line) {
                if n == turns.len() {
                    turns.push((role, Vec::new()));
                    continue;
                }
            }
            if let Some((_, lines)) = turns.last_mut() {
                lines.push(line);
            }
        }
        out.push(
            turns
                .into_iter()
                .map(|(r, lines)| (r, lines.join("\n").trim().to_string()))
                .collect(),
        );
    }
    out
}

fn strip_tool_request_lines(text: &str) -> String {
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| {
            let t = line.trim();
            !(t.starts_with("[tool_request:") && t.ends_with(']'))
        })
        .collect();
    strip_scaffolding(&filtered.join("\n"))
}

fn read_json_sidecar(dir: &Path, names: &[&str]) -> Option<Value> {
    for name in names {
        let path = dir.join(name);
        if let Some(raw) = read_bounded_file(&path, SIDECAR_MAX_BYTES) {
            if let Ok(v) = automater_json::from_str::<Value>(&raw) {
                return Some(v);
            }
        }
    }
    None
}

fn extract_entry_text(entry: &Value) -> Option<String> {
    if let Some(reason) = entry.get("synthetic_reason") {
        if !reason.is_null() && reason.as_bool() != Some(false) {
            return None;
        }
    }
    let content = entry
        .get("content")
        .or_else(|| entry.get("text"))
        .or_else(|| entry.get("message"))?;
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Object(obj) => obj
            .get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_default(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(Value::as_str) == Some("text") {
                    p.get("text").and_then(Value::as_str).map(ToOwned::to_owned)
                } else {
                    p.as_str().map(ToOwned::to_owned)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => return None,
    };
    let clean = strip_tool_request_lines(&raw);
    if clean.is_empty() || clean.starts_with(CONTINUATION_PREFIX) {
        None
    } else {
        Some(clean)
    }
}

pub fn parse(file: &SourceFile) -> Option<ParsedSession> {
    let raw = read_source_text(file)?;
    let session_dir = file.path.parent()?;
    let summary = read_json_sidecar(session_dir, &["summary.json", "summary"]);
    let context = read_json_sidecar(session_dir, &["prompt_context.json", "prompt_context"]);

    let native_id = session_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| file_stem(&file.path));

    let project_raw = summary
        .as_ref()
        .and_then(|s| s.get("info"))
        .and_then(|i| i.get("cwd"))
        .and_then(Value::as_str)
        .or_else(|| {
            context
                .as_ref()
                .and_then(|c| c.get("working_directory"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let is_subagent = context
        .as_ref()
        .and_then(|c| c.get("audience"))
        .and_then(Value::as_str)
        == Some("subagent")
        || native_id.to_ascii_lowercase().starts_with("subagent-");

    let explicit_title = summary
        .as_ref()
        .and_then(|s| s.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let created = summary
        .as_ref()
        .and_then(|s| s.get("created_at"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| iso_from_millis(file.mtime_ms));
    let updated = summary
        .as_ref()
        .and_then(|s| s.get("last_active_at").or_else(|| s.get("updated_at")))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| iso_from_millis(file.mtime_ms));

    let mut messages = Vec::new();
    let mut emitted = HashSet::new();

    for (seg_idx, turns) in read_compaction_segments(session_dir).into_iter().enumerate() {
        for (role_str, body) in turns {
            let role = match role_str {
                "Human" => Role::User,
                "Assistant" => Role::Assistant,
                _ => continue,
            };
            let clean = strip_tool_request_lines(&body);
            if clean.is_empty() || clean.starts_with(CONTINUATION_PREFIX) {
                continue;
            }
            if seg_idx > 0 && emitted.contains(&clean) {
                continue;
            }
            emitted.insert(clean.clone());
            messages.push(IndexedMessage {
                ordinal: 0,
                role,
                text: clean,
                at: created.clone(),
            });
        }
    }

    // Parse chat_history as either JSON array or JSONL.
    let entries: Vec<Value> = if let Ok(Value::Array(arr)) = automater_json::from_str::<Value>(&raw) {
        arr
    } else if let Ok(Value::Object(obj)) = automater_json::from_str::<Value>(&raw) {
        obj.get("messages")
            .or_else(|| obj.get("entries"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    } else {
        raw.lines()
            .filter_map(|line| automater_json::from_str::<Value>(line.trim()).ok())
            .collect()
    };

    for entry in entries {
        let role_raw = entry
            .get("role")
            .or_else(|| entry.get("sender"))
            .or_else(|| entry.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let role = match role_raw.to_ascii_lowercase().as_str() {
            "user" | "human" => Role::User,
            "assistant" | "model" | "grok" => Role::Assistant,
            _ => continue,
        };
        let Some(text) = extract_entry_text(&entry) else {
            continue;
        };
        if !emitted.is_empty() && emitted.contains(&text) {
            continue;
        }
        let at = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        messages.push(IndexedMessage {
            ordinal: 0,
            role,
            text,
            at,
        });
    }

    finalize_session(
        ProviderId::Grok,
        native_id,
        project_raw,
        explicit_title,
        is_subagent,
        messages,
        created,
        updated,
    )
}
