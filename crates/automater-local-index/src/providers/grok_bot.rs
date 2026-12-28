// SPDX-License-Identifier: MIT
//! Grok Bot replica transcript reader (`%APPDATA%\Grok Bot\sand-client-persistence`).
//! Persistence keys are lowercase unpadded RFC 4648 base32; only
//! `*.transcript.replicas.<agent-uuid>` slices are read. Optional sibling
//! `.roster.last-roster` (512 KiB cap, read-only) supplies Bot display names.
//! Auth/session slices are never opened.

use crate::discover::iso_from_millis;
use crate::providers::{file_stem, finalize_session, read_bounded_file, read_source_text};
use crate::types::{IndexedMessage, ParsedSession, ProviderId, Role, SourceFile};
use automater_json::Value;
use std::collections::HashMap;
use std::path::Path;

const REPLICA_MARKER: &str = ".transcript.replicas.";
const ROSTER_SUFFIX: &str = ".roster.last-roster";
const ROSTER_MAX_BYTES: u64 = 512 * 1024;

pub(crate) fn base32_decode(input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    let (mut buffer, mut bits) = (0u32, 0u32);
    let mut bytes = Vec::with_capacity((input.len() * 5) / 8);
    for symbol in input.bytes() {
        let value = b"abcdefghijklmnopqrstuvwxyz234567"
            .iter()
            .position(|b| *b == symbol)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buffer >> bits) & 0xff) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn base32_encode(input: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let (mut buffer, mut bits) = (0u32, 0u32);
    let mut out = String::new();
    for byte in input.bytes() {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Extract the `<agent-uuid>` if `path`'s base32-decoded stem matches
/// `*.transcript.replicas.<agent-uuid>`.
pub fn grok_bot_agent_id_from_path(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let decoded = base32_decode(stem)?;
    let (_, id) = decoded.rsplit_once(REPLICA_MARKER)?;
    (!id.is_empty() && !id.contains('.')).then(|| id.to_string())
}

fn roster_bot_name(path: &Path, agent_id: &str) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let decoded = base32_decode(stem)?;
    let (prefix, _) = decoded.rsplit_once(REPLICA_MARKER)?;
    let roster_key = format!("{prefix}{ROSTER_SUFFIX}");
    let roster_stem = base32_encode(&roster_key);
    let dir = path.parent()?;
    let ext = path.extension().and_then(|e| e.to_str());
    let candidate = match ext {
        Some(ext) if !ext.is_empty() => dir.join(format!("{roster_stem}.{ext}")),
        _ => dir.join(&roster_stem),
    };
    let raw = read_bounded_file(&candidate, ROSTER_MAX_BYTES)?;
    let root: Value = automater_json::from_str(&raw).ok()?;
    let mut names: HashMap<String, String> = HashMap::new();
    let bots = root
        .get("value")
        .and_then(|v| v.get("bots").or_else(|| v.get("agents")).or_else(|| v.get("roster")))
        .and_then(Value::as_array)?;
    for bot in bots {
        let Some(id) = bot.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(name) = bot
            .get("name")
            .or_else(|| bot.get("displayName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            names.insert(id.to_string(), name.to_string());
        }
    }
    names.remove(agent_id)
}

pub fn parse(file: &SourceFile) -> Option<ParsedSession> {
    let raw = read_source_text(file)?;
    let root: Value = automater_json::from_str(&raw).ok()?;
    if root.get("schemaVersion").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let entries = root
        .get("value")
        .and_then(|v| v.get("entries"))
        .and_then(Value::as_array)?;
    let agent_id = grok_bot_agent_id_from_path(&file.path)
        .unwrap_or_else(|| file_stem(&file.path));
    let bot_name = roster_bot_name(&file.path, &agent_id);

    let mut rows: Vec<&Value> = entries.iter().filter(|v| v.is_object()).collect();
    rows.sort_by(|a, b| {
        let ta = a.get("timestampMs").and_then(Value::as_f64).unwrap_or(0.0);
        let tb = b.get("timestampMs").and_then(Value::as_f64).unwrap_or(0.0);
        ta.total_cmp(&tb)
    });

    let mut messages = Vec::new();
    for row in rows {
        let at = row
            .get("timestampMs")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .and_then(|ms| iso_from_millis(ms as i64));
        let (role, content) = match row.get("kind").and_then(Value::as_str) {
            Some("message") => {
                let role = match row.get("role").and_then(Value::as_str) {
                    None | Some("user") => Role::User,
                    Some("assistant") => Role::Assistant,
                    _ => continue,
                };
                (role, row.get("content").and_then(Value::as_str))
            }
            Some("send-message") => {
                let Some(payload) = row.get("message") else {
                    continue;
                };
                if payload.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                (Role::Assistant, payload.get("content").and_then(Value::as_str))
            }
            _ => continue,
        };
        let Some(text) = content.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        messages.push(IndexedMessage {
            ordinal: 0,
            role,
            text: text.to_string(),
            at,
        });
    }

    let fallback_ts = iso_from_millis(file.mtime_ms);
    finalize_session(
        ProviderId::GrokBot,
        agent_id,
        bot_name.clone(),
        bot_name,
        false,
        messages,
        fallback_ts.clone(),
        fallback_ts,
    )
}
