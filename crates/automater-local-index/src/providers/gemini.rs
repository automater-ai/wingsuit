// SPDX-License-Identifier: MIT
//! Gemini CLI transcript reader (`~/.gemini/tmp/**`).
//! Supports single-JSON chat snapshots (`chats/session-*.json`), `logs.json`,
//! and append-only `$set` JSONL snapshots. Strips thoughts and tool calls.

use crate::discover::iso_from_millis;
use crate::providers::{file_stem, finalize_session, read_source_text, strip_scaffolding};
use crate::types::{IndexedMessage, ParsedSession, ProviderId, Role, SourceFile};
use automater_json::{Map, Value};

fn flatten_text(value: &Value, depth: usize) -> String {
    if depth > 16 {
        return String::new();
    }
    match value {
        Value::String(s) => strip_scaffolding(s),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                // Skip thought/functionCall/functionResponse objects.
                if let Some(obj) = item.as_object() {
                    if obj.get("thought").and_then(Value::as_bool) == Some(true)
                        || obj.contains_key("functionCall")
                        || obj.contains_key("functionResponse")
                        || obj.contains_key("toolCalls")
                    {
                        return None;
                    }
                }
                let text = flatten_text(item, depth + 1);
                (!text.is_empty()).then_some(text)
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(obj) => {
            if obj.get("thought").and_then(Value::as_bool) == Some(true) {
                return String::new();
            }
            for key in ["text", "content", "parts", "message"] {
                if let Some(v) = obj.get(key) {
                    let text = flatten_text(v, depth + 1);
                    if !text.is_empty() {
                        return text;
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn parse_role(obj: &Map<String, Value>) -> Option<Role> {
    let raw = obj
        .get("type")
        .or_else(|| obj.get("role"))
        .and_then(Value::as_str)?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "user" | "human" => Some(Role::User),
        "gemini" | "model" | "assistant" => Some(Role::Assistant),
        _ => None,
    }
}

fn parse_append_only_jsonl(raw: &str) -> Option<Value> {
    let mut state: Option<Map<String, Value>> = None;
    let mut messages: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = automater_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(Value::Object(patch)) = obj.get("$set") {
            let map = state.get_or_insert_with(Map::new);
            for (k, v) in patch {
                map.insert(k.clone(), v.clone());
            }
        } else if obj.contains_key("messages") || obj.contains_key("sessionId") {
            state = Some(obj);
        } else if parse_role(&obj).is_some() {
            messages.push(Value::Object(obj));
        }
    }
    let mut map = state.unwrap_or_default();
    if !messages.is_empty() && !map.contains_key("messages") {
        map.insert("messages".to_string(), Value::Array(messages));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

pub fn parse(file: &SourceFile) -> Option<ParsedSession> {
    let raw = read_source_text(file)?;
    let root = automater_json::from_str::<Value>(&raw)
        .ok()
        .or_else(|| parse_append_only_jsonl(&raw))?;

    let (session_id, project_raw, explicit_title, rows): (
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<&Value>,
    ) = match &root {
        Value::Object(obj) => {
            let id = obj
                .get("sessionId")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let cwd = obj
                .get("projectPath")
                .or_else(|| obj.get("cwd"))
                .or_else(|| obj.get("workspacePath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let title = obj
                .get("summary")
                .or_else(|| obj.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let list = obj
                .get("messages")
                .or_else(|| obj.get("history"))
                .and_then(Value::as_array)
                .map(|a| a.iter().collect())
                .unwrap_or_default();
            (id, cwd, title, list)
        }
        Value::Array(arr) => (None, None, None, arr.iter().collect()),
        _ => return None,
    };

    let mut messages = Vec::new();
    for item in rows {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(role) = parse_role(obj) else {
            continue;
        };
        let content_val = obj
            .get("content")
            .or_else(|| obj.get("parts"))
            .or_else(|| obj.get("message"))
            .or_else(|| obj.get("text"));
        let Some(text) = content_val
            .map(|v| flatten_text(v, 0))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let at = obj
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

    let native_id = session_id.unwrap_or_else(|| file_stem(&file.path));
    let fallback_ts = iso_from_millis(file.mtime_ms);
    finalize_session(
        ProviderId::Gemini,
        native_id,
        project_raw,
        explicit_title,
        false,
        messages,
        fallback_ts.clone(),
        fallback_ts,
    )
}
