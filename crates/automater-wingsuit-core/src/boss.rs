// SPDX-License-Identifier: Apache-2.0
//! **Watchtower Boss Monitor** — Wingsuit's core differentiator: watching,
//! triaging, approving, steering, and coordinating ALL of your other AIs
//! (Claude sessions, Codex, Gemini CLI, GrokBots, CLI sessions, live terminal
//! Agent State Dots, paired/duet agents, and remote Cloud Computer sessions).
//!
//! Only **user-invoked parent chats** surface attention/Q&A alerts: subagents
//! (Claude `isSidechain` / `subagents/` / `claude-subagent`, Codex
//! `source.subagent`, Gemini `kind != "main"` / `parentSessionId`, agent-team
//! `parent-links.jsonl`, and isolated worker/probe homes) are filtered out.

use automater_json::{JsonDeserialize, JsonSerialize, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::UNIX_EPOCH,
};

use crate::chat_files::{list_dir, running_linux_homes, ChatFiles, Dates, Entry};
use crate::safety::matches_shell_hard_deny;

/// Mirrors `apps/desktop/src/lib/pty-derived-agent-state-dots.ts` plus `Blocked`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum AgentDotState {
    Blocked,
    Waiting,
    Working,
    Unread,
    Done,
}

impl AgentDotState {
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Blocked | Self::Waiting)
    }
}

/// Distinguishes structured Q&A input (`question`) from tool/shell approval (`approval`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum AgentPromptKind {
    #[default]
    Approval,
    Question,
}

/// One selectable answer option inside a structured Q&A prompt.
#[derive(Clone, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct AgentQuestionOption {
    pub label: String,
    pub description: Option<String>,
    pub recommended: bool,
    /// Optional multi-line ASCII/markdown layout preview shown beside the option list
    /// (e.g., Claude `AskUserQuestion` split-preview cards).
    pub preview: Option<String>,
}

/// One structured question from Claude `AskUserQuestion`, Codex `request_user_input`,
/// or Gemini `ask_user` / `ask_question`.
#[derive(Clone, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct AgentQuestionItem {
    pub id: String,
    pub header: Option<String>,
    pub question: String,
    pub multi_select: bool,
    pub options: Vec<AgentQuestionOption>,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct AgentSessionDot {
    pub session_id: String,
    /// e.g. `claude`, `codex`, `gemini`, `grok-bot`, `kimi`, `qwen`, `cursor`, `duet`, `cli`
    pub provider: String,
    pub title: String,
    pub workspace: Option<String>,
    pub state: AgentDotState,
    /// Live concise permission prompt or 1-line question preview if `state` is `Waiting` or `Blocked`.
    pub prompt: Option<String>,
    /// Distinguishes structured Q&A prompts (`question`) from approval gates (`approval`).
    pub prompt_kind: Option<AgentPromptKind>,
    /// Full structured Q&A questions (up to 6 questions, untruncated text + options + descriptions).
    pub questions: Option<Vec<AgentQuestionItem>>,
    /// `None` = local host; `Some("computer:<id>")` = Automater Cloud Computer / joined machine.
    pub target_host: Option<String>,
    pub updated_at_ms: u64,
}

/// Bounded autonomy policy for Boss supervision.
/// Defaults to [`SupervisorPolicy::NotifyAndAsk`] — never silently approves risky prompts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum SupervisorPolicy {
    /// Alert user via strip/HUD/voice; wait for explicit approval.
    #[default]
    NotifyAndAsk,
    /// Auto-approve strictly bounded read-only / local test prompts; escalate everything else.
    AutoApproveSafeTests,
    /// Guide-only: fly Wingsuit to the blocked session and explain, never send input.
    GuideOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum BossActionPolicy {
    AutoApprove { reason: String },
    EscalateToUser { reason: String },
    HardDeny { reason: String },
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct HandoffRecord {
    pub from_session_id: String,
    pub to_session_id: String,
    pub summary: String,
    pub at_ms: u64,
}

#[derive(Default)]
pub struct Watchtower {
    sessions: BTreeMap<String, AgentSessionDot>,
    /// Session IDs managed by `sync_scanned` (never prunes manually upserted/remote dots).
    scanned_ids: BTreeSet<String>,
    policies: BTreeMap<String, SupervisorPolicy>,
    default_policy: SupervisorPolicy,
    handoffs: Vec<HandoffRecord>,
}

impl Watchtower {
    pub fn new(default_policy: SupervisorPolicy) -> Self {
        Self {
            default_policy,
            ..Default::default()
        }
    }

    pub fn upsert_dot(&mut self, dot: AgentSessionDot) {
        self.scanned_ids.remove(&dot.session_id);
        self.sessions.insert(dot.session_id.clone(), dot);
    }

    pub fn remove_dot(&mut self, session_id: &str) {
        self.sessions.remove(session_id);
        self.scanned_ids.remove(session_id);
        self.policies.remove(session_id);
    }

    pub fn set_session_policy(&mut self, session_id: impl Into<String>, policy: SupervisorPolicy) {
        self.policies.insert(session_id.into(), policy);
    }

    pub fn policy_for(&self, session_id: &str) -> SupervisorPolicy {
        self.policies
            .get(session_id)
            .copied()
            .unwrap_or(self.default_policy)
    }

    /// Returns sessions ordered by urgency (`Blocked` -> `Waiting` -> `Working` -> `Unread` -> `Done`).
    pub fn list(&self, state_filter: Option<AgentDotState>) -> Vec<AgentSessionDot> {
        let mut items: Vec<_> = self
            .sessions
            .values()
            .filter(|d| state_filter.map(|f| d.state == f).unwrap_or(true))
            .cloned()
            .collect();
        items.sort_by(|a, b| a.state.cmp(&b.state).then(b.updated_at_ms.cmp(&a.updated_at_ms)));
        items
    }

    pub fn attention_count(&self) -> usize {
        self.sessions.values().filter(|d| d.state.needs_attention()).count()
    }

    /// Evaluates a pending prompt on a waiting/blocked AI session under the configured policy.
    pub fn evaluate_waiting_prompt(&self, session_id: &str) -> BossActionPolicy {
        let Some(dot) = self.sessions.get(session_id) else {
            return BossActionPolicy::EscalateToUser {
                reason: "unknown session".into(),
            };
        };
        if dot.prompt_kind == Some(AgentPromptKind::Question) {
            return BossActionPolicy::EscalateToUser {
                reason: "structured user question requires human answer".into(),
            };
        }
        let prompt = dot.prompt.as_deref().unwrap_or("");
        if matches_shell_hard_deny(prompt) || looks_destructive_agent_prompt(prompt) {
            return BossActionPolicy::HardDeny {
                reason: "destructive or credential-bearing agent prompt blocked".into(),
            };
        }
        match self.policy_for(session_id) {
            SupervisorPolicy::NotifyAndAsk | SupervisorPolicy::GuideOnly => {
                BossActionPolicy::EscalateToUser {
                    reason: "policy requires human approval".into(),
                }
            }
            SupervisorPolicy::AutoApproveSafeTests => {
                if looks_strictly_safe_test_or_read(prompt) {
                    BossActionPolicy::AutoApprove {
                        reason: "matched bounded local test/read-only allowlist".into(),
                    }
                } else {
                    BossActionPolicy::EscalateToUser {
                        reason: "prompt outside bounded safe-test allowlist".into(),
                    }
                }
            }
        }
    }

    pub fn record_handoff(&mut self, record: HandoffRecord) {
        self.handoffs.push(record);
    }

    pub fn recent_handoffs(&self) -> &[HandoffRecord] {
        &self.handoffs
    }

    /// Merges freshly scanned local AI sessions into Watchtower without wiping
    /// externally pushed or manually upserted dots, while pruning stale scanned
    /// local dots that aged out or were filtered out. Returns `true` if any dot changed.
    pub fn sync_scanned(&mut self, scanned: Vec<AgentSessionDot>) -> bool {
        let mut changed = false;
        let next_ids: BTreeSet<String> = scanned.iter().map(|d| d.session_id.clone()).collect();
        let stale: Vec<String> = self
            .scanned_ids
            .iter()
            .filter(|id| !next_ids.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            self.scanned_ids.remove(&id);
            if self.sessions.remove(&id).is_some() {
                changed = true;
            }
        }
        for dot in scanned {
            self.scanned_ids.insert(dot.session_id.clone());
            if self.sessions.get(&dot.session_id) != Some(&dot) {
                self.sessions.insert(dot.session_id.clone(), dot);
                changed = true;
            }
        }
        changed
    }
}

const MAX_HEAD_BYTES: u64 = 16 * 1024;
const MAX_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CODEX_TAIL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_OLDER_TAIL_BYTES: u64 = 512 * 1024;
const DEEP_TAIL_RECENCY_MS: u64 = 2 * 60 * 60 * 1000;
const MAX_ANTIGRAVITY_TAIL_BYTES: u64 = 256 * 1024;
const MAX_ANTIGRAVITY_FULL_TAIL_BYTES: u64 = 512 * 1024;
const MAX_GROK_TAIL_BYTES: u64 = 256 * 1024;
const MAX_GROK_ROSTER_BYTES: u64 = 512 * 1024;
const MAX_GEMINI_FILE_BYTES: u64 = 256 * 1024;
const MAX_LEDGER_BYTES: u64 = 256 * 1024;
const MAX_INDEX_BYTES: u64 = 2 * 1024 * 1024;
const CLAUDE_DESKTOP_HEAD_BYTES: u64 = 8 * 1024;
pub(crate) const ACTIVE_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
const WORKING_RECENCY_MS: u64 = 90 * 1000;
const MAX_QUESTIONS: usize = 6;
const MAX_OPTIONS: usize = 8;
const MAX_CANDIDATES_PER_PROVIDER: usize = 24;
const MAX_RETURNED_DOTS: usize = 20;

#[derive(Clone, Debug)]
enum CachedTranscriptEntry {
    SubagentOrSkipped,
    Dot {
        dot: AgentSessionDot,
        lookup_ids: Vec<String>,
        jsonl_title: Option<String>,
        fallback_title: String,
        idle_prompt: Option<String>,
    },
}

#[derive(Clone, Debug)]
struct CachedTranscriptScan {
    mtime_ms: u64,
    size: u64,
    /// Read the file again after this time, even if it did not change.
    until_ms: u64,
    entry: CachedTranscriptEntry,
}

/// While its file does not change, a chat can only go from working to done, by age.
fn settle(dot: &mut AgentSessionDot, idle_prompt: Option<String>, now_ms: u64) {
    if dot.state == AgentDotState::Working && now_ms.saturating_sub(dot.updated_at_ms) > WORKING_RECENCY_MS {
        dot.state = AgentDotState::Done;
        dot.prompt = idle_prompt;
    }
}

fn transcript_scan_cache() -> &'static Mutex<HashMap<PathBuf, CachedTranscriptScan>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedTranscriptScan>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn file_mtime_and_size(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    Some((mtime, size))
}

/// Date and size of a chat file, and whether the chat still counted as being worked in.
type DotStamp = (u64, u64, bool);

fn dot_cache() -> &'static Mutex<HashMap<PathBuf, (DotStamp, Option<AgentSessionDot>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (DotStamp, Option<AgentSessionDot>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What a file that did not change gave last time: `Some(None)` if that was no chat to show.
fn known_dot(path: &Path, stamp: DotStamp) -> Option<Option<AgentSessionDot>> {
    let cache = dot_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.get(path).filter(|known| known.0 == stamp).map(|known| known.1.clone())
}

fn remember_dot(path: &Path, stamp: DotStamp, dot: Option<AgentSessionDot>) {
    let mut cache = dot_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 512 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp, dot));
}

#[derive(Clone, Debug)]
struct DesktopTitleFileCache {
    mtime_ms: u64,
    size: u64,
    cli_session_id: Option<String>,
    title: Option<String>,
}

#[derive(Clone, Debug)]
struct CodexIndexFileCache {
    mtime_ms: u64,
    size: u64,
    titles: Arc<HashMap<String, String>>,
}

fn claude_desktop_title_cache() -> &'static Mutex<HashMap<PathBuf, DesktopTitleFileCache>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, DesktopTitleFileCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn codex_index_title_cache() -> &'static Mutex<HashMap<PathBuf, CodexIndexFileCache>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CodexIndexFileCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Platform default root for Claude Desktop's `claude-code-sessions` title store
/// (matches `claude_desktop_titles.rs` of Lite's chat search).
pub fn resolve_claude_desktop_sessions_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("Claude")
                .join("claude-code-sessions")
        })
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude-code-sessions")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return Some(
                PathBuf::from(xdg)
                    .join("Claude")
                    .join("claude-code-sessions"),
            );
        }
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("Claude")
                .join("claude-code-sessions")
        })
    }
}

fn normalize_thread_title(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Skip raw XML/scaffolding blocks or bare UUIDs.
    if trimmed.starts_with('<')
        || trimmed.starts_with("# AGENTS")
        || trimmed.starts_with("You are ")
        || is_bare_uuid(trimmed)
    {
        return None;
    }
    Some(truncate_preview(trimmed, 80))
}

fn is_bare_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn end_of_json_string(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            let Some((_, esc)) = chars.next() else {
                return None;
            };
            if esc == 'u' {
                for _ in 0..4 {
                    chars.next()?;
                }
            }
        } else if c == '"' {
            return Some(i);
        }
    }
    None
}

fn extract_json_string_field(haystack: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0;
    while search_from < haystack.len() {
        let rel = haystack[search_from..].find(&needle)?;
        let key_start = search_from + rel;
        let after_key = key_start + needle.len();
        let rest = haystack[after_key..].trim_start();
        if !rest.starts_with(':') {
            search_from = after_key;
            continue;
        }
        let after_colon = rest[1..].trim_start();
        if !after_colon.starts_with('"') {
            return None;
        }
        let end = end_of_json_string(after_colon)?;
        let fragment = &after_colon[..=end];
        return automater_json::from_str::<String>(fragment).ok();
    }
    None
}

fn extract_claude_desktop_title_head(path: &Path) -> Option<(String, String)> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(CLAUDE_DESKTOP_HEAD_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let prefix = String::from_utf8_lossy(&buf);
    let cli = extract_json_string_field(&prefix, "cliSessionId")?;
    let cli = cli.trim();
    if cli.is_empty() {
        return None;
    }
    let raw_title = extract_json_string_field(&prefix, "title")?;
    let title = normalize_thread_title(&raw_title)?;
    Some((cli.to_string(), title))
}

fn collect_claude_desktop_files(dir: &Path, depth: usize, out: &mut Vec<Entry>) {
    if depth == 0 {
        return;
    }
    for entry in list_dir(dir) {
        if entry.is_dir {
            collect_claude_desktop_files(&entry.path, depth - 1, out);
        } else if entry.name.starts_with("local_") && entry.name.ends_with(".json") {
            out.push(entry);
        }
    }
}

/// Reads updated Claude Desktop sidebar titles (`cliSessionId -> (title, mtime_ms)`)
/// using an in-memory `(mtime_ms, size)` cache so unchanged files cost zero disk reads.
fn load_claude_desktop_titles(root: &Path) -> HashMap<String, (String, u64)> {
    let mut out = HashMap::new();
    if !root.is_dir() {
        return out;
    }
    let mut files = Vec::new();
    collect_claude_desktop_files(root, 4, &mut files);
    let mut cache = claude_desktop_title_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut seen = HashSet::with_capacity(files.len());

    for Entry { path, mtime_ms, size, .. } in files {
        seen.insert(path.clone());

        if let Some(cached) = cache.get(&path) {
            if cached.mtime_ms == mtime_ms && cached.size == size {
                if let (Some(cli), Some(title)) = (&cached.cli_session_id, &cached.title) {
                    insert_fresher_title(&mut out, cli.clone(), title.clone(), mtime_ms);
                }
                continue;
            }
        }

        let extracted = extract_claude_desktop_title_head(&path);
        let (cli_session_id, title) = match extracted {
            Some((cli, title)) => {
                insert_fresher_title(&mut out, cli.clone(), title.clone(), mtime_ms);
                (Some(cli), Some(title))
            }
            None => (None, None),
        };
        cache.insert(
            path,
            DesktopTitleFileCache {
                mtime_ms,
                size,
                cli_session_id,
                title,
            },
        );
    }

    // Prune stale paths only under this root.
    cache.retain(|k, _| !k.starts_with(root) || seen.contains(k));
    out
}

fn insert_fresher_title(
    map: &mut HashMap<String, (String, u64)>,
    id: String,
    title: String,
    mtime_ms: u64,
) {
    match map.get(&id) {
        Some((_, prev_mtime)) if *prev_mtime > mtime_ms => {}
        _ => {
            map.insert(id, (title, mtime_ms));
        }
    }
}

/// Reads project-local Claude `sessions-index.json` (`sessionId -> title`).
fn load_claude_project_index_titles(project_dir: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let index_path = project_dir.join("sessions-index.json");
    let Ok(file) = fs::File::open(index_path) else {
        return out;
    };
    let mut raw = String::new();
    if file.take(MAX_LEDGER_BYTES).read_to_string(&mut raw).is_err() {
        return out;
    }
    let Ok(val) = automater_json::from_str::<Value>(raw.trim()) else {
        return out;
    };
    let entries = val
        .get("entries")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    let Some(entries) = entries else {
        return out;
    };
    for entry in entries {
        let Some(sid) = entry
            .get("sessionId")
            .or_else(|| entry.get("session_id"))
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let title = ["title", "customTitle", "displayName", "name", "summary", "firstPrompt"]
            .iter()
            .find_map(|k| entry.get(*k).and_then(Value::as_str).and_then(normalize_thread_title));
        if let Some(title) = title {
            out.insert(sid.to_string(), title);
        }
    }
    out
}

