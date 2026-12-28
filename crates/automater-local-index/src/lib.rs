// SPDX-License-Identifier: MIT
//! `automater-local-index`: standalone, zero-network, read-only local AI
//! session indexer and FTS5 search engine for the Core 5 providers:
//! Claude Code, OpenAI Codex, Gemini CLI, Grok CLI, and Grok Bot.

pub mod discover;
pub mod mask;
pub mod paths;
pub mod providers;
pub mod query;
mod sqlite;
pub mod store;
pub mod types;

pub use mask::mask_secrets;
pub use paths::{default_config_path, default_index_path, load_config, IndexEnv};
pub use store::{LocalIndex, MetaReadSnapshot};
pub use types::{
    GetArgs, GetLevel, GetResult, IndexConfig, IndexError, IndexStatus, IndexedMessage,
    ParsedSession, ProviderId, RefreshReport, RelaxationStage, Result, Role, SearchArgs,
    SearchEvidence, SearchHit, SearchResult, SourceFile, CHARS_PER_TOKEN, DEFAULT_LIMIT,
    DEFAULT_MAX_TOKENS, DEFAULT_REFRESH_BUDGET_MS, DEFAULT_STALE_AFTER_MS, MAX_LIMIT, MAX_TOKENS,
};
