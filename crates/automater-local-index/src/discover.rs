// SPDX-License-Identifier: MIT
//! Budgeted, read-only file discovery for the Core 5 local providers:
//! Claude Code, OpenAI Codex, Gemini CLI, Grok CLI, and Grok Bot.

use crate::paths::IndexEnv;
use crate::providers::grok_bot::grok_bot_agent_id_from_path;
use crate::types::{IndexConfig, ProviderId, SourceFile, MAX_SOURCE_FILE_BYTES};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

const MAX_WALK_DEPTH: usize = 8;

#[derive(Clone, Debug, Default)]
pub struct Discovery {
    pub files: Vec<SourceFile>,
    pub stopped_early: bool,
}

fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn expired(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

fn extra_roots_for(config: &IndexConfig, provider: ProviderId) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (key, dirs) in &config.extra_roots {
        if ProviderId::parse(key) == Some(provider) {
            for dir in dirs {
                let trimmed = dir.trim();
                if !trimmed.is_empty() {
                    out.push(PathBuf::from(trimmed));
                }
            }
        }
    }
    out
}

fn claude_roots(env: &IndexEnv, config: &IndexConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(cfg) = env.var("CLAUDE_CONFIG_DIR") {
        roots.push(PathBuf::from(cfg).join("projects"));
    } else if let Some(home) = &env.home {
        roots.push(home.join(".claude").join("projects"));
    }
    roots.extend(extra_roots_for(config, ProviderId::Claude));
    roots
}

fn codex_roots(env: &IndexEnv, config: &IndexConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = env.var("CODEX_SESSIONS_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(codex_home) = env.var("CODEX_HOME") {
        let base = PathBuf::from(codex_home);
        roots.push(base.join("sessions"));
        roots.push(base.join("archived_sessions"));
    } else if let Some(home) = &env.home {
        let base = home.join(".codex");
        roots.push(base.join("sessions"));
        roots.push(base.join("archived_sessions"));
    }
    roots.extend(extra_roots_for(config, ProviderId::Codex));
    roots
}

fn gemini_roots(env: &IndexEnv, config: &IndexConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = env.var("GEMINI_DIR") {
        roots.push(PathBuf::from(dir).join("tmp"));
    } else if let Some(home) = &env.home {
        roots.push(home.join(".gemini").join("tmp"));
    }
    roots.extend(extra_roots_for(config, ProviderId::Gemini));
    roots
}

fn grok_cli_roots(env: &IndexEnv, config: &IndexConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = env.var("GROK_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(home) = &env.home {
        roots.push(home.join(".grok").join("sessions"));
    }
    roots.extend(extra_roots_for(config, ProviderId::Grok));
    roots
}

fn grok_bot_roots(env: &IndexEnv, config: &IndexConfig) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = env.var("GROK_BOT_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(app_data) = &env.app_data {
        roots.push(app_data.join("Grok Bot").join("sand-client-persistence"));
    } else if let Some(home) = &env.home {
        roots.push(
            home.join("AppData")
                .join("Roaming")
                .join("Grok Bot")
                .join("sand-client-persistence"),
        );
    }
    roots.extend(extra_roots_for(config, ProviderId::GrokBot));
    roots
}

fn push_if_file(
    provider: ProviderId,
    path: PathBuf,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<SourceFile>,
) {
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return;
    };
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_SOURCE_FILE_BYTES {
        return;
    }
    if seen.insert(path.clone()) {
        out.push(SourceFile {
            provider,
            path,
            size: meta.len(),
            mtime_ms: mtime_ms(&meta),
        });
    }
}

fn walk_matching(
    provider: ProviderId,
    roots: &[PathBuf],
    deadline: Option<Instant>,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<SourceFile>,
    predicate: impl Fn(&Path) -> bool,
) -> bool {
    for root in roots {
        if expired(deadline) {
            return true;
        }
        // Reject symlinked root directories so discovery never escapes roots.
        let Ok(root_meta) = fs::symlink_metadata(root) else {
            continue;
        };
        if !root_meta.file_type().is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .max_depth(MAX_WALK_DEPTH)
            .into_iter()
            .filter_map(Result::ok)
        {
            if expired(deadline) {
                return true;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if predicate(path) {
                push_if_file(provider, path.to_path_buf(), seen, out);
            }
        }
    }
    false
}

fn is_grok_cli_history_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if !matches!(
        name,
        "chat_history" | "chat_history.json" | "chat_history.jsonl" | "history.jsonl"
    ) {
        return false;
    }
    // Skip automated CLI quota-probe scratch sessions.
    let norm = path.to_string_lossy().to_ascii_lowercase();
    !norm.contains("quota-probe")
}

fn is_gemini_transcript_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name == "logs.json" {
        return true;
    }
    let ext_ok = name.ends_with(".json") || name.ends_with(".jsonl");
    if !ext_ok {
        return false;
    }
    // Session snapshots live under `chats/` or start with `session-`.
    let in_chats = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        == Some("chats");
    in_chats || name.starts_with("session-")
}