/// Reads `~/.codex/session_index.jsonl` (`id -> latest thread_name`), cached by `(mtime, size)`.
fn load_codex_session_index_titles(codex_home: &Path) -> Arc<HashMap<String, String>> {
    let index_path = codex_home.join("session_index.jsonl");
    let Ok(meta) = fs::metadata(&index_path) else {
        return Arc::default();
    };
    let size = meta.len();
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let mut cache = codex_index_title_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = cache.get(&index_path) {
        if cached.mtime_ms == mtime_ms && cached.size == size {
            return Arc::clone(&cached.titles);
        }
    }

    let mut titles = HashMap::new();
    if let Ok(mut file) = fs::File::open(&index_path) {
        // Tail-bound huge session_index.jsonl files so recent renames always win cleanly.
        if size > MAX_INDEX_BYTES {
            let _ = file.seek(SeekFrom::Start(size - MAX_INDEX_BYTES));
        }
        let mut buf = String::new();
        if file.read_to_string(&mut buf).is_ok() {
            let mut lines = buf.lines();
            if size > MAX_INDEX_BYTES {
                let _ = lines.next();
            }
            for line in lines {
                let Ok(v) = automater_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                let Some(id) = v
                    .get("id")
                    .or_else(|| v.get("sessionId"))
                    .or_else(|| v.get("thread_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let raw_name = v
                    .get("thread_name")
                    .or_else(|| v.get("title"))
                    .or_else(|| v.get("name"))
                    .and_then(Value::as_str);
                if let Some(title) = raw_name.and_then(normalize_thread_title) {
                    titles.insert(id.to_string(), title);
                }
            }
        }
    }

    let titles = Arc::new(titles);
    cache.insert(
        index_path,
        CodexIndexFileCache {
            mtime_ms,
            size,
            titles: Arc::clone(&titles),
        },
    );
    titles
}

fn extract_user_message_title(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => normalize_thread_title(s),
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str().and_then(normalize_thread_title) {
                    return Some(s);
                }
                if let Some(obj) = item.as_object() {
                    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(kind, "" | "text" | "input_text") {
                        if let Some(txt) = obj.get("text").and_then(Value::as_str) {
                            if let Some(clean) = normalize_thread_title(txt) {
                                return Some(clean);
                            }
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Platform default root for Grok Bot Desktop's `sand-client-persistence` roster store.
pub fn resolve_grok_bot_persistence_root(home_dir: Option<&Path>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let p = PathBuf::from(appdata)
                .join("Grok Bot")
                .join("sand-client-persistence");
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    home_dir.and_then(|h| {
        let p = h
            .join("AppData")
            .join("Roaming")
            .join("Grok Bot")
            .join("sand-client-persistence");
        p.is_dir().then_some(p)
    })
}

/// Scans real local Claude Code, Codex, Antigravity, Gemini CLI, Grok Bot, and Grok CLI
/// parent session files across the user's Windows home directory and those of running WSL systems
/// (read-only, bounded reads, `(mtime, size)` cached, zero credentials or network).
/// Walks all of them: a loop uses [`poll_local_ai_sessions`].
pub fn scan_local_ai_sessions(now_ms: u64) -> Vec<AgentSessionDot> {
    let Some(home) = local_home() else {
        return Vec::new();
    };
    let mut homes = vec![home.clone()];
    homes.extend(running_linux_homes().unwrap_or_default());
    let claude_desktop_root = resolve_claude_desktop_sessions_root();
    let grok_bot_root = resolve_grok_bot_persistence_root(Some(&home));
    scan_local_ai_sessions_with_all_roots(
        &homes,
        claude_desktop_root.as_deref(),
        grok_bot_root.as_deref(),
        now_ms,
    )
}

/// [`scan_local_ai_sessions`] for a loop that asks every few seconds: the same list, but most of
/// it from memory while nothing changes. `force` reads everything again.
pub fn poll_local_ai_sessions(now_ms: u64, force: bool) -> Vec<AgentSessionDot> {
    static POLL: OnceLock<Mutex<SessionPoll>> = OnceLock::new();
    let Some(home) = local_home() else {
        return Vec::new();
    };
    let mut poll = POLL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    poll.files.watch = true;
    poll.look(
        &home,
        resolve_claude_desktop_sessions_root().as_deref(),
        resolve_grok_bot_persistence_root(Some(&home)).as_deref(),
        running_linux_homes,
        now_ms,
        force,
    )
}

fn local_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Claude Desktop keeps a file for every chat it ever had, and only their titles come from there.
const DESKTOP_TITLES_GAP_MS: u64 = 30 * 1000;
/// Looking at a Linux system costs far more than at local files, so do it less often the longer
/// its chats have been quiet. A look also keeps an unused system running for up to 25 s: with the
/// longest gap it can still stop by itself.
const MIN_LINUX_GAP_MS: u64 = 4 * 1000;
const MAX_LINUX_GAP_MS: u64 = 30 * 1000;
const LINUX_QUIET_PER_GAP: u64 = 100;
/// How long the chats of a Linux system stay when nothing tells whether it still runs.
const LINUX_UNKNOWN_MS: u64 = 2 * 60 * 1000;

/// What [`poll_local_ai_sessions`] knows from its earlier looks.
#[derive(Default)]
struct SessionPoll {
    files: ChatFiles,
    desktop_titles: HashMap<String, (String, u64)>,
    titles_read_at_ms: u64,
    /// Date and size of each home's ledger when `child_ids` took its ids.
    ledgers: HashMap<PathBuf, Option<(u64, u64)>>,
    child_ids: HashSet<String>,
    linux_asked_at_ms: u64,
    /// The running Linux systems, by home folder.
    linux: BTreeMap<PathBuf, LinuxSystem>,
}

struct LinuxSystem {
    dots: Vec<AgentSessionDot>,
    looked_at_ms: u64,
    gap_ms: u64,
}

impl SessionPoll {
    /// `linux_homes` names the home folders of the running Linux systems, or `None` when that
    /// cannot be told right now.
    fn look(
        &mut self,
        home: &Path,
        claude_desktop_sessions_root: Option<&Path>,
        grok_bot_persistence_root: Option<&Path>,
        linux_homes: impl FnOnce() -> Option<Vec<PathBuf>>,
        now_ms: u64,
        force: bool,
    ) -> Vec<AgentSessionDot> {
        // `abs_diff`, so that a clock that was set back cannot stop the looks.
        let due = |last_ms: u64, gap_ms: u64| force || now_ms.abs_diff(last_ms) >= gap_ms;
        self.files.walk_all = force;
        if due(self.titles_read_at_ms, DESKTOP_TITLES_GAP_MS) {
            self.titles_read_at_ms = now_ms;
            self.desktop_titles = claude_desktop_sessions_root
                .map(load_claude_desktop_titles)
                .unwrap_or_default();
        }
        self.read_changed_ledger(home);
        let shortest_gap_ms = self.linux.values().map(|system| system.gap_ms).min();
        if due(self.linux_asked_at_ms, shortest_gap_ms.unwrap_or(MAX_LINUX_GAP_MS)) {
            self.linux_asked_at_ms = now_ms;
            if let Some(mut homes) = linux_homes() {
                self.linux.retain(|home, _| homes.contains(home));
                homes.retain(|home| self.linux.get(home).is_none_or(|system| due(system.looked_at_ms, system.gap_ms)));
                // All of them right away: a touch keeps a system running for about 10 s, so none
                // stops, only to be started again, while the ones before it are looked at.
                for home in &homes {
                    self.read_changed_ledger(home);
                }
                for home in homes {
                    self.look_at_linux(home, now_ms);
                }
            } else {
                self.linux.retain(|_, system| now_ms.abs_diff(system.looked_at_ms) < LINUX_UNKNOWN_MS);
            }
        }
        let home = [home.to_path_buf()];
        let mut dots = scan_homes(&home, now_ms, &self.child_ids, &self.desktop_titles, &mut self.files);
        dots.extend(self.linux.values().flat_map(|system| system.dots.iter().cloned()));
        if let Some(root) = grok_bot_persistence_root {
            scan_grok_bot_roster(root, now_ms, &mut dots);
        }
        rank_dots(dots)
    }

    fn look_at_linux(&mut self, home: PathBuf, now_ms: u64) {
        let homes = [home.clone()];
        let dots = scan_homes(&homes, now_ms, &self.child_ids, &self.desktop_titles, &mut self.files);
        let quiet_ms = now_ms.saturating_sub(dots.iter().map(|dot| dot.updated_at_ms).max().unwrap_or(0));
        let gap_ms = (quiet_ms / LINUX_QUIET_PER_GAP).clamp(MIN_LINUX_GAP_MS, MAX_LINUX_GAP_MS);
        self.linux.insert(home, LinuxSystem { dots, looked_at_ms: now_ms, gap_ms });
    }

    fn read_changed_ledger(&mut self, home: &Path) {
        let stamp = file_mtime_and_size(&agent_team_ledger(home));
        if self.ledgers.insert(home.to_path_buf(), stamp) != Some(stamp) {
            self.child_ids.extend(load_agent_team_child_ids(home));
        }
    }
}

/// Deterministic, temp-dir-testable AI fleet scanner rooted at `home_dir`.
pub fn scan_local_ai_sessions_in(home_dir: &Path, now_ms: u64) -> Vec<AgentSessionDot> {
    scan_local_ai_sessions_with_roots(home_dir, None, now_ms)
}

/// Full testable scanner allowing an explicit Claude Desktop `claude-code-sessions` root.
pub fn scan_local_ai_sessions_with_roots(
    home_dir: &Path,
    claude_desktop_sessions_root: Option<&Path>,
    now_ms: u64,
) -> Vec<AgentSessionDot> {
    let grok_bot_root = resolve_grok_bot_persistence_root(Some(home_dir));
    scan_local_ai_sessions_with_all_roots(
        &[home_dir.to_path_buf()],
        claude_desktop_sessions_root,
        grok_bot_root.as_deref(),
        now_ms,
    )
}

/// Multi-home testable scanner supporting Windows + WSL homes, Claude Desktop titles,
/// and Grok Bot `sand-client-persistence` roster detection.
pub fn scan_local_ai_sessions_with_all_roots(
    home_dirs: &[PathBuf],
    claude_desktop_sessions_root: Option<&Path>,
    grok_bot_persistence_root: Option<&Path>,
    now_ms: u64,
) -> Vec<AgentSessionDot> {
    let mut child_ids = HashSet::new();
    for home_dir in home_dirs {
        child_ids.extend(load_agent_team_child_ids(home_dir));
    }
    let claude_desktop_titles = claude_desktop_sessions_root
        .map(load_claude_desktop_titles)
        .unwrap_or_default();
    let mut files = ChatFiles::default();
    let mut raw_dots = scan_homes(home_dirs, now_ms, &child_ids, &claude_desktop_titles, &mut files);
    if let Some(grok_bot_root) = grok_bot_persistence_root {
        scan_grok_bot_roster(grok_bot_root, now_ms, &mut raw_dots);
    }
    rank_dots(raw_dots)
}

fn scan_homes(
    home_dirs: &[PathBuf],
    now_ms: u64,
    child_ids: &HashSet<String>,
    claude_desktop_titles: &HashMap<String, (String, u64)>,
    files: &mut ChatFiles,
) -> Vec<AgentSessionDot> {
    let mut raw_dots = Vec::new();
    for home_dir in home_dirs {
        let claude_root = home_dir.join(".claude").join("projects");
        if claude_root.is_dir() {
            scan_claude_projects(
                &claude_root,
                files,
                now_ms,
                child_ids,
                claude_desktop_titles,
                &mut raw_dots,
            );
        }
        let codex_home = home_dir.join(".codex");
        let codex_root = codex_home.join("sessions");
        if codex_root.is_dir() {
            let codex_titles = load_codex_session_index_titles(&codex_home);
            scan_codex_sessions(&codex_root, files, now_ms, child_ids, &codex_titles, &mut raw_dots);
        }
        let gemini_root = home_dir.join(".gemini").join("tmp");
        if gemini_root.is_dir() {
            scan_gemini_sessions(&gemini_root, files, now_ms, child_ids, &mut raw_dots);
        }
        for agy_sub in ["antigravity", "antigravity-cli"] {
            let agy_dir = home_dir.join(".gemini").join(agy_sub);
            let agy_brain = agy_dir.join("brain");
            if agy_brain.is_dir() {
                let (agy_titles, agy_probe_ids) = load_antigravity_summary_titles(&agy_dir);
                scan_antigravity_sessions(
                    &agy_brain,
                    files,
                    now_ms,
                    child_ids,
                    &agy_titles,
                    &agy_probe_ids,
                    &mut raw_dots,
                );
            }
        }
        // Strictly read-only scan of `~/.grok/sessions` only (never touches `~/.grok/downloads`).
        let grok_sessions = home_dir.join(".grok").join("sessions");
        if grok_sessions.is_dir() {
            scan_grok_cli_sessions(&grok_sessions, files, now_ms, child_ids, &mut raw_dots);
        }
    }
    raw_dots
}

fn rank_dots(raw_dots: Vec<AgentSessionDot>) -> Vec<AgentSessionDot> {
    // Deduplicate across Windows/WSL roots by `session_id`, keeping higher urgency / fresher mtime.
    let mut by_id: HashMap<String, AgentSessionDot> = HashMap::with_capacity(raw_dots.len());
    for dot in raw_dots {
        match by_id.get(&dot.session_id) {
            Some(existing)
                if (existing.state, std::cmp::Reverse(existing.updated_at_ms))
                    <= (dot.state, std::cmp::Reverse(dot.updated_at_ms)) => {}
            _ => {
                by_id.insert(dot.session_id.clone(), dot);
            }
        }
    }

    let mut dots: Vec<AgentSessionDot> = by_id.into_values().collect();
    dots.sort_by(|a, b| {
        a.state
            .cmp(&b.state)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
    });
    // Never evict an attention-needing (`Blocked` / `Waiting`) dot; cap non-attention tail cleanly.
    let attention_len = dots.iter().take_while(|d| d.state.needs_attention()).count();
    dots.truncate(MAX_RETURNED_DOTS.max(attention_len));
    dots
}

fn agent_team_ledger(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".automater")
        .join("agent-team")
        .join("parent-links.jsonl")
}

fn load_agent_team_child_ids(home_dir: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    // New links are added at the end.
    for line in read_tail_lines(&agent_team_ledger(home_dir), MAX_LEDGER_BYTES) {
        let Ok(v) = automater_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if let Some(child) = v.get("childSessionId").and_then(Value::as_str) {
            let trimmed = child.trim();
            if !trimmed.is_empty() {
                ids.insert(trimmed.to_string());
                if let Some((_, bare)) = trimmed.split_once(':') {
                    if !bare.is_empty() {
                        ids.insert(bare.to_string());
                    }
                }
            }
        }
    }
    ids
}

fn is_worker_or_probe_path(raw: &str) -> bool {
    let norm = raw.replace('\\', "/").to_ascii_lowercase();
    if norm.contains("/subagents/")
        || norm.contains("automater-doctor-probe")
        || norm.contains("/.automater/zai-claude-home/")
        || norm.contains("/.automater/minimax-claude-home/")
        || norm.contains("quota-probe")
    {
        return true;
    }
    false
}

fn file_mtime_ms(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as u64)
}

fn read_head_lines(path: &Path, max_bytes: u64) -> Vec<String> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = String::new();
    if file.take(max_bytes).read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    buf.lines().map(ToString::to_string).collect()
}

fn read_tail_lines(path: &Path, max_bytes: u64) -> Vec<String> {
    read_tail_lines_filtered(path, max_bytes, |_| true)
}

fn read_tail_lines_filtered(
    path: &Path,
    max_bytes: u64,
    keep: impl Fn(&str) -> bool,
) -> Vec<String> {
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let len = meta.len();
    if len > max_bytes {
        let _ = file.seek(SeekFrom::Start(len - max_bytes));
    }
    let mut bytes = Vec::with_capacity(len.min(max_bytes) as usize);
    if file.take(max_bytes).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&bytes);
    let mut iter = raw.lines();
    if len > max_bytes {
        // Drop potentially truncated first line after seeking into mid-file.
        let _ = iter.next();
    }
    iter.filter(|line| keep(line))
        .map(ToString::to_string)
        .collect()
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn strip_recommended_tag(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["(recommended)", "[recommended]"] {
        if lower.starts_with(prefix) {
            let rest = trimmed[prefix.len()..].trim_start_matches([' ', ':', '-', '–', '—']);
            if !rest.is_empty() {
                return (rest.trim().to_string(), true);
            }
        }
    }
    for suffix in ["(recommended)", "[recommended]"] {
        if lower.ends_with(suffix) {
            let cut = trimmed.len().saturating_sub(suffix.len());
            let rest = trimmed[..cut].trim_end_matches([' ', ':', '-', '–', '—']);
            if !rest.is_empty() {
                return (rest.trim().to_string(), true);
            }
        }
    }
    (trimmed.to_string(), false)
}

/// Preserves multi-line indentation and blank lines inside an option `preview` block
/// (e.g., ASCII sidebar wireframes) while normalizing CRLF and bounding length.
fn sanitize_option_preview(raw: &str, max_chars: usize) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').map(|l| l.trim_end()).collect();
    let first = lines.iter().position(|l| !l.trim().is_empty())?;
    let last = lines.iter().rposition(|l| !l.trim().is_empty())?;
    let joined = lines[first..=last].join("\n");
    if joined.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (idx, ch) in joined.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    Some(out)
}

fn parse_question_option(val: &Value) -> Option<AgentQuestionOption> {
    match val {
        Value::String(s) => {
            let (label, recommended) = strip_recommended_tag(s);
            (!label.is_empty()).then_some(AgentQuestionOption {
                label: truncate_preview(&label, 120),
                description: None,
                recommended,
                preview: None,
            })
        }
        Value::Object(obj) => {
            let raw_label = obj
                .get("label")
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("value"))
                .and_then(Value::as_str)?;
            let (clean_label, tag_recommended) = strip_recommended_tag(raw_label);
            if clean_label.is_empty() {
                return None;
            }
            let explicit_rec = obj
                .get("recommended")
                .or_else(|| obj.get("isRecommended"))
                .or_else(|| obj.get("is_recommended"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let description = obj
                .get("description")
                .or_else(|| obj.get("detail"))
                .or_else(|| obj.get("hint"))
                .and_then(Value::as_str)
                .map(|d| truncate_preview(d, 260))
                .filter(|d| !d.is_empty());
            let preview = obj
                .get("preview")
                .or_else(|| obj.get("markdown"))
                .and_then(Value::as_str)
                .and_then(|p| sanitize_option_preview(p, 2_000));
            Some(AgentQuestionOption {
                label: truncate_preview(&clean_label, 120),
                description,
                recommended: tag_recommended || explicit_rec,
                preview,
            })
        }
        _ => None,
    }
}

/// Salvages complete leading JSON objects from a truncated JSON array string
/// (e.g. Antigravity's compact `transcript.jsonl` when `truncated_fields` cuts `tool_calls`).
fn salvage_truncated_json_array(raw: &str) -> Option<Vec<Value>> {
    let s = raw.trim_start();
    if !s.starts_with('[') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut obj_start: Option<usize> = None;
    let mut in_str = false;
    let mut esc = false;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    obj_start = Some(idx);
                }
                depth += 1;
            }
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(start) = obj_start.take() {
                            if let Ok(v) = automater_json::from_str::<Value>(&s[start..=idx]) {
                                out.push(v);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Parses Claude `AskUserQuestion`, Codex `request_user_input` / `request_user_input_async`,
/// Antigravity `ask_question`, and Gemini `ask_user` payloads (JSON objects, arrays, or
/// JSON-encoded argument strings, including stringified `questions` arrays) into normalized
/// structured questions.
pub fn parse_question_items(raw_input: &Value) -> Vec<AgentQuestionItem> {
    let parsed_owned;
    let root = match raw_input {
        Value::String(s) => match automater_json::from_str::<Value>(s.trim()) {
            Ok(v) => {
                parsed_owned = v;
                &parsed_owned
            }
            Err(_) => {
                if let Some(arr) = salvage_truncated_json_array(s) {
                    parsed_owned = Value::Array(arr);
                    &parsed_owned
                } else {
                    return Vec::new();
                }
            }
        },
        other => other,
    };

    if let Some(arr) = root.as_array() {
        return arr
            .iter()
            .take(MAX_QUESTIONS)
            .enumerate()
            .filter_map(|(idx, item)| parse_single_question_object(item, idx))
            .collect();
    }

    let Some(obj) = root.as_object() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    if let Some(q_val) = obj.get("questions") {
        let parsed_q_owned;
        let salvaged_q_owned;
        let q_arr = match q_val {
            Value::Array(arr) => Some(arr.as_slice()),
            Value::String(s) => match automater_json::from_str::<Value>(s.trim()) {
                Ok(v) => {
                    parsed_q_owned = v;
                    parsed_q_owned.as_array().map(Vec::as_slice)
                }
                Err(_) => {
                    salvaged_q_owned = salvage_truncated_json_array(s);
                    salvaged_q_owned.as_deref()
                }
            },
            _ => None,
        };
        if let Some(arr) = q_arr {
            for (idx, item) in arr.iter().take(MAX_QUESTIONS).enumerate() {
                if let Some(q) = parse_single_question_object(item, idx) {
                    out.push(q);
                }
            }
        }
    } else if let Some(q) = parse_single_question_object(root, 0) {
        out.push(q);
    }
    out
}

fn parse_single_question_object(item: &Value, idx: usize) -> Option<AgentQuestionItem> {
    let obj = item.as_object()?;
    let question_text = obj
        .get("question")
        .or_else(|| obj.get("prompt"))
        .or_else(|| obj.get("text"))
        .or_else(|| obj.get("title"))
        .and_then(Value::as_str)
        .map(|s| truncate_preview(s, 600))
        .filter(|s| !s.is_empty())?;
    let header = obj
        .get("header")
        .or_else(|| obj.get("topic"))
        .or_else(|| obj.get("label"))
        .and_then(Value::as_str)
        .map(|s| truncate_preview(s, 48))
        .filter(|s| !s.is_empty());
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| header.clone())
        .unwrap_or_else(|| format!("q-{}", idx + 1));
    let multi_select = obj
        .get("multiSelect")
        .or_else(|| obj.get("multi_select"))
        .or_else(|| obj.get("is_multi_select"))
        .or_else(|| obj.get("isMultiSelect"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut options: Vec<AgentQuestionOption> = obj
        .get("options")
        .or_else(|| obj.get("choices"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_OPTIONS)
                .filter_map(parse_question_option)
                .collect()
        })
        .unwrap_or_default();

    // Gemini CLI `ask_user` supports `type: "yesno"` without an explicit options array.
    if options.is_empty()
        && obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("yesno"))
    {
        options.push(AgentQuestionOption {
            label: "Yes".into(),
            description: None,
            recommended: false,
            preview: None,
        });
        options.push(AgentQuestionOption {
            label: "No".into(),
            description: None,
            recommended: false,
            preview: None,
        });
    }

    Some(AgentQuestionItem {
        id,
        header,
        question: question_text,
        multi_select,
        options,
    })
}

fn question_preview_line(questions: &[AgentQuestionItem]) -> String {
    let Some(first) = questions.first() else {
        return "Waiting for your answer".into();
    };
    let base = truncate_preview(&first.question, 88);
    if questions.len() > 1 {
        format!("(1/{}) {base}", questions.len())
    } else {
        base
    }
}

fn is_question_tool_name(raw_name: &str) -> bool {
    let leaf = raw_name.rsplit(['.', ':', '/']).next().unwrap_or(raw_name);
    leaf.eq_ignore_ascii_case("AskUserQuestion")
        || leaf.eq_ignore_ascii_case("request_user_input")
        || leaf.eq_ignore_ascii_case("request_user_input_async")
        || leaf.eq_ignore_ascii_case("requestUserInput")
        || leaf.eq_ignore_ascii_case("requestUserInputAsync")
        || leaf.eq_ignore_ascii_case("ask_user")
        || leaf.eq_ignore_ascii_case("ask_question")
        || leaf.eq_ignore_ascii_case("askUser")
        || leaf.eq_ignore_ascii_case("askQuestion")
}

fn is_codex_async_question_tool_name(raw_name: &str) -> bool {
    let leaf = raw_name.rsplit(['.', ':', '/']).next().unwrap_or(raw_name);
    leaf.eq_ignore_ascii_case("request_user_input_async")
        || leaf.eq_ignore_ascii_case("requestUserInputAsync")
}

fn is_codex_accept_only_output(output_val: Option<&Value>) -> bool {
    let Some(raw) = output_val else {
        return false;
    };
    match raw {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed == r#"{"accepted":true}"# {
                return true;
            }
            if !trimmed.contains("accepted") {
                return false;
            }
            automater_json::from_str::<Value>(trimmed)
                .ok()
                .is_some_and(|v| {
                    v.get("accepted").and_then(Value::as_bool) == Some(true)
                        && v.get("answers").is_none()
                        && v.get("answer").is_none()
                })
        }
        Value::Object(obj) => {
            obj.get("accepted").and_then(Value::as_bool) == Some(true)
                && !obj.contains_key("answers")
                && !obj.contains_key("answer")
        }
        _ => false,
    }
}

fn project_label_from_dir(dir_name: &str) -> String {
    let trimmed = dir_name.trim_matches('-');
    if let Some(last) = trimmed.rsplit('-').find(|seg| !seg.is_empty()) {
        return last.to_string();
    }
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed.to_string()
    }
}

