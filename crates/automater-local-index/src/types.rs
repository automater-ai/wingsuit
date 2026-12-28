// SPDX-License-Identifier: MIT
//! Public domain types, provider identifiers, and search/read contracts for
//! `automater-local-index`.

use automater_json::{JsonDeserialize, JsonSerialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Default number of hits returned by `search`.
pub const DEFAULT_LIMIT: usize = 8;
/// Hard ceiling on hits returned by a single `search` call.
pub const MAX_LIMIT: usize = 30;
/// Default token budget for `get` responses (~3 chars per token).
pub const DEFAULT_MAX_TOKENS: usize = 6_000;
/// Hard ceiling on token budget for `get` responses.
pub const MAX_TOKENS: usize = 20_000;
/// Character-to-token budget ratio matching the recall wire contract.
pub const CHARS_PER_TOKEN: usize = 3;
/// Maximum file size (bytes) read for a single source transcript.
pub const MAX_SOURCE_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// Default stale threshold (ms) before on-demand search refreshes the index.
pub const DEFAULT_STALE_AFTER_MS: u64 = 60_000;
/// Default refresh time budget (ms) for on-demand search.
pub const DEFAULT_REFRESH_BUDGET_MS: u64 = 1_500;
/// Maximum title length (characters).
pub const MAX_TITLE_CHARS: usize = 80;
/// Maximum first-ask preview length (characters).
pub const MAX_ASK_CHARS: usize = 160;
/// Maximum single query length (characters).
pub const MAX_QUERY_CHARS: usize = 512;
/// Maximum query terms parsed from one search string.
pub const MAX_QUERY_TERMS: usize = 12;

/// The five core local providers supported by `automater-local-index`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, JsonSerialize, JsonDeserialize)]
pub enum ProviderId {
    #[json(rename = "claude-code")]
    Claude,
    #[json(rename = "codex")]
    Codex,
    #[json(rename = "gemini")]
    Gemini,
    #[json(rename = "grok")]
    Grok,
    #[json(rename = "grok-bot")]
    GrokBot,
}

impl ProviderId {
    pub const ALL: [ProviderId; 5] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Grok,
        Self::GrokBot,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Grok => "grok",
            Self::GrokBot => "grok-bot",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini CLI",
            Self::Grok => "Grok CLI",
            Self::GrokBot => "Grok Bot",
        }
    }

    /// Parses canonical provider ids plus friendly aliases (`claude`, `openai`,
    /// `gemini-cli`, `grok-cli`, `grok_bot`, `grokbot`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Some(Self::Claude),
            "codex" | "openai" | "openai-codex" => Some(Self::Codex),
            "gemini" | "gemini-cli" | "gemini_cli" => Some(Self::Gemini),
            "grok" | "grok-cli" | "grok_cli" => Some(Self::Grok),
            "grok-bot" | "grok_bot" | "grokbot" => Some(Self::GrokBot),
            _ => None,
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            _ => None,
        }
    }
}

/// Optional user configuration loaded from `config.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase", default)]
pub struct IndexConfig {
    /// Restrict indexing to these providers when present and non-empty.
    pub providers: Option<Vec<ProviderId>>,
    /// Project basenames or path fragments excluded from indexing and search.
    pub exclude_projects: Vec<String>,
    /// Extra provider root directories keyed by provider string.
    pub extra_roots: BTreeMap<String, Vec<String>>,
}

impl IndexConfig {
    pub fn allows_provider(&self, provider: ProviderId) -> bool {
        match &self.providers {
            Some(list) if !list.is_empty() => list.contains(&provider),
            _ => true,
        }
    }