fn is_codex_rollout(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
}

fn is_claude_transcript(path: &Path) -> bool {
    let is_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    if !is_ext {
        return false;
    }
    // Skip non-conversation Claude workflow event journals.
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if file_name.eq_ignore_ascii_case("journal.jsonl") {
        return false;
    }
    true
}

fn walk_grok_bot(
    roots: &[PathBuf],
    deadline: Option<Instant>,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<SourceFile>,
) -> bool {
    for root in roots {
        if expired(deadline) {
            return true;
        }
        let Ok(root_meta) = fs::symlink_metadata(root) else {
            continue;
        };
        if !root_meta.file_type().is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            if expired(deadline) {
                return true;
            }
            let path = entry.path();
            if grok_bot_agent_id_from_path(&path).is_some() {
                push_if_file(ProviderId::GrokBot, path, seen, out);
            }
        }
    }
    false
}

/// Discover every readable transcript file for the enabled Core 5 providers.
/// Allocates a fair per-provider discovery slice and interleaves results
/// round-robin (newest-first within each provider) so bounded refreshes
/// always index recent sessions from every provider instead of starving on one.
pub fn discover(
    env: &IndexEnv,
    config: &IndexConfig,
    deadline: Option<Instant>,
) -> Discovery {
    let enabled: Vec<ProviderId> = ProviderId::ALL
        .into_iter()
        .filter(|p| config.allows_provider(*p))
        .collect();
    if enabled.is_empty() {
        return Discovery::default();
    }

    let mut seen = HashSet::new();
    let mut stopped_early = false;
    let mut per_provider: Vec<Vec<SourceFile>> = Vec::with_capacity(enabled.len());

    for (idx, provider) in enabled.iter().copied().enumerate() {
        let remaining_providers = (enabled.len() - idx) as u32;
        let slice_deadline = deadline.map(|end| {
            let now = Instant::now();
            if now >= end {
                now
            } else {
                let slice = (end - now) / remaining_providers;
                now + slice.max(std::time::Duration::from_millis(15)).min(end - now)
            }
        });
        let mut bucket = Vec::new();
        let hit = match provider {
            ProviderId::Claude => {
                let roots = claude_roots(env, config);
                walk_matching(
                    provider,
                    &roots,
                    slice_deadline,
                    &mut seen,
                    &mut bucket,
                    is_claude_transcript,
                )
            }
            ProviderId::Codex => {
                let roots = codex_roots(env, config);
                walk_matching(
                    provider,
                    &roots,
                    slice_deadline,
                    &mut seen,
                    &mut bucket,
                    is_codex_rollout,
                )
            }
            ProviderId::Gemini => {
                let roots = gemini_roots(env, config);
                walk_matching(
                    provider,
                    &roots,
                    slice_deadline,
                    &mut seen,
                    &mut bucket,
                    is_gemini_transcript_file,
                )
            }
            ProviderId::Grok => {
                let roots = grok_cli_roots(env, config);
                walk_matching(
                    provider,
                    &roots,
                    slice_deadline,
                    &mut seen,
                    &mut bucket,
                    is_grok_cli_history_file,
                )
            }
            ProviderId::GrokBot => {
                let roots = grok_bot_roots(env, config);
                walk_grok_bot(&roots, slice_deadline, &mut seen, &mut bucket)
            }
        };
        stopped_early |= hit;
        bucket.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms).then_with(|| a.path.cmp(&b.path)));
        if !bucket.is_empty() {
            per_provider.push(bucket);
        }
    }

    // Round-robin interleave newest-first across providers so bounded refreshes
    // always surface recent sessions from all active providers.
    let total: usize = per_provider.iter().map(Vec::len).sum();
    let mut files = Vec::with_capacity(total);
    let mut cursors = vec![0usize; per_provider.len()];
    let mut active = per_provider.len();
    while active > 0 {
        active = 0;
        for (i, bucket) in per_provider.iter().enumerate() {
            if cursors[i] < bucket.len() {
                files.push(bucket[cursors[i]].clone());
                cursors[i] += 1;
                if cursors[i] < bucket.len() {
                    active += 1;
                }
            }
        }
    }

    Discovery {
        files,
        stopped_early,
    }
}

/// Convert epoch milliseconds to an RFC-3339 UTC timestamp string.
pub fn iso_from_millis(ms: i64) -> Option<String> {
    let secs = ms.div_euclid(1000);
    let nanos = (ms.rem_euclid(1000) as u32) * 1_000_000;
    let dt = time::OffsetDateTime::from_unix_timestamp(secs)
        .ok()?
        .replace_nanosecond(nanos)
        .ok()?;
    dt.format(&time::format_description::well_known::Rfc3339)
        .ok()
}

pub fn now_iso() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    iso_from_millis(ms).unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}