fn claude_record_is_subagent(v: &Value, stem: &str) -> bool {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if v.get("agentType")
        .and_then(Value::as_str)
        .is_some_and(|a| a.to_ascii_lowercase().contains("subagent"))
    {
        return true;
    }
    if v.get("subagent_type").and_then(Value::as_str).is_some()
        || v.get("subagentType").and_then(Value::as_str).is_some()
    {
        return true;
    }
    let session_id = v.get("sessionId").and_then(Value::as_str).unwrap_or(stem);
    for key in ["parentSessionId", "parent_session_id"] {
        if let Some(parent) = v.get(key).and_then(Value::as_str) {
            let trimmed = parent.trim();
            if !trimmed.is_empty() && trimmed != session_id {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug)]
enum ClaudePendingKind {
    Question(Vec<AgentQuestionItem>, String),
    PlanApproval(String),
    Tool(String),
}

fn extract_claude_record_title(v: &Value) -> Option<(u8, String)> {
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "custom-title" => v
            .get("customTitle")
            .or_else(|| v.get("title"))
            .and_then(Value::as_str)
            .and_then(normalize_thread_title)
            .map(|t| (3, t)),
        "ai-title" => v
            .get("aiTitle")
            .or_else(|| v.get("title"))
            .and_then(Value::as_str)
            .and_then(normalize_thread_title)
            .map(|t| (2, t)),
        "summary" => v
            .get("summary")
            .and_then(Value::as_str)
            .and_then(normalize_thread_title)
            .map(|t| (1, t)),
        _ => None,
    }
}

/// Name of the folder `levels` above a chat file.
fn folder_above(chat: &Path, levels: usize) -> String {
    chat.ancestors()
        .nth(levels)
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn find_claude_chats(root: &Path, dates: Dates, found: &mut Vec<(u64, PathBuf)>) {
    for proj in list_dir(root) {
        if !proj.is_dir
            || proj.mtime_ms < dates.groups_since_ms
            || is_worker_or_probe_path(&proj.path.to_string_lossy())
        {
            continue;
        }
        for file in list_dir(&proj.path) {
            if file.name.ends_with(".jsonl")
                && !file.name.starts_with("agent-")
                && !is_worker_or_probe_path(&file.path.to_string_lossy())
            {
                found.push((file.mtime_ms, file.path));
            }
        }
    }
}

fn scan_claude_projects(
    root: &Path,
    files: &mut ChatFiles,
    now_ms: u64,
    child_ids: &HashSet<String>,
    desktop_titles: &HashMap<String, (String, u64)>,
    out: &mut Vec<AgentSessionDot>,
) {
    let candidates = files.active(root, now_ms, find_claude_chats);
    let mut project_index_cache: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();
    let mut kept = 0usize;

    for (mtime, size, fp) in candidates {
        if kept >= MAX_CANDIDATES_PER_PROVIDER {
            break;
        }
        let stem = fp
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("claude")
            .to_string();
        if child_ids.contains(&stem) {
            continue;
        }

        // Fast `(mtime_ms, size)` cache lookup so unchanged 200+ MB logs do zero disk reads!
        let cached_entry = {
            let cache = transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache
                .get(&fp)
                .filter(|c| c.mtime_ms == mtime && c.size == size && now_ms <= c.until_ms)
                .map(|c| c.entry.clone())
        };

        if let Some(entry) = cached_entry {
            match entry {
                CachedTranscriptEntry::SubagentOrSkipped => continue,
                CachedTranscriptEntry::Dot {
                    mut dot,
                    lookup_ids,
                    jsonl_title,
                    fallback_title,
                    idle_prompt,
                } => {
                    if lookup_ids.iter().any(|id| child_ids.contains(id)) {
                        continue;
                    }
                    settle(&mut dot, idle_prompt, now_ms);
                    let desktop_entry = lookup_ids
                        .iter()
                        .find_map(|id| desktop_titles.get(id));
                    let mut proj_index_title = || {
                        let parent = fp.parent()?;
                        let map = project_index_cache
                            .entry(parent.to_path_buf())
                            .or_insert_with(|| load_claude_project_index_titles(parent));
                        lookup_ids.iter().find_map(|id| map.get(id)).cloned()
                    };
                    dot.title = match (desktop_entry, jsonl_title) {
                        (Some((desk_title, desk_mtime)), Some(log_title)) => {
                            if *desk_mtime >= mtime {
                                desk_title.clone()
                            } else {
                                log_title
                            }
                        }
                        (Some((desk_title, _)), None) => desk_title.clone(),
                        (None, Some(log_title)) => log_title,
                        (None, None) => proj_index_title().unwrap_or(fallback_title),
                    };
                    out.push(dot);
                    kept += 1;
                    continue;
                }
            }
        }

        // Check head lines first to reject subagents / worker homes immediately.
        let head_lines = read_head_lines(&fp, MAX_HEAD_BYTES);
        let mut is_subagent = false;
        let mut session_id_from_log: Option<String> = None;
        let mut fallback_title = project_label_from_dir(&folder_above(&fp, 1));
        let mut workspace: Option<String> = None;
        let mut jsonl_title: Option<(u8, String)> = None;
        let mut first_user_title: Option<String> = None;

        for line in &head_lines {
            if line.contains("\"api-request-blob\"") || line.contains("\"api-request-shape\"") {
                continue;
            }
            let Ok(v) = automater_json::from_str::<Value>(line) else {
                continue;
            };
            if claude_record_is_subagent(&v, &stem) {
                is_subagent = true;
                break;
            }
            if let Some((prio, t)) = extract_claude_record_title(&v) {
                if jsonl_title.as_ref().is_none_or(|(p, _)| prio >= *p) {
                    jsonl_title = Some((prio, t));
                }
            }
            if first_user_title.is_none()
                && v.get("type").and_then(Value::as_str) == Some("user")
                && v.get("isMeta").and_then(Value::as_bool) != Some(true)
            {
                if let Some(content) = v.pointer("/message/content").or_else(|| v.get("content")) {
                    first_user_title = extract_user_message_title(content);
                }
            }
            if session_id_from_log.is_none() {
                if let Some(sid) = v.get("sessionId").and_then(Value::as_str) {
                    if !sid.trim().is_empty() {
                        session_id_from_log = Some(sid.trim().to_string());
                    }
                }
            }
            if let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
                if is_worker_or_probe_path(cwd) {
                    is_subagent = true;
                    break;
                }
                workspace = Some(cwd.to_string());
                if let Some(leaf) = cwd
                    .rsplit(|c| c == '/' || c == '\\')
                    .find(|seg| !seg.is_empty())
                {
                    fallback_title = leaf.to_string();
                }
            }
        }
        if is_subagent
            || session_id_from_log
                .as_deref()
                .is_some_and(|sid| child_ids.contains(sid))
        {
            if is_subagent {
                transcript_scan_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        fp,
                        CachedTranscriptScan {
                            mtime_ms: mtime,
                            size,
                            until_ms: u64::MAX,
                            entry: CachedTranscriptEntry::SubagentOrSkipped,
                        },
                    );
            }
            continue;
        }

        let tail_budget = if now_ms.saturating_sub(mtime) <= DEEP_TAIL_RECENCY_MS {
            MAX_TAIL_BYTES
        } else {
            MAX_OLDER_TAIL_BYTES
        };
        let lines = read_tail_lines_filtered(&fp, tail_budget, |line| {
            !line.contains("\"api-request-blob\"")
                && !line.contains("\"api-request-shape\"")
                && !line.contains("\"prompt_snapshot\"")
        });
        let mut pending: Vec<(Option<String>, ClaudePendingKind)> = Vec::new();
        let mut last_summary: Option<String> = None;
        let mut turn_over = false;

        for line in &lines {
            let Ok(v) = automater_json::from_str::<Value>(line) else {
                continue;
            };
            if claude_record_is_subagent(&v, &stem) {
                is_subagent = true;
                break;
            }
            if let Some((prio, t)) = extract_claude_record_title(&v) {
                if jsonl_title.as_ref().is_none_or(|(p, _)| prio >= *p) {
                    jsonl_title = Some((prio, t));
                }
            }
            if let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
                if is_worker_or_probe_path(cwd) {
                    is_subagent = true;
                    break;
                }
                workspace = Some(cwd.to_string());
                if let Some(leaf) = cwd
                    .rsplit(|c| c == '/' || c == '\\')
                    .find(|seg| !seg.is_empty())
                {
                    fallback_title = leaf.to_string();
                }
            }
            let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
            if kind == "assistant" {
                let stop_reason = v
                    .pointer("/message/stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(arr) = v.pointer("/message/content").and_then(Value::as_array) {
                    for item in arr {
                        let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
                        if itype == "tool_use" {
                            let id = item.get("id").and_then(Value::as_str).map(str::to_owned);
                            let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                            if is_question_tool_name(name) {
                                let questions = item
                                    .get("input")
                                    .map(parse_question_items)
                                    .unwrap_or_default();
                                let preview = if !questions.is_empty() {
                                    question_preview_line(&questions)
                                } else {
                                    item.pointer("/input/questions/0/question")
                                        .and_then(Value::as_str)
                                        .or_else(|| item.pointer("/input/question").and_then(Value::as_str))
                                        .map(|q| truncate_preview(q, 88))
                                        .unwrap_or_else(|| "Waiting for your answer".into())
                                };
                                pending.push((id, ClaudePendingKind::Question(questions, preview)));
                            } else if name.eq_ignore_ascii_case("ExitPlanMode") {
                                pending.push((
                                    id,
                                    ClaudePendingKind::PlanApproval(
                                        "Review plan and approve to begin".into(),
                                    ),
                                ));
                            } else {
                                let cmd = item
                                    .pointer("/input/command")
                                    .and_then(Value::as_str)
                                    .map(|c| format!("{name}: {}", truncate_preview(c, 56)))
                                    .unwrap_or_else(|| format!("Running {name}"));
                                pending.push((id, ClaudePendingKind::Tool(cmd)));
                            }
                        } else if itype == "text" {
                            if let Some(txt) = item.get("text").and_then(Value::as_str) {
                                let prev = truncate_preview(txt, 80);
                                if !prev.is_empty() {
                                    last_summary = Some(prev);
                                }
                            }
                        }
                    }
                }
                if stop_reason == "end_turn" {
                    pending.clear();
                }
                // `stop_sequence` is how Claude Code writes that it hit a limit or an error.
                turn_over = matches!(stop_reason, "end_turn" | "stop_sequence");
            } else if kind == "user" {
                turn_over = false;
                let mut had_tool_result = false;
                if let Some(arr) = v.pointer("/message/content").and_then(Value::as_array) {
                    for item in arr {
                        if item.get("type").and_then(Value::as_str) == Some("tool_result") {
                            had_tool_result = true;
                            if let Some(tid) = item.get("tool_use_id").and_then(Value::as_str) {
                                pending.retain(|(id, _)| id.as_deref() != Some(tid));
                            } else {
                                pending.clear();
                            }
                        }
                    }
                }
                if !had_tool_result {
                    // User sent a fresh prompt; any prior unresolved tool/question was superseded.
                    pending.clear();
                }
            }
        }
        if is_subagent {
            transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    fp,
                    CachedTranscriptScan {
                        mtime_ms: mtime,
                        size,
                        until_ms: u64::MAX,
                        entry: CachedTranscriptEntry::SubagentOrSkipped,
                    },
                );
            continue;
        }

        let working = !turn_over && now_ms.saturating_sub(mtime) <= WORKING_RECENCY_MS;
        let unresolved_question = pending.iter().rev().find_map(|(_, k)| match k {
            ClaudePendingKind::Question(qs, preview) => Some((qs.clone(), preview.clone())),
            _ => None,
        });
        let unresolved_plan = pending.iter().rev().find_map(|(_, k)| match k {
            ClaudePendingKind::PlanApproval(msg) => Some(msg.clone()),
            _ => None,
        });
        let active_tool = pending.iter().rev().find_map(|(_, k)| match k {
            ClaudePendingKind::Tool(msg) => Some(msg.clone()),
            _ => None,
        });

        let active_prompt = active_tool
            .clone()
            .or_else(|| last_summary.clone())
            .or_else(|| Some("Active session".into()));
        let idle_prompt = last_summary.clone();

        // Only explicit AskUserQuestion / ExitPlanMode turn into Waiting alerts.
        // Regular tools NEVER falsely flip to Approval after 90s of silence.
        let (state, prompt, prompt_kind, questions) = if let Some((qs, preview)) = unresolved_question {
            (
                AgentDotState::Waiting,
                Some(preview),
                Some(AgentPromptKind::Question),
                (!qs.is_empty()).then_some(qs),
            )
        } else if let Some(plan_msg) = unresolved_plan {
            (
                AgentDotState::Waiting,
                Some(plan_msg),
                Some(AgentPromptKind::Approval),
                None,
            )
        } else if working {
            (AgentDotState::Working, active_prompt, None, None)
        } else {
            (AgentDotState::Done, idle_prompt.clone(), None, None)
        };

        let mut lookup_ids = Vec::new();
        if let Some(sid) = &session_id_from_log {
            lookup_ids.push(sid.clone());
        }
        if !lookup_ids.contains(&stem) {
            lookup_ids.push(stem.clone());
        }

        let log_title_only = jsonl_title.map(|(_, t)| t);
        let fallback_with_user = first_user_title.unwrap_or(fallback_title);

        let desktop_entry = lookup_ids.iter().find_map(|id| desktop_titles.get(id));
        let mut proj_index_title = || {
            let parent = fp.parent()?;
            let map = project_index_cache
                .entry(parent.to_path_buf())
                .or_insert_with(|| load_claude_project_index_titles(parent));
            lookup_ids.iter().find_map(|id| map.get(id)).cloned()
        };
        let title = match (desktop_entry, log_title_only.clone()) {
            (Some((desk_title, desk_mtime)), Some(log_title)) => {
                if *desk_mtime >= mtime {
                    desk_title.clone()
                } else {
                    log_title
                }
            }
            (Some((desk_title, _)), None) => desk_title.clone(),
            (None, Some(log_title)) => log_title,
            (None, None) => proj_index_title().unwrap_or_else(|| fallback_with_user.clone()),
        };

        let dot = AgentSessionDot {
            session_id: format!("claude:{stem}"),
            provider: "claude".into(),
            title,
            workspace,
            state,
            prompt,
            prompt_kind,
            questions,
            target_host: None,
            updated_at_ms: mtime,
        };

        {
            let mut cache = transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.len() > 512 {
                cache.clear();
            }
            cache.insert(
                fp,
                CachedTranscriptScan {
                    mtime_ms: mtime,
                    size,
                    until_ms: u64::MAX,
                    entry: CachedTranscriptEntry::Dot {
                        dot: dot.clone(),
                        lookup_ids,
                        jsonl_title: log_title_only,
                        fallback_title: fallback_with_user,
                        idle_prompt,
                    },
                },
            );
        }

        out.push(dot);
        kept += 1;
    }
}

/// Codex keeps its chats in `<year>/<month>/<day>`, so `depth` is 4 for its `sessions` folder.
fn find_codex_chats(dir: &Path, depth: usize, dates: Dates, found: &mut Vec<(u64, PathBuf)>) {
    for entry in list_dir(dir) {
        if entry.is_dir {
            // Appending to an existing rollout inside `<year>/<month>/<day>` does not update the
            // day folder's mtime, so keep scanning recent day folders within 14 days too.
            let is_day = depth == 2;
            if depth > 1
                && !(is_day
                    && entry.mtime_ms.saturating_add(14 * ACTIVE_WINDOW_MS) < dates.groups_since_ms)
            {
                find_codex_chats(&entry.path, depth - 1, dates, found);
            }
        } else if entry.name.ends_with(".jsonl") {
            // Codex keeps the chat open that it works in.
            let mtime = if dates.live { Some(entry.mtime_ms) } else { file_mtime_ms(&entry.path) };
            found.extend(mtime.map(|mtime| (mtime, entry.path)));
        }
    }
}