    pub fn is_project_excluded(&self, project: Option<&str>, project_raw: Option<&str>) -> bool {
        if self.exclude_projects.is_empty() {
            return false;
        }
        for needle in &self.exclude_projects {
            let needle = needle.trim();
            if needle.is_empty() {
                continue;
            }
            let lower = needle.to_ascii_lowercase();
            if project.is_some_and(|p| p.to_ascii_lowercase() == lower) {
                return true;
            }
            if project_raw.is_some_and(|p| {
                let norm = p.replace('\\', "/").to_ascii_lowercase();
                norm == lower || norm.ends_with(&format!("/{lower}"))
            }) {
                return true;
            }
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFile {
    pub provider: ProviderId,
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct IndexedMessage {
    pub ordinal: u32,
    pub role: Role,
    pub text: String,
    pub at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ParsedSession {
    pub id: String,
    pub provider: ProviderId,
    pub project: Option<String>,
    pub project_raw: Option<String>,
    pub title: String,
    pub ask: String,
    pub started_at: Option<String>,
    pub last_at: Option<String>,
    pub is_subagent: bool,
    pub messages: Vec<IndexedMessage>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub enum RelaxationStage {
    #[default]
    None,
    Identifiers,
    Or,
}

impl RelaxationStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Identifiers => "identifiers",
            Self::Or => "or",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchArgs {
    pub query: Option<String>,
    pub project: Option<String>,
    pub providers: Vec<ProviderId>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
    /// When false, search reads the existing SQLite index without triggering
    /// an inline refresh (used by background-indexed UI callers like Mini).
    pub auto_refresh: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SearchEvidence {
    pub ordinal: u32,
    pub match_text: String,
    pub reply: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SearchHit {
    pub session_id: String,
    pub provider: ProviderId,
    pub provider_label: String,
    pub project: Option<String>,
    pub project_raw: Option<String>,
    pub title: String,
    pub last_at: Option<String>,
    pub turns: u32,
    pub is_subagent: bool,
    pub ask: String,
    pub evidence: Option<SearchEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub returned_hits: usize,
    pub considered_hits: usize,
    pub relaxed: RelaxationStage,
    pub truncated: bool,
    pub next_cursor: Option<usize>,
    pub incomplete: Vec<String>,
    pub discovery_incomplete: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "lowercase")]
pub enum GetLevel {
    #[default]
    Excerpt,
    Full,
}

impl GetLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "excerpt" => Some(Self::Excerpt),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GetArgs {
    pub session_id: String,
    pub level: GetLevel,
    pub around: Option<u32>,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub cursor: Option<u32>,
    pub max_tokens: Option<usize>,
}

impl GetArgs {
    pub fn excerpt(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            level: GetLevel::Excerpt,
            around: None,
            before: None,
            after: None,
            cursor: None,
            max_tokens: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct GetResult {
    pub session_id: String,
    pub provider: ProviderId,
    pub provider_label: String,
    pub project: Option<String>,
    pub project_raw: Option<String>,
    pub title: String,
    pub started_at: Option<String>,
    pub last_at: Option<String>,
    pub turns: u32,
    pub is_subagent: bool,
    pub level: GetLevel,
    pub messages: Vec<IndexedMessage>,
    pub first_ordinal: u32,
    pub last_ordinal: u32,
    pub truncated_before: bool,
    pub truncated_after: bool,
    pub next_cursor: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct RefreshReport {
    pub indexed: usize,
    pub skipped: usize,
    pub removed: usize,
    pub incomplete: Vec<String>,
    pub discovery_incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct IndexStatus {
    pub index_path: String,
    pub config_path: Option<String>,
    pub sessions: u64,
    pub messages: u64,
    pub by_provider: BTreeMap<String, u64>,
    pub last_refreshed_at: Option<String>,
    pub incomplete_count: usize,
    pub discovery_incomplete: bool,
}

#[derive(Debug)]
pub enum IndexError {
    InvalidRequest(String),
    SessionNotFound(String),
    Sqlite { code: i32, message: String },
    Io(std::io::Error),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid_request: {msg}"),
            Self::SessionNotFound(msg) => write!(f, "session_not_found: {msg}"),
            Self::Sqlite { code, message } => write!(f, "sqlite error ({code}): {message}"),
            Self::Io(err) => write!(f, "io error: {err}"),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for IndexError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl IndexError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::SessionNotFound(_) => "session_not_found",
            Self::Sqlite { .. } | Self::Io(_) => "internal_error",
        }
    }
}

pub type Result<T> = std::result::Result<T, IndexError>;