fn codex_filename_thread_id(stem: &str) -> Option<&str> {
    if !stem.starts_with("rollout-") || stem.len() < 36 {
        return None;
    }
    let candidate = &stem[stem.len() - 36..];
    if candidate.len() == 36
        && candidate.as_bytes()[8] == b'-'
        && candidate.as_bytes()[13] == b'-'
        && candidate.as_bytes()[18] == b'-'
        && candidate.as_bytes()[23] == b'-'
    {
        Some(candidate)
    } else {
        None
    }
}

fn scan_codex_sessions(
    root: &Path,
    files: &mut ChatFiles,
    now_ms: u64,
    child_ids: &HashSet<String>,
    codex_titles: &HashMap<String, String>,
    out: &mut Vec<AgentSessionDot>,
) {
    let candidates = files.active(root, now_ms, |root, dates, found| find_codex_chats(root, 4, dates, found));
    let mut kept = 0usize;
    for (mtime, size, fp) in candidates {
        if kept >= MAX_CANDIDATES_PER_PROVIDER {
            break;
        }
        let stem = fp
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("codex")
            .to_string();
        let file_tid = codex_filename_thread_id(&stem).map(str::to_owned);
        if is_worker_or_probe_path(&fp.to_string_lossy())
            || child_ids.contains(&stem)
            || file_tid.as_deref().is_some_and(|tid| child_ids.contains(tid))
        {
            continue;
        }

        let cached_entry = {
            let cache = transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache
                .get(&fp)
                .filter(|c| c.mtime_ms == mtime && c.size == size && now_ms <= c.until_ms)
                .map(|c| c.entry.clone())
        };

        if let Some(entry) = cached_entry {
            match entry {
                CachedTranscriptEntry::SubagentOrSkipped => continue,
                CachedTranscriptEntry::Dot {
                    mut dot,
                    lookup_ids,
                    jsonl_title: _,
                    fallback_title,
                    idle_prompt,
                } => {
                    if lookup_ids.iter().any(|id| child_ids.contains(id)) {
                        continue;
                    }
                    settle(&mut dot, idle_prompt, now_ms);
                    dot.title = lookup_ids
                        .iter()
                        .find_map(|id| codex_titles.get(id).cloned())
                        .unwrap_or(fallback_title);
                    out.push(dot);
                    kept += 1;
                    continue;
                }
            }
        }

        let mut fallback_title = "codex".to_string();
        let mut workspace: Option<String> = None;
        let mut meta_ids: Vec<String> = Vec::new();
        let mut first_user_title: Option<String> = None;
        let mut is_subagent = false;

        let head_lines = read_head_lines(&fp, 256 * 1024);
        for (line_idx, raw_line) in head_lines.iter().enumerate() {
            let Ok(v) = automater_json::from_str::<Value>(raw_line.trim()) else {
                continue;
            };
            let rtype = v.get("type").and_then(Value::as_str).unwrap_or("");
            if line_idx == 0 || rtype == "session_meta" {
                if let Some(payload) = v.get("payload") {
                    if payload.pointer("/source/subagent").is_some()
                        || payload
                            .get("thread_source")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.eq_ignore_ascii_case("subagent"))
                    {
                        is_subagent = true;
                        break;
                    }
                    for key in ["id", "session_id"] {
                        if let Some(id) = payload.get(key).and_then(Value::as_str) {
                            let tid = id.trim();
                            if !tid.is_empty() {
                                if child_ids.contains(tid) {
                                    is_subagent = true;
                                    break;
                                }
                                meta_ids.push(tid.to_string());
                            }
                        }
                    }
                    if is_subagent {
                        break;
                    }
                    let own_thread_id = payload
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(file_tid.as_deref());
                    if let Some(parent_tid) = payload
                        .get("parent_thread_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if own_thread_id != Some(parent_tid) {
                            is_subagent = true;
                            break;
                        }
                    }
                    if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                        if is_worker_or_probe_path(cwd) {
                            is_subagent = true;
                            break;
                        }
                        workspace = Some(cwd.to_string());
                        if let Some(leaf) = cwd
                            .rsplit(|c| c == '/' || c == '\\')
                            .find(|seg| !seg.is_empty())
                        {
                            fallback_title = leaf.to_string();
                        }
                    }
                }
            } else if first_user_title.is_none() {
                if rtype == "response_item" {
                    if let Some(payload) = v.get("payload") {
                        if payload.get("type").and_then(Value::as_str) == Some("message")
                            && payload.get("role").and_then(Value::as_str) == Some("user")
                        {
                            if let Some(content) = payload.get("content") {
                                first_user_title = extract_user_message_title(content);
                            }
                        }
                    }
                } else if rtype == "event_msg" {
                    if let Some(payload) = v.get("payload") {
                        if payload.get("type").and_then(Value::as_str) == Some("user_message") {
                            first_user_title = payload
                                .get("message")
                                .and_then(Value::as_str)
                                .and_then(normalize_thread_title);
                        }
                    }
                }
            }
        }
        if is_subagent {
            transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    fp,
                    CachedTranscriptScan {
                        mtime_ms: mtime,
                        size,
                        until_ms: u64::MAX,
                        entry: CachedTranscriptEntry::SubagentOrSkipped,
                    },
                );
            continue;
        }
        let mut lookup_ids = meta_ids;
        if let Some(tid) = file_tid {
            if !lookup_ids.contains(&tid) {
                lookup_ids.push(tid);
            }
        }
        if !lookup_ids.contains(&stem) {
            lookup_ids.push(stem.clone());
        }
        let base_fallback = first_user_title.unwrap_or(fallback_title);
        let title = lookup_ids
            .iter()
            .find_map(|id| codex_titles.get(id).cloned())
            .unwrap_or_else(|| base_fallback.clone());

        let tail_budget = if now_ms.saturating_sub(mtime) <= DEEP_TAIL_RECENCY_MS {
            MAX_CODEX_TAIL_BYTES
        } else {
            MAX_OLDER_TAIL_BYTES
        };
        // Pre-filter high-volume token, reasoning (`encrypted_content`), and exec output blobs
        // before heap-copying lines so 8 MiB tails parse in ~1 ms even during `wait` loops!
        let lines = read_tail_lines_filtered(&fp, tail_budget, |l| {
            !l.contains("\"token_count\"")
                && !l.contains("\"token_usage_record\"")
                && !l.contains("\"custom_tool_call_output\"")
                && !l.contains("\"type\":\"reasoning\"")
                && !l.contains("\"type\": \"reasoning\"")
        });
        let parsed: Vec<Value> = lines
            .iter()
            .filter_map(|l| automater_json::from_str::<Value>(l.trim()).ok())
            .collect();

        // Walk backwards to detect unresolved `request_user_input_async` / `request_user_input`
        // OR legacy `event_msg` approval/question requests cleanly.
        // Note: `request_user_input_async` immediately logs `function_call_output` `{"accepted":true}`
        // AND Codex continues running background tools / `task_complete` while the Q&A card stays open
        // until the user sends a `role: "user"` reply (`<send_user_message_question_reply>` or new prompt).
        let mut completed_calls: HashSet<String> = HashSet::new();
        let mut latest_task_complete: Option<Option<String>> = None;
        // What the newest start or end mark says: Codex also starts turns without a message.
        let mut turn_over: Option<bool> = None;
        let mut latest_assistant_preview: Option<String> = None;
        let mut saw_sync_turn_boundary = false;
        let mut waiting_found = false;
        let mut until_ms = u64::MAX;
        const CODEX_ASYNC_QA_POST_COMPLETE_TTL_MS: u64 = 12 * 60 * 60 * 1_000;
        let mut state = if now_ms.saturating_sub(mtime) <= WORKING_RECENCY_MS {
            AgentDotState::Working
        } else {
            AgentDotState::Done
        };
        let mut prompt: Option<String> = None;
        let mut prompt_kind: Option<AgentPromptKind> = None;
        let mut questions: Option<Vec<AgentQuestionItem>> = None;

        for record in parsed.iter().rev() {
            let rec_type = record.get("type").and_then(Value::as_str).unwrap_or("");
            let Some(payload) = record.get("payload") else {
                continue;
            };
            let ev_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

            match (rec_type, ev_type) {
                ("event_msg", "turn_aborted" | "user_message") => break,
                ("response_item", "message")
                    if payload.get("role").and_then(Value::as_str) == Some("user") =>
                {
                    break;
                }
                ("response_item", "message")
                    if payload.get("role").and_then(Value::as_str) == Some("assistant") =>
                {
                    if latest_assistant_preview.is_none() {
                        if let Some(arr) = payload.get("content").and_then(Value::as_array) {
                            for item in arr {
                                if let Some(txt) = item.get("text").and_then(Value::as_str) {
                                    let prev = truncate_preview(txt, 80);
                                    if !prev.is_empty() {
                                        latest_assistant_preview = Some(prev);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                ("event_msg", "task_complete") => {
                    saw_sync_turn_boundary = true;
                    turn_over.get_or_insert(true);
                    if latest_task_complete.is_none() {
                        let msg = payload
                            .get("last_agent_message")
                            .and_then(Value::as_str)
                            .map(|m| truncate_preview(m, 80))
                            .filter(|m| !m.is_empty());
                        latest_task_complete = Some(msg);
                    }
                }
                ("event_msg", "task_started") => {
                    saw_sync_turn_boundary = true;
                    turn_over.get_or_insert(false);
                }
                ("response_item", "function_call_output") => {
                    if !is_codex_accept_only_output(payload.get("output")) {
                        if let Some(cid) = payload.get("call_id").and_then(Value::as_str) {
                            completed_calls.insert(cid.to_string());
                        }
                    }
                }
                ("response_item", "function_call") => {
                    let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
                    if is_question_tool_name(name) {
                        let is_async = is_codex_async_question_tool_name(name);
                        if !is_async && saw_sync_turn_boundary {
                            continue;
                        }
                        if is_async && saw_sync_turn_boundary {
                            // Non-blocking `request_user_input_async` cards carry an `expires_at`
                            // window in Codex Desktop; if the turn completed without a user answer
                            // and >25 min have elapsed, treat the old card as auto-expired.
                            let call_ms = record
                                .get("timestamp")
                                .and_then(Value::as_str)
                                .and_then(parse_iso8601_utc_ms)
                                .unwrap_or(mtime);
                            if now_ms.saturating_sub(call_ms) > CODEX_ASYNC_QA_POST_COMPLETE_TTL_MS {
                                continue;
                            }
                            until_ms = call_ms + CODEX_ASYNC_QA_POST_COMPLETE_TTL_MS;
                        }
                        let cid = payload.get("call_id").and_then(Value::as_str);
                        if cid.map(|id| !completed_calls.contains(id)).unwrap_or(true) {
                            let qs = payload
                                .get("arguments")
                                .map(parse_question_items)
                                .unwrap_or_default();
                            state = AgentDotState::Waiting;
                            prompt_kind = Some(AgentPromptKind::Question);
                            prompt = Some(if !qs.is_empty() {
                                question_preview_line(&qs)
                            } else {
                                "Waiting for your answer".into()
                            });
                            questions = (!qs.is_empty()).then_some(qs);
                            waiting_found = true;
                            break;
                        }
                    }
                }
                ("event_msg", "request_user_input") if !saw_sync_turn_boundary => {
                    let qs = parse_question_items(payload);
                    state = AgentDotState::Waiting;
                    prompt_kind = Some(AgentPromptKind::Question);
                    prompt = Some(if !qs.is_empty() {
                        question_preview_line(&qs)
                    } else {
                        payload
                            .get("question")
                            .and_then(Value::as_str)
                            .map(|q| truncate_preview(q, 88))
                            .unwrap_or_else(|| "Waiting for your answer".into())
                    });
                    questions = (!qs.is_empty()).then_some(qs);
                    waiting_found = true;
                    break;
                }
                ("event_msg", "exec_approval_request" | "apply_patch_approval_request")
                    if !saw_sync_turn_boundary =>
                {
                    state = AgentDotState::Waiting;
                    prompt_kind = Some(AgentPromptKind::Approval);
                    let detail = payload
                        .get("command")
                        .and_then(Value::as_str)
                        .or_else(|| payload.get("reason").and_then(Value::as_str))
                        .unwrap_or("Approval requested");
                    prompt = Some(truncate_preview(detail, 80));
                    waiting_found = true;
                    break;
                }
                _ => {}
            }
        }

        let idle_prompt = latest_task_complete
            .clone()
            .flatten()
            .or_else(|| latest_assistant_preview.clone());
        let active_prompt = latest_assistant_preview
            .or_else(|| idle_prompt.clone())
            .or_else(|| Some("Active session".into()));

        if !waiting_found {
            if turn_over == Some(true) || now_ms.saturating_sub(mtime) > WORKING_RECENCY_MS {
                state = AgentDotState::Done;
                prompt = idle_prompt.clone();
            } else {
                state = AgentDotState::Working;
                prompt = active_prompt;
            }
        }

        let dot = AgentSessionDot {
            session_id: format!("codex:{stem}"),
            provider: "codex".into(),
            title,
            workspace,
            state,
            prompt,
            prompt_kind,
            questions,
            target_host: None,
            updated_at_ms: mtime,
        };

        {
            let mut cache = transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.len() > 512 {
                cache.clear();
            }
            cache.insert(
                fp,
                CachedTranscriptScan {
                    mtime_ms: mtime,
                    size,
                    until_ms,
                    entry: CachedTranscriptEntry::Dot {
                        dot: dot.clone(),
                        lookup_ids,
                        jsonl_title: None,
                        fallback_title: base_fallback,
                        idle_prompt,
                    },
                },
            );
        }

        out.push(dot);
        kept += 1;
    }
}

fn is_gemini_probe_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("guard-session-")
        || lower.starts_with("cli-signin-")
        || lower.starts_with("gemini-login-")
        || lower.contains("quota-probe")
}

fn parse_gemini_session_file(path: &Path) -> Option<(Map<String, Value>, Vec<Value>)> {
    let file = fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take(MAX_GEMINI_FILE_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(Value::Object(obj)) = automater_json::from_str::<Value>(trimmed) {
        let msgs = obj
            .get("messages")
            .or_else(|| obj.get("history"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        return Some((obj, msgs));
    }

    // Append-only JSONL format used by Gemini CLI (`$set` patches + message lines keyed by `id`).
    let mut header = Map::new();
    let mut messages: Vec<Value> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    for line in trimmed.lines() {
        let lt = line.trim();
        if lt.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = automater_json::from_str::<Value>(lt) else {
            continue;
        };
        if let Some(Value::Object(patch)) = obj.get("$set") {
            for (k, v) in patch {
                header.insert(k.clone(), v.clone());
            }
            continue;
        }
        if obj.contains_key("sessionId") && !obj.contains_key("type") {
            for (k, v) in obj {
                header.insert(k, v);
            }
            continue;
        }
        if obj.get("type").is_some() || obj.get("role").is_some() {
            if let Some(mid) = obj.get("id").and_then(Value::as_str).map(str::to_owned) {
                if let Some(&pos) = index_by_id.get(&mid) {
                    messages[pos] = Value::Object(obj);
                } else {
                    index_by_id.insert(mid, messages.len());
                    messages.push(Value::Object(obj));
                }
            } else {
                messages.push(Value::Object(obj));
            }
        }
    }
    if header.is_empty() && messages.is_empty() {
        return None;
    }
    Some((header, messages))
}

fn gemini_tool_call_has_result(tc: &Value) -> bool {
    match tc.get("result") {
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(obj)) => !obj.is_empty(),
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Bool(_)) | Some(Value::Number(_)) => true,
        _ => false,
    }
}

/// Always lists every `<project>/chats`: a new chat does not change the date of its project.
fn find_gemini_chats(root: &Path, _: Dates, found: &mut Vec<(u64, PathBuf)>) {
    for proj in list_dir(root) {
        if !proj.is_dir
            || is_gemini_probe_dir(&proj.name)
            || is_worker_or_probe_path(&proj.path.to_string_lossy())
        {
            continue;
        }
        for file in list_dir(&proj.path.join("chats")) {
            if file.name.starts_with("session-")
                && (file.name.ends_with(".json") || file.name.ends_with(".jsonl"))
            {
                found.push((file.mtime_ms, file.path));
            }
        }
    }
}

fn scan_gemini_sessions(
    root: &Path,
    files: &mut ChatFiles,
    now_ms: u64,
    child_ids: &HashSet<String>,
    out: &mut Vec<AgentSessionDot>,
) {
    let mut kept = 0usize;
    for (mtime, size, fp) in files.active(root, now_ms, find_gemini_chats) {
        if kept >= 8 {
            break;
        }
        let recent = now_ms.saturating_sub(mtime) <= WORKING_RECENCY_MS;
        let stamp = (mtime, size, recent);
        if let Some(known) = known_dot(&fp, stamp) {
            if let Some(dot) = known.filter(|dot| !child_ids.contains(dot.session_id.trim_start_matches("gemini:"))) {
                out.push(dot);
                kept += 1;
            }
            continue;
        }
        remember_dot(&fp, stamp, None);
        let Some((header, messages)) = parse_gemini_session_file(&fp) else {
            continue;
        };
        // Parent-only filter: Gemini CLI marks parent chats `"kind": "main"`.
        if let Some(kind) = header.get("kind").and_then(Value::as_str) {
            if !kind.eq_ignore_ascii_case("main") {
                continue;
            }
        }
        if header.get("isSubagent").and_then(Value::as_bool) == Some(true)
            || header.get("parentSessionId").and_then(Value::as_str).is_some()
            || header.get("parent_session_id").and_then(Value::as_str).is_some()
        {
            continue;
        }
        let stem = fp
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("gemini")
            .to_string();
        let sid = header
            .get("sessionId")
            .or_else(|| header.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&stem)
            .to_string();
        if child_ids.contains(&sid) || child_ids.contains(&stem) {
            continue;
        }
        let workspace = header
            .get("projectPath")
            .or_else(|| header.get("cwd"))
            .or_else(|| header.get("workspacePath"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if workspace
            .as_deref()
            .is_some_and(is_worker_or_probe_path)
        {
            continue;
        }
        // Prefer explicit Gemini thread summary/title -> first user message -> workspace leaf -> project dir.
        let explicit_title = header
            .get("summary")
            .or_else(|| header.get("title"))
            .and_then(Value::as_str)
            .and_then(normalize_thread_title);
        let first_user_title = messages.iter().find_map(|msg| {
            let role = msg
                .get("type")
                .or_else(|| msg.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !(role.eq_ignore_ascii_case("user") || role.eq_ignore_ascii_case("human")) {
                return None;
            }
            msg.get("content")
                .or_else(|| msg.get("parts"))
                .or_else(|| msg.get("text"))
                .and_then(extract_user_message_title)
        });
        let title = explicit_title
            .or(first_user_title)
            .or_else(|| {
                workspace
                    .as_deref()
                    .and_then(|w| w.rsplit(|c| c == '/' || c == '\\').find(|s| !s.is_empty()))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| folder_above(&fp, 2));

        let mut state = if recent {
            AgentDotState::Working
        } else {
            AgentDotState::Done
        };
        let mut prompt: Option<String> = None;
        let mut prompt_kind: Option<AgentPromptKind> = None;
        let mut questions: Option<Vec<AgentQuestionItem>> = None;

        // Inspect from the newest message backwards until a user turn boundary.
        for msg in messages.iter().rev() {
            let role = msg
                .get("type")
                .or_else(|| msg.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if role.eq_ignore_ascii_case("user") || role.eq_ignore_ascii_case("human") {
                break;
            }
            if let Some(tool_calls) = msg.get("toolCalls").and_then(Value::as_array) {
                for tc in tool_calls.iter().rev() {
                    let name = tc.get("name").and_then(Value::as_str).unwrap_or("");
                    let status = tc.get("status").and_then(Value::as_str).unwrap_or("");
                    let resolved = gemini_tool_call_has_result(tc)
                        || matches!(
                            status.to_ascii_lowercase().as_str(),
                            "success" | "error" | "cancelled" | "canceled" | "completed"
                        );
                    if resolved {
                        continue;
                    }
                    if is_question_tool_name(name) {
                        let qs = tc
                            .get("args")
                            .or_else(|| tc.get("input"))
                            .map(parse_question_items)
                            .unwrap_or_default();
                        state = AgentDotState::Waiting;
                        prompt_kind = Some(AgentPromptKind::Question);
                        prompt = Some(if !qs.is_empty() {
                            question_preview_line(&qs)
                        } else {
                            "Waiting for your answer".into()
                        });
                        questions = (!qs.is_empty()).then_some(qs);
                        break;
                    } else if status.eq_ignore_ascii_case("awaiting_approval")
                        || status.eq_ignore_ascii_case("confirming")
                    {
                        let cmd = tc
                            .pointer("/args/command")
                            .and_then(Value::as_str)
                            .map(|c| format!("{name}: {}", truncate_preview(c, 56)))
                            .unwrap_or_else(|| format!("Allow {name}?"));
                        state = AgentDotState::Waiting;
                        prompt_kind = Some(AgentPromptKind::Approval);
                        prompt = Some(cmd);
                        break;
                    }
                }
                if state == AgentDotState::Waiting {
                    break;
                }
            }
            if prompt.is_none() {
                if let Some(txt) = msg.get("content").and_then(Value::as_str) {
                    let prev = truncate_preview(txt, 80);
                    if !prev.is_empty() {
                        prompt = Some(prev);
                    }
                }
            }
        }

        let dot = AgentSessionDot {
            session_id: format!("gemini:{sid}"),
            provider: "gemini".into(),
            title,
            workspace,
            state,
            prompt,
            prompt_kind,
            questions,
            target_host: None,
            updated_at_ms: mtime,
        };
        remember_dot(&fp, stamp, Some(dot.clone()));
        out.push(dot);
        kept += 1;
    }
}

fn unwrap_antigravity_user_request_title(raw: &str) -> Option<String> {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let mut search_from = 0;
    while let Some(rel) = raw[search_from..].find(OPEN) {
        let start = search_from + rel + OPEN.len();
        let inner = match raw[start..].find(CLOSE) {
            Some(end) => &raw[start..start + end],
            None => &raw[start..],
        };
        if let Some(clean) = normalize_thread_title(inner) {
            return Some(clean);
        }
        search_from = start;
    }
    normalize_thread_title(raw)
}

fn antigravity_first_record_is_subagent(first: &Value, conv_id: &str) -> bool {
    let source = first.get("source").and_then(Value::as_str).unwrap_or("").trim();
    let kind = first.get("type").and_then(Value::as_str).unwrap_or("").trim();
    if !source.eq_ignore_ascii_case("SYSTEM") || !kind.eq_ignore_ascii_case("SYSTEM_MESSAGE") {
        return false;
    }
    let Some(content) = first.get("content").and_then(Value::as_str) else {
        return false;
    };
    let Some(msg_idx) = content.find("[Message]") else {
        return false;
    };
    let after = &content[msg_idx + "[Message]".len()..];
    for tok in after.split_whitespace() {
        if let Some(sender) = tok.strip_prefix("sender=") {
            if is_bare_uuid(sender) && !sender.eq_ignore_ascii_case(conv_id) {
                return true;
            }
        }
    }
    false
}

/// Converts an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS(.sss...)Z` or `+00:00`) to Unix ms.
fn parse_iso8601_utc_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u64 = s.get(11..13)?.parse().ok()?;
    let min: u64 = s.get(14..16)?.parse().ok()?;
    let sec: u64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60
    {
        return None;
    }
    let rest = &s[19..];
    let (frac_ms, tz) = if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let mut ms = 0u64;
        let frac = &after_dot[..digits_len];
        for i in 0..3 {
            ms *= 10;
            if let Some(d) = frac.as_bytes().get(i) {
                ms += u64::from(d - b'0');
            }
        }
        (ms, &after_dot[digits_len..])
    } else {
        (0, rest)
    };
    if tz != "Z" && tz != "z" && tz != "+00:00" && tz != "-00:00" {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)?;
    secs.checked_mul(1_000)?.checked_add(frac_ms)
}

#[derive(Clone, Default)]
struct AntigravitySummaryCache {
    mtime_ms: u64,
    size: u64,
    titles: HashMap<String, String>,
    probe_ids: HashSet<String>,
}

fn antigravity_summary_cache() -> &'static Mutex<HashMap<PathBuf, AntigravitySummaryCache>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, AntigravitySummaryCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_proto_varint(bytes: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    for _ in 0..5 {
        let b = *bytes.get(pos)?;
        pos += 1;
        val |= usize::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((val, pos));
        }
        shift += 7;
    }
    None
}

fn bytes_contains_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.iter().zip(needle_lower).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

/// Reads `<agy_dir>/agyhub_summaries_proto.pb` (cached by `(mtime_ms, size)`) to resolve real
/// Antigravity conversation titles (e.g., `"Forecast App Integration Plan"`) and identify
/// disposable doctor/quota probe conversations.
fn load_antigravity_summary_titles(agy_dir: &Path) -> (HashMap<String, String>, HashSet<String>) {
    const MAX_PROTO_BYTES: u64 = 8 * 1024 * 1024;
    let pb_path = agy_dir.join("agyhub_summaries_proto.pb");
    let Some((mtime_ms, size)) = file_mtime_and_size(&pb_path) else {
        return (HashMap::new(), HashSet::new());
    };
    if size == 0 || size > MAX_PROTO_BYTES {
        return (HashMap::new(), HashSet::new());
    }
    {
        let cache = antigravity_summary_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&pb_path) {
            if hit.mtime_ms == mtime_ms && hit.size == size {
                return (hit.titles.clone(), hit.probe_ids.clone());
            }
        }
    }

    let mut titles = HashMap::new();
    let mut probe_ids = HashSet::new();
    if let Ok(file) = fs::File::open(&pb_path) {
        let mut bytes = Vec::with_capacity(size as usize);
        if file.take(MAX_PROTO_BYTES).read_to_end(&mut bytes).is_ok() {
            let mut i = 0usize;
            while i + 41 <= bytes.len() {
                if bytes[i] == 0x0a && bytes[i + 1] == 0x24 && bytes.get(i + 38) == Some(&0x12) {
                    if let Ok(raw_uuid) = std::str::from_utf8(&bytes[i + 2..i + 38]) {
                        if is_bare_uuid(raw_uuid) {
                            let uuid_lower = raw_uuid.to_ascii_lowercase();
                            if let Some((msg_len, msg_start)) = read_proto_varint(&bytes, i + 39) {
                                if let Some(msg) = bytes.get(msg_start..msg_start.saturating_add(msg_len)) {
                                    if bytes_contains_ascii_icase(msg, b"automater-doctor-probe")
                                        || bytes_contains_ascii_icase(msg, b"quota-probe")
                                    {
                                        probe_ids.insert(uuid_lower);
                                    } else if msg.first() == Some(&0x0a) {
                                        if let Some((tlen, tstart)) = read_proto_varint(msg, 1) {
                                            if (1..=180).contains(&tlen) {
                                                if let Some(tslice) = msg.get(tstart..tstart + tlen) {
                                                    if let Ok(raw_title) = std::str::from_utf8(tslice) {
                                                        if !raw_title.contains('\n') && !raw_title.contains('\0') {
                                                            if let Some(clean) = normalize_thread_title(raw_title) {
                                                                titles.insert(uuid_lower, clean);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            i += 39;
                            continue;
                        }
                    }
                }
                i += 1;
            }
        }
    }

    let mut cache = antigravity_summary_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache.len() > 16 {
        cache.clear();
    }
    cache.insert(
        pb_path,
        AntigravitySummaryCache {
            mtime_ms,
            size,
            titles: titles.clone(),
            probe_ids: probe_ids.clone(),
        },
    );
    (titles, probe_ids)
}

/// Reads the untruncated `tool_calls` array for a given `step_index` from sibling
/// `transcript_full.jsonl` when Antigravity's compact `transcript.jsonl` marked
/// `"truncated_fields": ["tool_calls"]`.
fn resolve_antigravity_full_tool_calls(transcript_path: &Path, step_record: &Value) -> Option<Vec<Value>> {
    let step_idx = step_record.get("step_index").and_then(Value::as_u64)?;
    let full_path = transcript_path.with_file_name("transcript_full.jsonl");
    let needle_compact = format!("\"step_index\":{step_idx},");
    let needle_spaced = format!("\"step_index\": {step_idx},");
    let lines = read_tail_lines_filtered(&full_path, MAX_ANTIGRAVITY_FULL_TAIL_BYTES, |line| {
        line.contains(&needle_compact) || line.contains(&needle_spaced)
    });
    for line in lines.iter().rev() {
        let Ok(v) = automater_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if v.get("step_index").and_then(Value::as_u64) == Some(step_idx) {
            if let Some(arr) = v.get("tool_calls").and_then(Value::as_array) {
                return Some(arr.clone());
            }
        }
    }
    None
}

/// `skip` rejects a conversation by its id.
/// Always checks every bare-UUID folder in `brain_root`: appending to
/// `<conv>/.system_generated/logs/transcript.jsonl` does not update `<conv>`'s own mtime.
fn find_antigravity_chats(
    brain_root: &Path,
    _dates: Dates,
    skip: impl Fn(&str) -> bool,
    found: &mut Vec<(u64, PathBuf)>,
) {
    for conv in list_dir(brain_root) {
        if conv.is_dir && is_bare_uuid(&conv.name) && !skip(&conv.name) {
            let log_path = conv
                .path
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            found.extend(file_mtime_ms(&log_path).map(|mtime| (mtime, log_path)));
        }
    }
}

fn scan_antigravity_sessions(
    brain_root: &Path,
    files: &mut ChatFiles,
    now_ms: u64,
    child_ids: &HashSet<String>,
    agy_titles: &HashMap<String, String>,
    agy_probe_ids: &HashSet<String>,
    out: &mut Vec<AgentSessionDot>,
) {
    let skip = |conv_id: &str| {
        let conv_lower = conv_id.to_ascii_lowercase();
        child_ids.contains(conv_id) || child_ids.contains(&conv_lower) || agy_probe_ids.contains(&conv_lower)
    };
    let candidates = files.active(brain_root, now_ms, |root, dates, found| {
        find_antigravity_chats(root, dates, skip, found)
    });
    let candidates = candidates
        .into_iter()
        .map(|(mtime, size, fp)| (mtime, size, folder_above(&fp, 3), fp))
        .filter(|chat| !skip(&chat.2));

    let mut kept = 0usize;
    for (mtime, size, conv_id, fp) in candidates {
        if kept >= 16 {
            break;
        }
        let conv_lower = conv_id.to_ascii_lowercase();
        let cached_entry = {
            let cache = transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache
                .get(&fp)
                .filter(|c| c.mtime_ms == mtime && c.size == size && now_ms <= c.until_ms)
                .map(|c| c.entry.clone())
        };
        if let Some(entry) = cached_entry {
            match entry {
                CachedTranscriptEntry::SubagentOrSkipped => continue,
                CachedTranscriptEntry::Dot {
                    mut dot,
                    lookup_ids,
                    jsonl_title: _,
                    fallback_title,
                    idle_prompt,
                } => {
                    if lookup_ids.iter().any(|id| child_ids.contains(id)) {
                        continue;
                    }
                    settle(&mut dot, idle_prompt, now_ms);
                    dot.title = agy_titles
                        .get(&conv_lower)
                        .cloned()
                        .unwrap_or(fallback_title);
                    out.push(dot);
                    kept += 1;
                    continue;
                }
            }
        }

        let head_lines = read_head_lines(&fp, MAX_HEAD_BYTES);
        let mut checked_first = false;
        let mut is_subagent = false;
        let mut first_user_title: Option<String> = None;

        for line in &head_lines {
            let Ok(v) = automater_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if !checked_first {
                checked_first = true;
                if antigravity_first_record_is_subagent(&v, &conv_id) {
                    is_subagent = true;
                    break;
                }
            }
            if first_user_title.is_none()
                && v.get("type").and_then(Value::as_str) == Some("USER_INPUT")
                && v.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT")
            {
                if let Some(content) = v.get("content").and_then(Value::as_str) {
                    first_user_title = unwrap_antigravity_user_request_title(content);
                }
            }
        }
        if is_subagent {
            transcript_scan_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    fp,
                    CachedTranscriptScan {
                        mtime_ms: mtime,
                        size,
                        until_ms: u64::MAX,
                        entry: CachedTranscriptEntry::SubagentOrSkipped,
                    },
                );
            continue;
        }

        let tail_lines = read_tail_lines(&fp, MAX_ANTIGRAVITY_TAIL_BYTES);
        let parsed: Vec<Value> = tail_lines
            .iter()
            .filter_map(|l| automater_json::from_str::<Value>(l.trim()).ok())
            .collect();

        if first_user_title.is_none() {
            for v in &parsed {
                if v.get("type").and_then(Value::as_str) == Some("USER_INPUT")
                    && v.get("source").and_then(Value::as_str) == Some("USER_EXPLICIT")
                {
                    if let Some(content) = v.get("content").and_then(Value::as_str) {
                        if let Some(t) = unwrap_antigravity_user_request_title(content) {
                            first_user_title = Some(t);
                            break;
                        }
                    }
                }
            }
        }

        let fallback_title = first_user_title.unwrap_or_else(|| "Antigravity session".into());
        let title = agy_titles
            .get(&conv_lower)
            .cloned()
            .unwrap_or_else(|| fallback_title.clone());
        let recent = now_ms.saturating_sub(mtime) <= WORKING_RECENCY_MS;
        let mut state = if recent {
            AgentDotState::Working
        } else {
            AgentDotState::Done
        };
        let mut prompt: Option<String> = None;
        let mut prompt_kind: Option<AgentPromptKind> = None;
        let mut questions: Option<Vec<AgentQuestionItem>> = None;
        let mut active_prompt: Option<String> = Some("Active session".into());
        let mut idle_prompt: Option<String> = None;

        // Walk backwards: `PLANNER_RESPONSE` emits `tool_calls`, and each completed tool writes a
        // subsequent `GENERIC` step. An `ask_question` tool call without a corresponding completed
        // `GENERIC` answer step (or subsequent `USER_INPUT` / newer `PLANNER_RESPONSE`) is live!
        let mut generic_steps_after = 0usize;
        for v in parsed.iter().rev() {
            let rtype = v.get("type").and_then(Value::as_str).unwrap_or("");
            if rtype == "USER_INPUT" {
                break;
            }
            if rtype == "GENERIC" {
                generic_steps_after += 1;
                continue;
            }
            if rtype == "PLANNER_RESPONSE" {
                if let Some(txt) = v.get("content").and_then(Value::as_str) {
                    let prev = truncate_preview(txt, 80);
                    if !prev.is_empty() {
                        idle_prompt = Some(prev.clone());
                        active_prompt = Some(prev);
                    }
                }
                if let Some(tcs) = v.get("tool_calls").and_then(Value::as_array) {
                    if !tcs.is_empty() {
                        let unresolved_count = tcs.len().saturating_sub(generic_steps_after);
                        if unresolved_count > 0 {
                            if let Some(q_tc) = tcs.iter().rev().find(|tc| {
                                tc.get("name")
                                    .and_then(Value::as_str)
                                    .is_some_and(is_question_tool_name)
                            }) {
                                let tool_calls_truncated = v
                                    .get("truncated_fields")
                                    .and_then(Value::as_array)
                                    .is_some_and(|arr| {
                                        arr.iter().any(|f| f.as_str() == Some("tool_calls"))
                                    });
                                let mut qs = if tool_calls_truncated {
                                    Vec::new()
                                } else {
                                    q_tc.get("args")
                                        .map(parse_question_items)
                                        .unwrap_or_default()
                                };
                                if qs.is_empty() {
                                    if let Some(full_tcs) = resolve_antigravity_full_tool_calls(&fp, v) {
                                        if let Some(full_q_tc) = full_tcs.iter().rev().find(|tc| {
                                            tc.get("name")
                                                .and_then(Value::as_str)
                                                .is_some_and(is_question_tool_name)
                                        }) {
                                            qs = full_q_tc
                                                .get("args")
                                                .map(parse_question_items)
                                                .unwrap_or_default();
                                        }
                                    }
                                    if qs.is_empty() && tool_calls_truncated {
                                        qs = q_tc
                                            .get("args")
                                            .map(parse_question_items)
                                            .unwrap_or_default();
                                    }
                                }
                                state = AgentDotState::Waiting;
                                prompt_kind = Some(AgentPromptKind::Question);
                                prompt = Some(if !qs.is_empty() {
                                    question_preview_line(&qs)
                                } else {
                                    "Waiting for your answer".into()
                                });
                                questions = (!qs.is_empty()).then_some(qs);
                                break;
                            }
                            if let Some(last_name) = tcs
                                .last()
                                .and_then(|tc| tc.get("name"))
                                .and_then(Value::as_str)
                            {
                                active_prompt = Some(format!("Running {last_name}"));
                            }
                        }
                    }
                }
                break;
            }
        }

        if !state.needs_attention() {
            prompt = if recent {
                active_prompt
            } else {
                idle_prompt.clone()
            };
        }

        let dot = AgentSessionDot {
            session_id: format!("antigravity:{conv_id}"),
            provider: "antigravity".into(),
            title: title.clone(),
            workspace: None,
            state,
            prompt,
            prompt_kind,
            questions,
            target_host: None,
            updated_at_ms: mtime,
        };

        transcript_scan_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                fp,
                CachedTranscriptScan {
                    mtime_ms: mtime,
                    size,
                    until_ms: u64::MAX,
                    entry: CachedTranscriptEntry::Dot {
                        dot: dot.clone(),
                        lookup_ids: vec![conv_id],
                        jsonl_title: Some(title),
                        fallback_title,
                        idle_prompt,
                    },
                },
            );

        out.push(dot);
        kept += 1;
    }
}

fn unwrap_grok_user_query_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = if let Some(rest) = trimmed.strip_prefix("<user_query>") {
        match rest.find("</user_query>") {
            Some(end) => rest[..end].trim(),
            None => rest.trim(),
        }
    } else {
        trimmed
    };
    normalize_thread_title(inner)
}

fn find_grok_cli_chats(
    sessions_root: &Path,
    dates: Dates,
    child_ids: &HashSet<String>,
    found: &mut Vec<(u64, PathBuf)>,
) {
    for proj in list_dir(sessions_root) {
        let slug_lower = proj.name.to_ascii_lowercase();
        if !proj.is_dir
            || proj.mtime_ms < dates.groups_since_ms
            || slug_lower.contains("quota-probe")
            || slug_lower.contains("guard-session-")
            || is_worker_or_probe_path(&proj.path.to_string_lossy())
        {
            continue;
        }
        for chat in list_dir(&proj.path) {
            // Grok replaces files beside the chat with every change, which renews this date.
            if chat.is_dir
                && chat.mtime_ms >= dates.chats_since_ms
                && !chat.name.eq_ignore_ascii_case("subagents")
                && !child_ids.contains(&chat.name)
            {
                let chat_fp = chat.path.join("chat_history.jsonl");
                found.extend(file_mtime_ms(&chat_fp).map(|mtime| (mtime, chat_fp)));
            }
        }
    }
}

/// Strictly read-only scanner for Grok CLI `~/.grok/sessions/<project>/<session>/chat_history.jsonl`.
/// Never touches `~/.grok/downloads` or any CLI runtime/launcher files.
fn scan_grok_cli_sessions(
    sessions_root: &Path,
    files: &mut ChatFiles,
    now_ms: u64,
    child_ids: &HashSet<String>,
    out: &mut Vec<AgentSessionDot>,
) {
    let candidates = files.active(sessions_root, now_ms, |root, dates, found| {
        find_grok_cli_chats(root, dates, child_ids, found)
    });
    let candidates = candidates
        .into_iter()
        .map(|(mtime, size, fp)| (mtime, size, folder_above(&fp, 1), fp))
        .filter(|chat| !child_ids.contains(&chat.2));

    for (mtime, size, sid, fp) in candidates.take(10) {
        let recent = now_ms.saturating_sub(mtime) <= WORKING_RECENCY_MS;
        let stamp = (mtime, size, recent);
        if let Some(known) = known_dot(&fp, stamp) {
            out.extend(known);
            continue;
        }
        let head_lines = read_head_lines(&fp, MAX_HEAD_BYTES);
        let mut title: Option<String> = None;
        for line in &head_lines {
            let Ok(v) = automater_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if v.get("type").and_then(Value::as_str) == Some("user") {
                if let Some(content) = v.get("content") {
                    let raw_txt = match content {
                        Value::String(s) => Some(s.as_str()),
                        Value::Array(arr) => arr.iter().find_map(|b| {
                            (b.get("type").and_then(Value::as_str) == Some("text"))
                                .then(|| b.get("text").and_then(Value::as_str))
                                .flatten()
                        }),
                        _ => None,
                    };
                    if let Some(t) = raw_txt.and_then(unwrap_grok_user_query_title) {
                        title = Some(t);
                        break;
                    }
                }
            }
        }

        let tail_lines = read_tail_lines(&fp, MAX_GROK_TAIL_BYTES);
        let parsed: Vec<Value> = tail_lines
            .iter()
            .filter_map(|l| automater_json::from_str::<Value>(l.trim()).ok())
            .collect();

        let mut state = if recent {
            AgentDotState::Working
        } else {
            AgentDotState::Done
        };
        let mut prompt: Option<String> = if recent {
            Some("Active session".into())
        } else {
            None
        };
        let mut prompt_kind: Option<AgentPromptKind> = None;
        let mut questions: Option<Vec<AgentQuestionItem>> = None;
        let mut resolved_ids: HashSet<String> = HashSet::new();

        for v in parsed.iter().rev() {
            let rtype = v
                .get("type")
                .or_else(|| v.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if rtype == "user" {
                let mut had_tool_res = false;
                if let Some(arr) = v.get("content").and_then(Value::as_array) {
                    for b in arr {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            had_tool_res = true;
                            if let Some(tid) = b.get("tool_use_id").and_then(Value::as_str) {
                                resolved_ids.insert(tid.to_string());
                            }
                        }
                    }
                }
                if !had_tool_res {
                    break;
                }
            } else if rtype == "tool" {
                if let Some(tid) = v
                    .get("tool_call_id")
                    .or_else(|| v.get("tool_use_id"))
                    .and_then(Value::as_str)
                {
                    resolved_ids.insert(tid.to_string());
                }
            } else if rtype == "assistant" {
                if let Some(tcs) = v
                    .get("tool_calls")
                    .or_else(|| v.get("content"))
                    .and_then(Value::as_array)
                {
                    for tc in tcs.iter().rev() {
                        let name = tc
                            .get("name")
                            .or_else(|| tc.pointer("/function/name"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !is_question_tool_name(name) {
                            continue;
                        }
                        let tid = tc.get("id").and_then(Value::as_str);
                        if tid.is_some_and(|id| resolved_ids.contains(id)) {
                            continue;
                        }
                        let args = tc
                            .get("input")
                            .or_else(|| tc.get("args"))
                            .or_else(|| tc.pointer("/function/arguments"));
                        let qs = args.map(parse_question_items).unwrap_or_default();
                        state = AgentDotState::Waiting;
                        prompt_kind = Some(AgentPromptKind::Question);
                        prompt = Some(if !qs.is_empty() {
                            question_preview_line(&qs)
                        } else {
                            "Waiting for your answer".into()
                        });
                        questions = (!qs.is_empty()).then_some(qs);
                        break;
                    }
                }
                if state.needs_attention() {
                    break;
                }
                if let Some(txt) = v.get("content").and_then(Value::as_str) {
                    let prev = truncate_preview(txt, 80);
                    if !prev.is_empty() {
                        prompt = Some(prev);
                        break;
                    }
                }
            }
        }

        let dot = AgentSessionDot {
            session_id: format!("grok:{sid}"),
            provider: "grok".into(),
            title: title.unwrap_or_else(|| "Grok session".into()),
            workspace: None,
            state,
            prompt,
            prompt_kind,
            questions,
            target_host: None,
            updated_at_ms: mtime,
        };
        remember_dot(&fp, stamp, Some(dot.clone()));
        out.push(dot);
    }
}

fn decode_grok_bot_roster_scope(filename: &str) -> Option<String> {
    let stem = filename.strip_suffix(".blob")?;
    if stem.is_empty() || stem.len() > 2048 {
        return None;
    }
    let mut output = Vec::with_capacity(stem.len() * 5 / 8);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for symbol in stem.bytes() {
        let val = match symbol {
            b'a'..=b'z' => u32::from(symbol - b'a'),
            b'A'..=b'Z' => u32::from(symbol - b'A'),
            b'2'..=b'7' => u32::from(symbol - b'2') + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    let key = String::from_utf8(output).ok()?;
    let scope = key.strip_suffix(".roster.last-roster")?;
    (scope.starts_with("sand.client.slice.account.")
        && scope.len() > "sand.client.slice.account.".len())
    .then(|| scope.to_string())
}

/// Parses a roster again only when its date or size changed.
fn read_grok_bot_roster(path: &Path, stamp: (u64, u64)) -> Option<Arc<Value>> {
    static LAST: Mutex<BTreeMap<PathBuf, ((u64, u64), Arc<Value>)>> = Mutex::new(BTreeMap::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, roster)) = last.get(path).filter(|known| known.0 == stamp) {
        return Some(Arc::clone(roster));
    }
    let mut raw = String::new();
    let file = fs::File::open(path).ok()?;
    file.take(MAX_GROK_ROSTER_BYTES).read_to_string(&mut raw).ok()?;
    let roster = Arc::new(automater_json::from_str::<Value>(raw.trim()).ok()?);
    last.insert(path.to_path_buf(), (stamp, Arc::clone(&roster)));
    Some(roster)
}

/// Strictly read-only scanner for Grok Bot Desktop's `sand-client-persistence` `last-roster` blob.
/// Surfaces bots with `awaitingUserResponse.tabId` as live `Waiting` Q&A prompts, plus recent bots.
fn scan_grok_bot_roster(persistence_root: &Path, now_ms: u64, out: &mut Vec<AgentSessionDot>) {
    let Ok(entries) = fs::read_dir(persistence_root) else {
        return;
    };
    let mut rosters: Vec<(u64, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if decode_grok_bot_roster_scope(&fname).is_none() {
            continue;
        }
        let fp = entry.path();
        if let Some((mtime, size)) = file_mtime_and_size(&fp) {
            if size <= MAX_GROK_ROSTER_BYTES {
                rosters.push((mtime, size, fp));
            }
        }
    }
    rosters.sort_by(|a, b| b.0.cmp(&a.0));

    for (roster_mtime, size, fp) in rosters.into_iter().take(2) {
        let Some(roster) = read_grok_bot_roster(&fp, (roster_mtime, size)) else {
            continue;
        };
        if !matches!(roster.get("schemaVersion").and_then(Value::as_u64), Some(2..=4)) {
            continue;
        }
        let Some(rows) = roster.pointer("/value/rows").and_then(Value::as_array) else {
            continue;
        };

        let mut non_waiting_added = 0usize;
        for bot in rows.iter().take(200) {
            let Some(id) = bot
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128)
            else {
                continue;
            };
            let title = bot
                .get("name")
                .or_else(|| bot.get("title"))
                .and_then(Value::as_str)
                .and_then(normalize_thread_title)
                .unwrap_or_else(|| "Grok Bot".into());
            let bot_ts = bot
                .get("lastActivityAt")
                .or_else(|| bot.get("updatedAt"))
                .and_then(Value::as_u64)
                .unwrap_or(roster_mtime);
            let awaiting_tab = bot
                .pointer("/awaitingUserResponse/tabId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if awaiting_tab.is_some() {
                let since = bot
                    .pointer("/awaitingUserResponse/since")
                    .and_then(Value::as_u64)
                    .unwrap_or(bot_ts);
                let prompt_text = bot
                    .pointer("/awaitingUserResponse/prompt")
                    .or_else(|| bot.pointer("/awaitingUserResponse/question"))
                    .and_then(Value::as_str)
                    .map(|s| truncate_preview(s, 88))
                    .unwrap_or_else(|| "Waiting for your response in Grok Bot".into());
                let qs = bot
                    .get("awaitingUserResponse")
                    .map(parse_question_items)
                    .unwrap_or_default();
                out.push(AgentSessionDot {
                    session_id: format!("grok-bot:{id}"),
                    provider: "grok-bot".into(),
                    title,
                    workspace: None,
                    state: AgentDotState::Waiting,
                    prompt: Some(prompt_text),
                    prompt_kind: Some(AgentPromptKind::Question),
                    questions: (!qs.is_empty()).then_some(qs),
                    target_host: None,
                    updated_at_ms: since.max(bot_ts),
                });
            } else if non_waiting_added < 3 && now_ms.saturating_sub(bot_ts) <= ACTIVE_WINDOW_MS {
                non_waiting_added += 1;
                let recent = now_ms.saturating_sub(bot_ts) <= WORKING_RECENCY_MS;
                out.push(AgentSessionDot {
                    session_id: format!("grok-bot:{id}"),
                    provider: "grok-bot".into(),
                    title,
                    workspace: None,
                    state: if recent {
                        AgentDotState::Working
                    } else {
                        AgentDotState::Done
                    },
                    prompt: if recent {
                        Some("Active bot".into())
                    } else {
                        None
                    },
                    prompt_kind: None,
                    questions: None,
                    target_host: None,
                    updated_at_ms: bot_ts,
                });
            }
        }
    }
}

fn looks_destructive_agent_prompt(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    [
        "git push",
        "force-push",
        "--force",
        "drop table",
        "production",
        "deploy",
        "publish",
        ".env",
        "secret",
        "api key",
        "delete ",
        "rm -",
        "sudo ",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn looks_strictly_safe_test_or_read(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    if lower.is_empty() || lower.contains("&&") || lower.contains(';') || lower.contains('|') {
        return false;
    }
    [
        "cargo test",
        "cargo check",
        "vitest run",
        "jest ",
        "pytest",
        "tsc --noemit",
        "pnpm typecheck",
        "read file",
        "git status",
        "git diff",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchtower_prioritizes_blocked_and_waiting_and_guards_prompts() {
        let mut wt = Watchtower::new(SupervisorPolicy::AutoApproveSafeTests);
        wt.upsert_dot(AgentSessionDot {
            session_id: "claude-1".into(),
            provider: "claude".into(),
            title: "payments-api".into(),
            workspace: Some("/repo/payments".into()),
            state: AgentDotState::Waiting,
            prompt: Some("Allow tool: run `cargo test -p payments`?".into()),
            prompt_kind: Some(AgentPromptKind::Approval),
            questions: None,
            target_host: None,
            updated_at_ms: 100,
        });
        wt.upsert_dot(AgentSessionDot {
            session_id: "codex-2".into(),
            provider: "codex".into(),
            title: "infra-deploy".into(),
            workspace: None,
            state: AgentDotState::Blocked,
            prompt: Some("Allow `git push --force origin main`?".into()),
            prompt_kind: Some(AgentPromptKind::Approval),
            questions: None,
            target_host: Some("computer:staging-1".into()),
            updated_at_ms: 90,
        });
        wt.upsert_dot(AgentSessionDot {
            session_id: "grokbot-3".into(),
            provider: "grok-bot".into(),
            title: "pr-reviewer".into(),
            workspace: None,
            state: AgentDotState::Working,
            prompt: None,
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 120,
        });
        wt.upsert_dot(AgentSessionDot {
            session_id: "claude-qa".into(),
            provider: "claude".into(),
            title: "theme-polish".into(),
            workspace: None,
            state: AgentDotState::Waiting,
            prompt: Some("Switch to dark text?".into()),
            prompt_kind: Some(AgentPromptKind::Question),
            questions: Some(vec![AgentQuestionItem {
                id: "Dark themes".into(),
                header: Some("Dark themes".into()),
                question: "Switch to dark text?".into(),
                multi_select: false,
                options: vec![AgentQuestionOption {
                    label: "Dark text".into(),
                    description: Some("Improves contrast".into()),
                    recommended: true,
                    preview: None,
                }],
            }]),
            target_host: None,
            updated_at_ms: 110,
        });

        assert_eq!(wt.attention_count(), 3);
        let ordered = wt.list(None);
        assert_eq!(ordered[0].session_id, "codex-2");
        assert_eq!(ordered[1].session_id, "claude-qa");
        assert_eq!(ordered[2].session_id, "claude-1");

        assert!(matches!(
            wt.evaluate_waiting_prompt("claude-1"),
            BossActionPolicy::AutoApprove { .. }
        ));
        assert!(matches!(
            wt.evaluate_waiting_prompt("claude-qa"),
            BossActionPolicy::EscalateToUser { .. }
        ));
        assert!(matches!(
            wt.evaluate_waiting_prompt("codex-2"),
            BossActionPolicy::HardDeny { .. }
        ));
    }

    #[test]
    fn scans_claude_codex_and_gemini_qa_questions_and_filters_out_subagents() {
        let dir = std::env::temp_dir().join(format!(
            "wingsuit-boss-qa-scan-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        // Agent-team parent-links ledger marks `ledger-child` as a subagent.
        let ledger_dir = dir.join(".automater").join("agent-team");
        fs::create_dir_all(&ledger_dir).unwrap();
        fs::write(
            ledger_dir.join("parent-links.jsonl"),
            r#"{"parentSessionId":"parent-1","childSessionId":"ledger-child"}"#,
        )
        .unwrap();

        // 1. Claude parent chat with multi-question AskUserQuestion (including Recommended tag)
        let claude_proj = dir
            .join(".claude")
            .join("projects")
            .join("-repo-frosty-cohen");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("parent-qa.jsonl"),
            concat!(
                r#"{"type":"user","sessionId":"parent-qa","isSidechain":false,"cwd":"/repo/frosty-cohen","message":{"role":"user","content":"Fix contrast"}}"#,
                "\n",
                r#"{"type":"assistant","sessionId":"parent-qa","isSidechain":false,"cwd":"/repo/frosty-cohen","message":{"content":[{"type":"tool_use","id":"tu-1","name":"AskUserQuestion","input":{"questions":[{"header":"Dark themes","question":"Switch white text on coloured buttons to dark text?","multiSelect":false,"options":[{"label":"Dark text (Recommended)","description":"Contrast goes from 1.8-2.9 to 4.7-8.6."},{"label":"Keep white text","description":"Nothing changes."}]},{"header":"Brand blue","question":"Deepen brand blue?","multiSelect":false,"options":[{"label":"Deeper blue (Recommended)","description":"White text stays."}]}]}}],"stop_reason":"tool_use"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 2. Claude subagent (`isSidechain: true`) MUST be filtered out!
        fs::write(
            claude_proj.join("worker-sidechain.jsonl"),
            concat!(
                r#"{"type":"assistant","sessionId":"worker-sidechain","isSidechain":true,"cwd":"/repo/frosty-cohen","message":{"content":[{"type":"tool_use","id":"tu-sub","name":"AskUserQuestion","input":{"question":"Should never surface"}}],"stop_reason":"tool_use"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 3. Claude session with regular Bash tool_use (not AskUserQuestion) MUST NOT falsely flip to Waiting!
        fs::write(
            claude_proj.join("regular-tool.jsonl"),
            concat!(
                r#"{"type":"assistant","sessionId":"regular-tool","isSidechain":false,"cwd":"/repo/payments-api","message":{"content":[{"type":"tool_use","id":"tu-bash","name":"Bash","input":{"command":"cargo test"}}],"stop_reason":"tool_use"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 4. Codex parent chat with modern `response_item` `function_call` `request_user_input`
        let codex_day = dir
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("12")
            .join("24");
        fs::create_dir_all(&codex_day).unwrap();
        let codex_args = automater_json::json!({
            "questions": [{
                "id": "deploy_target",
                "header": "Target",
                "question": "Which environment should we verify first?",
                "options": [
                    { "label": "Staging (Recommended)", "description": "Safe sandbox check" },
                    { "label": "Local only", "description": "Skip remote probe" }
                ]
            }]
        })
        .to_string();
        let codex_call = automater_json::json!({
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "functions.request_user_input",
                "call_id": "call-qa-1",
                "arguments": codex_args
            }
        });
        fs::write(
            codex_day.join("rollout-2026-12-24T01-00-00-parent-codex.jsonl"),
            format!(
                "{}\n{}\n",
                r#"{"type":"session_meta","payload":{"id":"parent-codex","cwd":"/repo/shop-frontend","source":"vscode","thread_source":"user"}}"#,
                codex_call
            ),
        )
        .unwrap();

        // 5. Codex spawned subagent (`source.subagent.thread_spawn`) MUST be filtered out!
        fs::write(
            codex_day.join("rollout-2026-12-24T01-01-00-sub-codex.jsonl"),
            format!(
                "{}\n{}\n",
                r#"{"type":"session_meta","payload":{"id":"sub-codex","cwd":"/repo/shop-frontend","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent-codex"}}}}}"#,
                codex_call
            ),
        )
        .unwrap();

        // 6. Gemini CLI parent chat (`kind: "main"`) with unresolved `ask_user` Q&A
        let gemini_chats = dir.join(".gemini").join("tmp").join("automater").join("chats");
        fs::create_dir_all(&gemini_chats).unwrap();
        fs::write(
            gemini_chats.join("session-2026-12-24T01-02-gem-main.jsonl"),
            concat!(
                r#"{"sessionId":"gem-main","projectPath":"/repo/automater","kind":"main"}"#,
                "\n",
                r#"{"id":"m1","type":"user","content":"Check release"}"#,
                "\n",
                r#"{"id":"m2","type":"gemini","content":"","toolCalls":[{"id":"tc1","name":"ask_user","args":{"questions":[{"header":"Release","question":"Publish signed candidate now?","options":["(Recommended) Yes, build & sign","Wait for manual check"]}]}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        // 7. Gemini CLI subagent (`kind: "subagent"`) MUST be filtered out!
        fs::write(
            gemini_chats.join("session-2026-12-24T01-03-gem-sub.jsonl"),
            concat!(
                r#"{"sessionId":"gem-sub","projectPath":"/repo/automater","kind":"subagent"}"#,
                "\n",
                r#"{"id":"m2","type":"gemini","content":"","toolCalls":[{"id":"tc2","name":"ask_user","args":{"questions":[{"question":"Hidden subagent question"}]}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        // 8. Ledger-linked child MUST be filtered out!
        fs::write(
            claude_proj.join("ledger-child.jsonl"),
            r#"{"type":"assistant","sessionId":"ledger-child","isSidechain":false,"cwd":"/repo/frosty-cohen","message":{"content":[{"type":"tool_use","id":"tu-led","name":"AskUserQuestion","input":{"question":"Hidden ledger child"}}],"stop_reason":"tool_use"}}"#,
        )
        .unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        // Simulate 3 minutes later so `regular-tool.jsonl` is > WORKING_RECENCY_MS (must be Done, NOT Waiting!).
        let dots = scan_local_ai_sessions_in(&dir, now + 180_000);

        let ids: Vec<&str> = dots.iter().map(|d| d.session_id.as_str()).collect();
        assert!(!ids.iter().any(|id| id.contains("worker-sidechain")));
        assert!(!ids.iter().any(|id| id.contains("sub-codex")));
        assert!(!ids.iter().any(|id| id.contains("gem-sub")));
        assert!(!ids.iter().any(|id| id.contains("ledger-child")));

        // Claude multi-question Q&A parsed cleanly with full question text + Recommended stripped!
        let claude_qa = dots
            .iter()
            .find(|d| d.session_id == "claude:parent-qa")
            .expect("claude parent qa");
        assert_eq!(claude_qa.state, AgentDotState::Waiting);
        assert_eq!(claude_qa.prompt_kind, Some(AgentPromptKind::Question));
        let c_qs = claude_qa.questions.as_ref().expect("claude questions");
        assert_eq!(c_qs.len(), 2);
        assert_eq!(c_qs[0].header.as_deref(), Some("Dark themes"));
        assert_eq!(c_qs[0].options[0].label, "Dark text");
        assert!(c_qs[0].options[0].recommended);
        assert_eq!(
            c_qs[0].options[0].description.as_deref(),
            Some("Contrast goes from 1.8-2.9 to 4.7-8.6.")
        );

        // Claude regular tool_use > 90s ago MUST be Done, NEVER Waiting!
        let regular = dots
            .iter()
            .find(|d| d.session_id == "claude:regular-tool")
            .expect("claude regular tool");
        assert_eq!(regular.state, AgentDotState::Done);

        // Codex `functions.request_user_input` parsed cleanly!
        let codex_qa = dots
            .iter()
            .find(|d| d.provider == "codex")
            .expect("codex parent qa");
        assert_eq!(codex_qa.state, AgentDotState::Waiting);
        assert_eq!(codex_qa.prompt_kind, Some(AgentPromptKind::Question));
        let x_qs = codex_qa.questions.as_ref().expect("codex questions");
        assert_eq!(x_qs.len(), 1);
        assert_eq!(x_qs[0].options[0].label, "Staging");
        assert!(x_qs[0].options[0].recommended);

        // Gemini `ask_user` parsed cleanly with `(Recommended)` prefix stripped!
        let gemini_qa = dots
            .iter()
            .find(|d| d.session_id == "gemini:gem-main")
            .expect("gemini parent qa");
        assert_eq!(gemini_qa.state, AgentDotState::Waiting);
        assert_eq!(gemini_qa.prompt_kind, Some(AgentPromptKind::Question));
        let g_qs = gemini_qa.questions.as_ref().expect("gemini questions");
        assert_eq!(g_qs.len(), 1);
        assert_eq!(g_qs[0].options[0].label, "Yes, build & sign");
        assert!(g_qs[0].options[0].recommended);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_scanned_prunes_stale_scanned_sessions_without_touching_manual_dots() {
        let mut wt = Watchtower::new(SupervisorPolicy::NotifyAndAsk);
        wt.upsert_dot(AgentSessionDot {
            session_id: "manual:1".into(),
            provider: "claude".into(),
            title: "manual".into(),
            workspace: None,
            state: AgentDotState::Waiting,
            prompt: Some("Allow?".into()),
            prompt_kind: Some(AgentPromptKind::Approval),
            questions: None,
            target_host: None,
            updated_at_ms: 10,
        });
        assert!(wt.sync_scanned(vec![AgentSessionDot {
            session_id: "claude:scanned-1".into(),
            provider: "claude".into(),
            title: "scanned".into(),
            workspace: None,
            state: AgentDotState::Waiting,
            prompt: Some("Q?".into()),
            prompt_kind: Some(AgentPromptKind::Question),
            questions: None,
            target_host: None,
            updated_at_ms: 20,
        }]));
        assert_eq!(wt.list(None).len(), 2);

        // Next scan omits claude:scanned-1 -> pruned, while manual:1 stays intact!
        assert!(wt.sync_scanned(vec![]));
        let remaining = wt.list(None);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].session_id, "manual:1");
    }

    #[test]
    fn resolves_updated_chat_thread_titles_for_claude_codex_and_gemini() {
        let dir = std::env::temp_dir().join(format!(
            "wingsuit-boss-titles-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        // 1. Claude JSONL with `custom-title` overrides worktree slug `frosty-cohen-8e9e12`.
        let claude_proj = dir
            .join(".claude")
            .join("projects")
            .join("--wsl-frosty-cohen-8e9e12");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("0b07fd63-fefa-46d1-8ed2-b89aee9a521d.jsonl"),
            concat!(
                r#"{"type":"user","sessionId":"0b07fd63-fefa-46d1-8ed2-b89aee9a521d","isSidechain":false,"cwd":"/repo/.claude/worktrees/frosty-cohen-8e9e12","message":{"role":"user","content":"Check buttons"}}"#,
                "\n",
                r#"{"type":"custom-title","customTitle":"Lite: make accent button text readable in dark themes","sessionId":"0b07fd63-fefa-46d1-8ed2-b89aee9a521d"}"#,
                "\n",
                r#"{"type":"assistant","sessionId":"0b07fd63-fefa-46d1-8ed2-b89aee9a521d","isSidechain":false,"cwd":"/repo/.claude/worktrees/frosty-cohen-8e9e12","message":{"content":[{"type":"tool_use","id":"tu-1","name":"AskUserQuestion","input":{"question":"Switch to dark text?"}}],"stop_reason":"tool_use"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 2. Claude Desktop sidebar title (`claude-code-sessions/.../local_*.json`) overrides worktree slug too,
        //    even with a huge MCP tool blob after the 4 KiB prefix.
        fs::write(
            claude_proj.join("desk-only-uuid.jsonl"),
            r#"{"type":"assistant","sessionId":"desk-only-uuid","isSidechain":false,"cwd":"/repo/.claude/worktrees/sleepy-hopper","message":{"content":[{"type":"tool_use","id":"tu-2","name":"AskUserQuestion","input":{"question":"Approve?"}}],"stop_reason":"tool_use"}}"#,
        )
        .unwrap();
        let claude_desk = dir
            .join("claude-desktop")
            .join("org-1")
            .join("user-1");
        fs::create_dir_all(&claude_desk).unwrap();
        let big_blob = "x".repeat(12_000);
        fs::write(
            claude_desk.join("local_abc.json"),
            format!(
                r#"{{"recordKind":"ccd","cliSessionId":"desk-only-uuid","title":"Desktop Renamed Sidebar Title","enabledMcpTools":"{big_blob}"}}"#
            ),
        )
        .unwrap();

        // 3. Codex `session_index.jsonl` latest `thread_name` wins after rename!
        let codex_home = dir.join(".codex");
        let codex_day = codex_home.join("sessions").join("2026").join("12").join("24");
        fs::create_dir_all(&codex_day).unwrap();
        fs::write(
            codex_home.join("session_index.jsonl"),
            concat!(
                r#"{"id":"01a29c8e-ec9e-7213-856f-01716893c3d5","thread_name":"Old Title"}"#,
                "\n",
                r#"{"id":"01a29c8e-ec9e-7213-856f-01716893c3d5","thread_name":"Add app referral tracking links"}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            codex_day.join("rollout-2026-12-24T02-00-00-01a29c8e-ec9e-7213-856f-01716893c3d5.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"01a29c8e-ec9e-7213-856f-01716893c3d5","cwd":"/repo/automater","source":"vscode","thread_source":"user"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Done"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // 4. Gemini explicit `summary` overrides raw workspace folder name!
        let gemini_chats = dir.join(".gemini").join("tmp").join("automater").join("chats");
        fs::create_dir_all(&gemini_chats).unwrap();
        fs::write(
            gemini_chats.join("session-2026-12-24T02-01-gem-titled.jsonl"),
            concat!(
                r#"{"sessionId":"gem-titled","projectPath":"/repo/automater","kind":"main"}"#,
                "\n",
                r#"{"$set":{"summary":"Ship signed Windows Mini v0.1.25"}}"#,
                "\n",
                r#"{"id":"m1","type":"user","content":"Check release"}"#,
                "\n"
            ),
        )
        .unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let dots = scan_local_ai_sessions_with_roots(
            &dir,
            Some(&dir.join("claude-desktop")),
            now,
        );

        let c1 = dots
            .iter()
            .find(|d| d.session_id.contains("0b07fd63"))
            .expect("claude custom-title session");
        assert_eq!(
            c1.title,
            "Lite: make accent button text readable in dark themes"
        );

        let c2 = dots
            .iter()
            .find(|d| d.session_id.contains("desk-only-uuid"))
            .expect("claude desktop sidebar session");
        assert_eq!(c2.title, "Desktop Renamed Sidebar Title");

        let x1 = dots
            .iter()
            .find(|d| d.provider == "codex")
            .expect("codex session");
        assert_eq!(x1.title, "Add app referral tracking links");

        let g1 = dots
            .iter()
            .find(|d| d.provider == "gemini")
            .expect("gemini session");
        assert_eq!(g1.title, "Ship signed Windows Mini v0.1.25");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_codex_async_qa_across_background_turns_plus_antigravity_and_grok_ecosystems() {
        let win_home = std::env::temp_dir().join(format!(
            "wingsuit-boss-4eco-win-{}",
            std::process::id()
        ));
        let wsl_home = std::env::temp_dir().join(format!(
            "wingsuit-boss-4eco-wsl-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&win_home);
        let _ = fs::remove_dir_all(&wsl_home);

        // 1. Codex `request_user_input_async` with immediate `{"accepted":true}`,
        //    220 KB of background `custom_tool_call_output`, AND `event_msg/task_complete`
        //    MUST remain `AgentDotState::Waiting` until `<send_user_message_question_reply>`!
        let codex_home = win_home.join(".codex");
        let codex_day = codex_home.join("sessions").join("2026").join("12").join("24");
        fs::create_dir_all(&codex_day).unwrap();
        fs::write(
            codex_home.join("session_index.jsonl"),
            r#"{"id":"01a26842-95ba-7910-816e-a5b40719705f","thread_name":"IMPROVEMENTS - LITE APP"}"#,
        )
        .unwrap();
        let async_args = automater_json::json!({
            "questions": [{
                "title": "May I use a one-time early deployment override for the website if needed?",
                "options": [
                    "Yes, deploy the website early if needed (recommended)",
                    "Wait for normal website eligibility and finish Lite now"
                ]
            }]
        })
        .to_string();
        let big_exec_out = "x".repeat(220_000);
        let rollout_path = codex_day
            .join("rollout-2026-12-24T10-52-56-01a26842-95ba-7910-816e-a5b40719705f.jsonl");
        let mut codex_content = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            r#"{"type":"session_meta","payload":{"id":"01a26842-95ba-7910-816e-a5b40719705f","cwd":"C:\\repo\\automater","source":"desktop","thread_source":"user"}}"#,
            automater_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "request_user_input_async",
                    "call_id": "call_async_1",
                    "arguments": async_args
                }
            }),
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_async_1","output":"{\"accepted\":true}"}}"#,
            automater_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "custom_tool_call_output",
                    "call_id": "call_bg_exec",
                    "output": big_exec_out
                }
            }),
            r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Background tests finished."}}"#,
        );
        fs::write(&rollout_path, &codex_content).unwrap();

        // 2. Claude parent chat followed by a 320 KB `api-request-blob` line MUST still catch `AskUserQuestion`!
        let claude_proj = win_home.join(".claude").join("projects").join("-repo-main");
        fs::create_dir_all(&claude_proj).unwrap();
        let big_api_blob = "b".repeat(320_000);
        fs::write(
            claude_proj.join("claude-big-blob.jsonl"),
            format!(
                "{}\n{}\n",
                r#"{"type":"assistant","sessionId":"claude-big-blob","isSidechain":false,"cwd":"/repo/automater","message":{"content":[{"type":"tool_use","id":"tu-blob-1","name":"AskUserQuestion","input":{"questions":[{"header":"Theme","question":"Use Mist Blue default?","options":[{"label":"Mist Blue (Recommended)"},{"label":"Carbon Dark"}]}]}}],"stop_reason":"tool_use"}}"#,
                format!(r#"{{"type":"api-request-blob","sessionId":"claude-big-blob","blob":"{big_api_blob}"}}"#)
            ),
        )
        .unwrap();

        // 3. Antigravity in WSL home with stringified `args.questions` (`ask_question`) + subagent ignored
        let agy_parent_id = "cc1340b3-2da7-4759-95d9-396f69229796";
        let agy_sub_id = "01deb178-3876-45a5-9dcb-79fa40a9df2c";
        let agy_parent_logs = wsl_home
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join(agy_parent_id)
            .join(".system_generated")
            .join("logs");
        let agy_sub_logs = wsl_home
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join(agy_sub_id)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&agy_parent_logs).unwrap();
        fs::create_dir_all(&agy_sub_logs).unwrap();
        let stringified_qs = automater_json::json!([{
            "is_multi_select": true,
            "question": "What would you like Antigravity to implement next?",
            "options": [
                "(Recommended) Wire JEV Pre-Flight into Hosted AI Gateway",
                "Run Pass-2 UX sweep"
            ]
        }])
        .to_string();
        fs::write(
            agy_parent_logs.join("transcript.jsonl"),
            format!(
                "{}\n{}\n",
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"<USER_REQUEST>\nUpgrade Hosted AI Gateway routing\n</USER_REQUEST>"}"#,
                automater_json::json!({
                    "step_index": 1,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "tool_calls": [{
                        "name": "ask_question",
                        "args": { "questions": stringified_qs }
                    }]
                })
            ),
        )
        .unwrap();
        fs::write(
            agy_sub_logs.join("transcript.jsonl"),
            format!(
                r#"{{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"<SYSTEM_MESSAGE>\n[Message] sender={agy_parent_id} content=Subagent task\n</SYSTEM_MESSAGE>"}}"#
            ),
        )
        .unwrap();

        // 4. Grok CLI in WSL home (`<user_query>` title) + Grok Bot `last-roster` with `awaitingUserResponse`
        let grok_sess = wsl_home
            .join(".grok")
            .join("sessions")
            .join("automater-repo")
            .join("grok-main-1");
        fs::create_dir_all(&grok_sess).unwrap();
        fs::write(
            grok_sess.join("chat_history.jsonl"),
            concat!(
                r#"{"type":"user","content":"<user_query>Audit Grok streaming latency</user_query>"}"#,
                "\n",
                r#"{"type":"assistant","content":"Checking latency metrics now."}"#,
                "\n"
            ),
        )
        .unwrap();

        let grok_bot_dir = win_home
            .join("AppData")
            .join("Roaming")
            .join("Grok Bot")
            .join("sand-client-persistence");
        fs::create_dir_all(&grok_bot_dir).unwrap();
        // Base32 encode `sand.client.slice.account.user1.roster.last-roster`
        fn b32_lower(input: &[u8]) -> String {
            const ALPH: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
            let mut out = String::new();
            let mut buf = 0u32;
            let mut bits = 0u32;
            for &b in input {
                buf = (buf << 8) | u32::from(b);
                bits += 8;
                while bits >= 5 {
                    bits -= 5;
                    out.push(ALPH[((buf >> bits) & 0x1f) as usize] as char);
                }
            }
            if bits > 0 {
                out.push(ALPH[((buf << (5 - bits)) & 0x1f) as usize] as char);
            }
            out
        }
        let roster_fname = format!(
            "{}.blob",
            b32_lower(b"sand.client.slice.account.user1.roster.last-roster")
        );
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        fs::write(
            grok_bot_dir.join(roster_fname),
            automater_json::json!({
                "schemaVersion": 3,
                "value": {
                    "rows": [{
                        "id": "bot-marketing-1",
                        "name": "Marketing · Head of Marketing",
                        "updatedAt": now,
                        "lastActivityAt": now,
                        "awaitingUserResponse": {
                            "tabId": "tab-99",
                            "since": now
                        }
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();

        let dots = scan_local_ai_sessions_with_all_roots(
            &[win_home.clone(), wsl_home.clone()],
            None,
            Some(&grok_bot_dir),
            now + 5_000,
        );

        // Subagent Antigravity session filtered out
        assert!(!dots.iter().any(|d| d.session_id.contains(agy_sub_id)));

        // Codex async Q&A caught with renamed sidebar title + plain-string option + Recommended stripped!
        let codex_dot = dots
            .iter()
            .find(|d| d.provider == "codex")
            .expect("codex async qa dot");
        assert_eq!(codex_dot.title, "IMPROVEMENTS - LITE APP");
        assert_eq!(codex_dot.state, AgentDotState::Waiting);
        assert_eq!(codex_dot.prompt_kind, Some(AgentPromptKind::Question));
        let cx_qs = codex_dot.questions.as_ref().expect("codex async questions");
        assert_eq!(cx_qs[0].options[0].label, "Yes, deploy the website early if needed");
        assert!(cx_qs[0].options[0].recommended);

        // Claude Q&A survived 320 KB `api-request-blob`!
        let claude_dot = dots
            .iter()
            .find(|d| d.session_id == "claude:claude-big-blob")
            .expect("claude big blob dot");
        assert_eq!(claude_dot.state, AgentDotState::Waiting);
        assert_eq!(
            claude_dot.questions.as_ref().unwrap()[0].options[0].label,
            "Mist Blue"
        );

        // Antigravity WSL Q&A parsed stringified questions array!
        let agy_dot = dots
            .iter()
            .find(|d| d.provider == "antigravity")
            .expect("antigravity qa dot");
        assert_eq!(agy_dot.title, "Upgrade Hosted AI Gateway routing");
        assert_eq!(agy_dot.state, AgentDotState::Waiting);
        let agy_qs = agy_dot.questions.as_ref().expect("antigravity questions");
        assert!(agy_qs[0].multi_select);
        assert_eq!(
            agy_qs[0].options[0].label,
            "Wire JEV Pre-Flight into Hosted AI Gateway"
        );
        assert!(agy_qs[0].options[0].recommended);

        // Grok Bot awaitingUserResponse + Grok CLI `<user_query>` title!
        let gb_dot = dots
            .iter()
            .find(|d| d.provider == "grok-bot")
            .expect("grok-bot waiting dot");
        assert_eq!(gb_dot.title, "Marketing · Head of Marketing");
        assert_eq!(gb_dot.state, AgentDotState::Waiting);

        let g_cli_dot = dots
            .iter()
            .find(|d| d.provider == "grok")
            .expect("grok cli dot");
        assert_eq!(g_cli_dot.title, "Audit Grok streaming latency");

        // Now append Codex `<send_user_message_question_reply>` (`role: "user"`) and verify Waiting clears!
        codex_content.push_str(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<send_user_message_question_reply>\n[{\"questionItemId\":\"call_async_1\"}]"}]}}"#,
        );
        codex_content.push('\n');
        fs::write(&rollout_path, &codex_content).unwrap();

        let dots_after = scan_local_ai_sessions_with_all_roots(
            &[win_home.clone(), wsl_home.clone()],
            None,
            Some(&grok_bot_dir),
            now + 10_000,
        );
        let codex_after = dots_after
            .iter()
            .find(|d| d.provider == "codex")
            .expect("codex dot after user reply");
        assert_ne!(codex_after.state, AgentDotState::Waiting);
        assert!(codex_after.questions.is_none());

        let _ = fs::remove_dir_all(&win_home);
        let _ = fs::remove_dir_all(&wsl_home);
    }

    #[test]
    fn parses_split_preview_options_antigravity_proto_titles_and_codex_async_expiry() {
        // 1. Split-preview option preserves multi-line ASCII diagram + indentation
        let preview_payload = automater_json::json!({
            "questions": [{
                "header": "Sidebar",
                "question": "Which icons should a new person's sidebar show?",
                "multiSelect": false,
                "options": [
                    {
                        "label": "Eight icons",
                        "description": "Automate joins once it is installed.",
                        "preview": "Icons only, 51 px wide\r\n\r\n[icon]  Chat\r\n  +     Add\r\n"
                    },
                    {
                        "label": "Nine, with names",
                        "description": "The same eight plus Automate.",
                        "markdown": "Icons + names, 72 px wide\n\n[icon] Chat\n[icon] Automate"
                    }
                ]
            }]
        });
        let qs = parse_question_items(&preview_payload);
        assert_eq!(qs.len(), 1);
        assert_eq!(
            qs[0].options[0].preview.as_deref(),
            Some("Icons only, 51 px wide\n\n[icon]  Chat\n  +     Add")
        );
        assert_eq!(
            qs[0].options[1].preview.as_deref(),
            Some("Icons + names, 72 px wide\n\n[icon] Chat\n[icon] Automate")
        );

        // 2. Antigravity `agyhub_summaries_proto.pb` real title extraction + Codex 25m post-complete expiry
        let tmp_home = std::env::temp_dir().join(format!(
            "automater-boss-v0130-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let agy_conv = "5b0dd5e2-4b48-40f6-bf49-7a1088669b9b";
        let agy_dir = tmp_home.join(".gemini").join("antigravity");
        let agy_logs = agy_dir
            .join("brain")
            .join(agy_conv)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&agy_logs).unwrap();
        fs::write(
            agy_logs.join("transcript.jsonl"),
            r#"{"type":"USER_INPUT","content":"<USER_REQUEST>\ninitial prompt\n</USER_REQUEST>","source":"USER_EXPLICIT"}
{"type":"PLANNER_RESPONSE","content":"Pick one:","tool_calls":[{"id":"q1","name":"ask_question","args":{"questions":[{"question":"Which layout?","options":["(Recommended) Split preview","Single column"]}]}}]}
"#,
        )
        .unwrap();

        // Write valid protobuf map entry `\n$<36-byte-uuid>\x12<msg_len>\x0a<title_len><title>\x10\x05`
        let title_bytes = b"Forecast App Integration Plan";
        let mut inner_msg = Vec::new();
        inner_msg.push(0x0a);
        inner_msg.push(title_bytes.len() as u8);
        inner_msg.extend_from_slice(title_bytes);
        inner_msg.extend_from_slice(&[0x10, 0x05]);
        let mut proto_entry = Vec::new();
        proto_entry.extend_from_slice(b"\n$");
        proto_entry.extend_from_slice(agy_conv.as_bytes());
        proto_entry.push(0x12);
        proto_entry.push(inner_msg.len() as u8);
        proto_entry.extend_from_slice(&inner_msg);
        fs::write(agy_dir.join("agyhub_summaries_proto.pb"), proto_entry).unwrap();

        // Write Codex rollout with `request_user_input_async` followed by `task_complete`
        let call_iso = "2026-12-24T10:00:00.000Z";
        let call_ms = parse_iso8601_utc_ms(call_iso).expect("valid iso8601 ms");
        let codex_dir = tmp_home.join(".codex").join("sessions").join("2026").join("12").join("24");
        fs::create_dir_all(&codex_dir).unwrap();
        let rollout = codex_dir.join("rollout-2026-12-24T10-00-00-01a26842-95ba-7910-816e-a5b40719705f.jsonl");
        fs::write(
            &rollout,
            format!(
                concat!(
                    "{{\"timestamp\":\"{t}\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"01a26842-95ba-7910-816e-a5b40719705f\",\"cwd\":\"C:\\\\repo\"}}}}\n",
                    "{{\"timestamp\":\"{t}\",\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call\",\"name\":\"request_user_input_async\",\"call_id\":\"c1\",\"arguments\":\"{{\\\"questions\\\":[{{\\\"id\\\":\\\"q1\\\",\\\"question\\\":\\\"Ship now?\\\",\\\"options\\\":[\\\"Yes\\\",\\\"No\\\"]}}]}}\"}}}}\n",
                    "{{\"timestamp\":\"{t}\",\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"call_id\":\"c1\",\"output\":\"{{\\\"accepted\\\":true}}\"}}}}\n",
                    "{{\"timestamp\":\"{t}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":\"Finished build.\"}}}}\n"
                ),
                t = call_iso
            ),
        )
        .unwrap();

        let now_mtime = file_mtime_ms(&rollout).unwrap();
        // Within 10 minutes of `call_ms` -> still Waiting!
        let dots_live = scan_local_ai_sessions_with_all_roots(
            std::slice::from_ref(&tmp_home),
            None,
            None,
            call_ms + 10 * 60 * 1_000,
        );
        let agy_dot = dots_live
            .iter()
            .find(|d| d.provider == "antigravity")
            .expect("agy dot");
        assert_eq!(agy_dot.title, "Forecast App Integration Plan");
        assert_eq!(agy_dot.state, AgentDotState::Waiting);

        // If `now_ms` is >30 minutes after `call_ms` (and file mtime is within 24h), stale post-complete async Q&A expires!
        let check_expired_now = now_mtime.max(call_ms + 35 * 60 * 1_000);
        if check_expired_now.saturating_sub(call_ms) > 25 * 60 * 1_000
            && check_expired_now.saturating_sub(now_mtime) <= ACTIVE_WINDOW_MS
        {
            let dots_expired = scan_local_ai_sessions_with_all_roots(
                std::slice::from_ref(&tmp_home),
                None,
                None,
                check_expired_now,
            );
            let cx = dots_expired
                .iter()
                .find(|d| d.provider == "codex")
                .expect("codex dot after expiry");
            assert_eq!(cx.state, AgentDotState::Done);
            assert!(cx.questions.is_none());
        }

        let _ = fs::remove_dir_all(&tmp_home);
    }

    #[test]
    fn the_newest_sub_agent_links_are_known() {
        let dir = std::env::temp_dir().join(format!("wingsuit-boss-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ledger = agent_team_ledger(&dir);
        fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        let link = |n: usize| format!("{{\"parentSessionId\":\"p\",\"childSessionId\":\"codex:child-{n}\"}}\n");
        let links: String = (0..6_000).map(link).collect();
        assert!(links.len() as u64 > MAX_LEDGER_BYTES);
        fs::write(&ledger, links).unwrap();

        let ids = load_agent_team_child_ids(&dir);
        assert!(ids.contains("child-5999") && ids.contains("codex:child-5999"));
        assert!(!ids.contains("child-0"), "only the end is read");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_finished_turn_is_done_at_every_look() {
        let dir = std::env::temp_dir().join(format!("wingsuit-boss-done-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project = dir.join(".claude").join("projects").join("-repo-demo");
        let sessions = dir.join(".codex").join("sessions").join("2026").join("12").join("27");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&sessions).unwrap();
        let claude = |id: &str, stop_reason: &str| {
            let line = automater_json::json!({
                "type": "assistant", "sessionId": id, "cwd": "/repo/demo",
                "message": { "content": [{ "type": "text", "text": "Tests pass" }], "stop_reason": stop_reason }
            });
            fs::write(project.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
        };
        claude("claude-finished", "end_turn");
        claude("claude-at-limit", "stop_sequence");
        claude("claude-busy", "tool_use");
        let codex = |id: &str, marks: &[&str]| {
            let mut lines = format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"/repo/demo\"}}}}\n");
            for mark in marks {
                lines += &format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"{mark}\"}}}}\n");
            }
            fs::write(sessions.join(format!("{id}.jsonl")), lines).unwrap();
        };
        codex("codex-finished", &["task_started", "user_message", "task_complete"]);
        codex("codex-busy", &["task_started", "user_message", "task_complete", "task_started"]);

        let start_ms = file_mtime_ms(&sessions.join("codex-busy.jsonl")).unwrap();
        let working = |after_ms: u64| {
            let dots = scan_local_ai_sessions_in(&dir, start_ms + after_ms);
            assert_eq!(dots.len(), 5);
            assert!(dots.iter().all(|dot| !dot.state.needs_attention()));
            let mut ids: Vec<String> = dots
                .into_iter()
                .filter(|dot| dot.state == AgentDotState::Working)
                .map(|dot| dot.session_id)
                .collect();
            ids.sort();
            ids.join(" ")
        };
        for after_ms in [0, 2_000, 60_000] {
            assert_eq!(working(after_ms), "claude:claude-busy codex:codex-busy", "after {after_ms} ms");
        }
        assert_eq!(working(WORKING_RECENCY_MS + 1_000), "", "quiet for too long");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_poll_shows_new_questions_at_once_and_reads_only_running_linux_systems() {
        let dir = std::env::temp_dir().join(format!("wingsuit-boss-poll-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (home, busy, quiet) = (dir.join("windows"), dir.join("busy"), dir.join("quiet"));
        let chat = |home: &Path, id: &str, tool: &str| {
            let project = home.join(".claude").join("projects").join("-repo-demo");
            fs::create_dir_all(&project).unwrap();
            let line = automater_json::json!({
                "type": "assistant", "sessionId": id, "cwd": "/repo/demo", "message": {
                    "content": [{ "type": "tool_use", "id": "t", "name": tool, "input": { "question": "Go on?" } }],
                    "stop_reason": "tool_use"
                }
            });
            let path = project.join(format!("{id}.jsonl"));
            fs::write(&path, format!("{line}\n")).unwrap();
            path
        };
        for (home, id) in [(&home, "local"), (&busy, "busy")] {
            chat(home, id, "Bash");
        }
        let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        fs::File::options().append(true).open(chat(&quiet, "quiet", "Bash")).unwrap().set_modified(two_hours_ago).unwrap();

        let start_ms = file_mtime_ms(&chat(&home, "local", "Bash")).unwrap();
        let mut poll = SessionPoll::default();
        // The chats that wait `after_ms` later, and whether it asked which Linux systems run.
        let mut look = |after_ms: u64, running: Option<&[&PathBuf]>, force: bool| {
            let mut asked = false;
            let linux_homes = || {
                asked = true;
                running.map(|homes| homes.iter().map(|home| PathBuf::clone(home)).collect())
            };
            let mut waiting: Vec<String> = poll
                .look(&home, None, None, linux_homes, start_ms + after_ms, force)
                .into_iter()
                .filter(|dot| dot.state == AgentDotState::Waiting)
                .map(|dot| dot.session_id.trim_start_matches("claude:").to_owned())
                .collect();
            waiting.sort();
            (waiting.join(" "), asked)
        };
        let both: Option<&[&PathBuf]> = Some(&[&busy, &quiet]);
        assert_eq!(look(0, both, false), ("".into(), true));

        for (home, id) in [(&home, "local"), (&busy, "busy"), (&quiet, "quiet")] {
            chat(home, id, "AskUserQuestion");
        }
        assert_eq!(look(2_000, both, false), ("local".into(), false), "local chats at every look");
        assert_eq!(look(4_000, both, false), ("busy local".into(), true), "Linux when due, each at its own pace");
        assert_eq!(look(30_000, both, false), ("busy local quiet".into(), true));
        assert_eq!(look(60_000, None, false), ("busy local quiet".into(), true), "no answer in time changes nothing");
        assert_eq!(look(90_000, Some(&[&busy]), false), ("busy local".into(), true), "one system stopped");
        assert_eq!(look(91_000, Some(&[]), true), ("local".into(), true), "a person asked");
        assert_eq!(look(119_000, both, false), ("local".into(), false));
        assert_eq!(look(121_000, both, false), ("busy local quiet".into(), true), "they run again");
        assert_eq!(look(240_000, None, false), ("busy local quiet".into(), true));
        assert_eq!(look(271_000, None, false), ("local".into(), true), "no answer for too long");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_truncated_ask_question_resolves_from_full_transcript_and_ignores_subagent_bursts() {
        let dir = std::env::temp_dir().join(format!("wingsuit-boss-agy-codex-qa-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // 1. Create 22 newer Antigravity subagents + 1 older 7-day-old parent conversation with truncated `ask_question`.
        let brain = dir.join(".gemini").join("antigravity").join("brain");
        for idx in 0..22u32 {
            let sub_id = format!("00000000-0000-4000-8000-{idx:012x}");
            let logs = brain.join(&sub_id).join(".system_generated").join("logs");
            fs::create_dir_all(&logs).unwrap();
            let sub_line = automater_json::json!({
                "step_index": 0,
                "source": "SYSTEM",
                "type": "USER_INPUT",
                "content": format!("You are a specialized subagent #{idx}. Conversation ID: 99999999-9999-4999-8999-999999999999")
            });
            fs::write(logs.join("transcript.jsonl"), format!("{sub_line}\n")).unwrap();
        }

        let parent_id = "5b0dd5e2-4b48-40f6-bf49-7a1088669b9b";
        let parent_conv_dir = brain.join(parent_id);
        let parent_logs = parent_conv_dir.join(".system_generated").join("logs");
        fs::create_dir_all(&parent_logs).unwrap();
        let compact_head = automater_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>Antigravity multi-question telemetry review</USER_REQUEST>"
        });
        let compact_truncated = automater_json::json!({
            "step_index": 171,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "truncated_fields": ["tool_calls"],
            "tool_calls": [{
                "name": "ask_question",
                "args": {
                    "questions": "[{\"is_multi_select\":false,\"options\":[\"(Recommended) Ship full telemetry\",\"Keep draft\"..."
                }
            }]
        });
        let full_untruncated = automater_json::json!({
            "step_index": 171,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "tool_calls": [{
                "name": "ask_question",
                "args": {
                    "questions": [
                        {
                            "is_multi_select": false,
                            "question": "How should the Telemetry page handle internal/test-only surfaces?",
                            "options": [
                                "(Recommended) Remove Internal testing card and show standard empty states",
                                "Keep internal-install fallback panels"
                            ]
                        },
                        {
                            "is_multi_select": true,
                            "question": "Which mobile surfaces should join Today?",
                            "options": ["Numbers", "Live activity"]
                        }
                    ]
                }
            }]
        });
        let tp = parent_logs.join("transcript.jsonl");
        fs::write(&tp, format!("{compact_head}\n{compact_truncated}\n")).unwrap();
        fs::write(parent_logs.join("transcript_full.jsonl"), format!("{compact_head}\n{full_untruncated}\n")).unwrap();
        // Simulate a 7-day-old parent conversation folder whose nested `transcript.jsonl` just updated.
        let seven_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 86_400);
        let _ = fs::File::open(&parent_conv_dir).and_then(|f| f.set_modified(seven_days_ago));

        // 2. Create 26 newer Codex approval-judge sub-threads (`parent_thread_id`) + 1 parent Codex thread in a 10-day-old day folder.
        let codex_today = dir.join(".codex").join("sessions").join("2026").join("12").join("31");
        let codex_old_day = dir.join(".codex").join("sessions").join("2026").join("12").join("21");
        fs::create_dir_all(&codex_today).unwrap();
        fs::create_dir_all(&codex_old_day).unwrap();
        let parent_codex_tid = "01a2ca1b-ee57-7881-8df7-4befb5d6d6b1";
        let parent_codex_fp = codex_old_day.join(format!("rollout-2026-12-21T09-52-34-{parent_codex_tid}.jsonl"));
        let codex_lines = [
            automater_json::json!({
                "type": "session_meta",
                "payload": { "id": parent_codex_tid, "cwd": "/repo/automater" }
            }),
            automater_json::json!({
                "type": "event_msg",
                "payload": { "type": "user_message", "message": "Deploy marketing release with video" }
            }),
            automater_json::json!({
                "timestamp": "2026-12-31T05:15:56.012Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "request_user_input_async",
                    "call_id": "call_mkt_1",
                    "arguments": "{\"questions\":[{\"id\":\"mkt\",\"header\":\"Cadence\",\"question\":\"Approve a one-time marketing cadence override?\",\"options\":[{\"label\":\"Approve now (Recommended)\",\"description\":\"Deploy immediately\"},{\"label\":\"Hold\",\"description\":\"Wait for 5 commits\"}]}]}"
                }
            }),
            automater_json::json!({
                "timestamp": "2026-12-31T05:15:56.040Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": "call_mkt_1",
                    "output": "{\"accepted\":true}"
                }
            }),
            automater_json::json!({
                "timestamp": "2026-12-31T05:16:10.000Z",
                "type": "event_msg",
                "payload": { "type": "task_complete", "last_agent_message": "Waiting for release approval." }
            }),
        ];
        fs::write(
            &parent_codex_fp,
            codex_lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        let ten_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86_400);
        let _ = fs::File::open(&codex_old_day).and_then(|f| f.set_modified(ten_days_ago));

        for idx in 0..26u32 {
            let judge_tid = format!("01a2ca92-00b7-7a60-86cf-{idx:012x}");
            let judge_fp = codex_today.join(format!("rollout-2026-12-31T01-33-45-{judge_tid}.jsonl"));
            let judge_meta = automater_json::json!({
                "type": "session_meta",
                "payload": {
                    "id": judge_tid,
                    "session_id": parent_codex_tid,
                    "parent_thread_id": parent_codex_tid,
                    "cwd": "/repo/automater"
                }
            });
            fs::write(&judge_fp, format!("{judge_meta}\n")).unwrap();
        }

        // Scan 90 minutes after `request_user_input_async`: must still be Waiting (not expired at 25m!).
        let now_ms = parse_iso8601_utc_ms("2026-12-31T06:45:56.012Z")
            .unwrap()
            .max(file_mtime_ms(&tp).unwrap() + 5_000);
        let dots = scan_local_ai_sessions_in(&dir, now_ms);

        let agy_dot = dots
            .iter()
            .find(|d| d.provider == "antigravity")
            .expect("parent Antigravity Q&A session must not be starved by subagents");
        assert_eq!(agy_dot.state, AgentDotState::Waiting);
        assert_eq!(agy_dot.prompt_kind, Some(AgentPromptKind::Question));
        let agy_qs = agy_dot.questions.as_ref().expect("full questions resolved from transcript_full.jsonl");
        assert_eq!(agy_qs.len(), 2);
        assert_eq!(agy_qs[0].options[0].label, "Remove Internal testing card and show standard empty states");
        assert!(agy_qs[0].options[0].recommended);
        assert!(agy_qs[1].multi_select);

        // The Codex lines carry fixed dates, so scan them 90 minutes later, not at today's clock.
        let codex_now = parse_iso8601_utc_ms("2026-12-31T06:45:56.012Z").unwrap();
        let written = std::time::UNIX_EPOCH + std::time::Duration::from_millis(codex_now as u64 - 5_000);
        fs::File::options().write(true).open(&parent_codex_fp).unwrap().set_modified(written).unwrap();
        let dots = scan_local_ai_sessions_in(&dir, codex_now);
        let codex_dots: Vec<&AgentSessionDot> = dots.iter().filter(|d| d.provider == "codex").collect();
        assert_eq!(codex_dots.len(), 1, "all 26 parent_thread_id judge threads must be excluded");
        assert_eq!(codex_dots[0].state, AgentDotState::Waiting);
        assert_eq!(codex_dots[0].prompt_kind, Some(AgentPromptKind::Question));
        let codex_qs = codex_dots[0].questions.as_ref().expect("Codex async Q&A parsed");
        assert_eq!(codex_qs.len(), 1);
        assert_eq!(codex_qs[0].question, "Approve a one-time marketing cadence override?");

        let _ = fs::remove_dir_all(&dir);
    }
}
