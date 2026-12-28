// SPDX-License-Identifier: MPL-2.0
//! Local Core-5 chat transcript indexing, conversation viewing, and unified
//! `Ctrl+K` "Search Everything" (chats + dictation takes + agent speech +
//! quick actions) backed by `automater-local-index`.

use crate::{activity::AgentLine, state::Take};
use automater_local_index::{
    load_config, GetArgs, GetLevel, GetResult, IndexEnv, IndexStatus, LocalIndex, ProviderId,
    SearchArgs, SearchHit, SearchResult, DEFAULT_LIMIT, MAX_LIMIT,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

/// Minimum interval between automatic background chat index refreshes.
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(120);
/// Budget for automatic background refreshes (keeps disk I/O brief).
const BACKGROUND_REFRESH_BUDGET_MS: u64 = 1_200;
/// Budget for explicit user-triggered refreshes.
const EXPLICIT_REFRESH_BUDGET_MS: u64 = 5_000;

/// Lightweight chat-index status carried inside `MiniState.chats` (no
/// transcript bodies are ever broadcast on `mini://state`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatsSummary {
    pub ready: bool,
    pub indexing: bool,
    pub total_sessions: u64,
    pub by_provider: BTreeMap<String, u64>,
    pub last_refreshed_at: Option<String>,
    pub incomplete_count: usize,
}

impl ChatsSummary {
    fn from_status(status: &IndexStatus, indexing: bool) -> Self {
        Self {
            ready: true,
            indexing,
            total_sessions: status.sessions,
            by_provider: status.by_provider.clone(),
            last_refreshed_at: status.last_refreshed_at.clone(),
            incomplete_count: status.incomplete_count,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchScope {
    #[default]
    All,
    Chats,
    Takes,
    Agents,
    Actions,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteAction {
    pub id: String,
    pub label: String,
    pub hint: String,
    pub keywords: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedSearchResult {
    pub query: String,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub chats: Vec<SearchHit>,
    pub takes: Vec<Take>,
    pub agents: Vec<AgentLine>,
    pub actions: Vec<PaletteAction>,
    pub indexing: bool,
}

fn builtin_actions() -> Vec<PaletteAction> {
    vec![
        PaletteAction {
            id: "start-dictation".into(),
            label: "Start dictation".into(),
            hint: "Record voice in Mini".into(),
            keywords: "mic record speak voice dictate".into(),
        },
        PaletteAction {
            id: "tab-chats".into(),
            label: "Open Chats".into(),
            hint: "Browse Claude, Codex, Gemini, Grok & Grok Bot sessions".into(),
            keywords: "conversations transcripts history recall claude codex gemini grok".into(),
        },
        PaletteAction {
            id: "refresh-chats".into(),
            label: "Refresh chat index".into(),
            hint: "Scan local folders for new sessions".into(),
            keywords: "sync reindex scan recall chats".into(),
        },
        PaletteAction {
            id: "note-open".into(),
            label: "Open Notepad".into(),
            hint: "Quick local scratchpad".into(),
            keywords: "note scratchpad write draft".into(),
        },
        PaletteAction {
            id: "dictionary-open".into(),
            label: "Open Dictionary".into(),
            hint: "Manage custom dictation spellings".into(),
            keywords: "words spelling replacements vocabulary".into(),
        },
        PaletteAction {
            id: "tab-history".into(),
            label: "Open Activity".into(),
            hint: "Recent dictations and agent speech".into(),
            keywords: "history takes activity spoken".into(),
        },
        PaletteAction {
            id: "tab-agents".into(),
            label: "Open Agents".into(),
            hint: "Talk-back voice and Claude Code hooks".into(),
            keywords: "tts voice kokoro hooks talk back".into(),
        },
        PaletteAction {
            id: "settings-usage".into(),
            label: "Plan usage rings".into(),
            hint: "Configure footer usage providers (up to 6)".into(),
            keywords: "usage limits rings quota claude codex".into(),
        },
        PaletteAction {
            id: "tab-settings".into(),
            label: "Open Settings".into(),
            hint: "Hotkey, microphone, models, appearance".into(),
            keywords: "preferences config hotkey mic models".into(),
        },
    ]
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open_for_env(env: IndexEnv) -> Result<LocalIndex, String> {
    let index_path = env
        .default_index_path()
        .map_err(|e| format!("chats_unavailable: {e}"))?;
    let config_path = env
        .default_config_path()
        .map_err(|e| format!("chats_unavailable: {e}"))?;
    let config = load_config(&config_path);
    LocalIndex::open_with(&index_path, Some(&config_path), env, config)
        .map_err(|e| format!("chats_unavailable: {e}"))
}

/// Manages Mini's connection to the shared Recall SQLite WAL index without
/// blocking UI snapshots or interfering with active dictation.
pub struct ChatsStore {
    env: IndexEnv,
    /// Serializes writes/refresh operations; queries also open cleanly over WAL.
    write_lock: Mutex<()>,
    indexing: AtomicBool,
    summary: Mutex<ChatsSummary>,
    last_attempt: Mutex<Option<Instant>>,
}

impl ChatsStore {
    /// Isolated store for tests: points both home and index dir under `root`
    /// so tests never touch the real user's home or `~/.automater-recall`.
    pub fn for_test_dir(root: &Path) -> Self {
        let mut env = IndexEnv::for_test_home(root);
        env.set_var(
            automater_local_index::paths::RECALL_DIR_ENV,
            root.join("recall-index").to_string_lossy().into_owned(),
        );
        Self::with_env(env)
    }

    /// Real host store: uses `~/.automater-recall/index.db` (or
    /// `%LOCALAPPDATA%\automater-recall\index.db` on Windows), shared with the
    /// standalone `automater-recall` MCP server over SQLite WAL.
    pub fn for_process() -> Self {
        Self::with_env(IndexEnv::from_process())
    }

    pub fn with_env(env: IndexEnv) -> Self {
        Self {
            env,
            write_lock: Mutex::new(()),
            indexing: AtomicBool::new(false),
            summary: Mutex::new(ChatsSummary::default()),
            last_attempt: Mutex::new(None),
        }
    }

    pub fn summary(&self) -> ChatsSummary {
        let mut s = lock(&self.summary).clone();
        s.indexing = self.indexing.load(Ordering::Relaxed);
        s
    }

    /// Read existing counts from SQLite without scanning the filesystem.
    pub fn load_cached_summary(&self) -> bool {
        let Ok(index) = open_for_env(self.env.clone()) else {
            return false;
        };
        let Ok(status) = index.status() else {
            return false;
        };
        let next = ChatsSummary::from_status(&status, self.indexing.load(Ordering::Relaxed));
        let mut slot = lock(&self.summary);
        if *slot != next {
            *slot = next;
            true
        } else {
            false
        }
    }

    /// Incrementally refresh the shared index when due (or when forced).
    /// Returns `true` when `ChatsSummary` changed.
    pub fn refresh(&self, force: bool) -> Result<bool, String> {
        if !force {
            let last = lock(&self.last_attempt);
            if last.is_some_and(|t| t.elapsed() < AUTO_REFRESH_INTERVAL) {
                return Ok(false);
            }
        }
        let _guard = lock(&self.write_lock);
        if !force {
            let last = lock(&self.last_attempt);
            if last.is_some_and(|t| t.elapsed() < AUTO_REFRESH_INTERVAL) {
                return Ok(false);
            }
        }
        self.indexing.store(true, Ordering::SeqCst);
        let outcome = (|| -> Result<ChatsSummary, String> {
            let mut index = open_for_env(self.env.clone())?;
            let budget = if force {
                EXPLICIT_REFRESH_BUDGET_MS
            } else {
                BACKGROUND_REFRESH_BUDGET_MS
            };
            let _ = index
                .refresh(Some(budget))
                .map_err(|e| format!("chats_refresh_failed: {e}"))?;
            let status = index
                .status()
                .map_err(|e| format!("chats_status_failed: {e}"))?;
            Ok(ChatsSummary::from_status(&status, false))
        })();
        self.indexing.store(false, Ordering::SeqCst);
        *lock(&self.last_attempt) = Some(Instant::now());

        let next = outcome?;
        let mut slot = lock(&self.summary);
        let changed = *slot != next;
        *slot = next;
        Ok(changed)
    }

    pub fn list_sessions(
        &self,
        query: Option<String>,
        provider: Option<String>,
        project: Option<String>,
        limit: Option<usize>,
        cursor: Option<usize>,
    ) -> Result<SearchResult, String> {
        let providers = match provider.as_deref().map(str::trim) {
            None | Some("") | Some("all") | Some("*") => Vec::new(),
            Some(raw) => match ProviderId::parse(raw) {
                Some(p) => vec![p],
                None => return Err(format!("invalid_provider: {raw}")),
            },
        };
        let mut index = open_for_env(self.env.clone())?;
        let res = index
            .search(&SearchArgs {
                query: query.filter(|q| !q.trim().is_empty()),
                project: project.filter(|p| !p.trim().is_empty()),
                providers,
                from: None,
                to: None,
                limit: Some(limit.unwrap_or(20).clamp(1, MAX_LIMIT)),
                cursor,
                auto_refresh: false,
            })
            .map_err(|e| format!("chats_search_failed: {e}"))?;
        Ok(res)
    }

    pub fn get_session(
        &self,
        session_id: String,
        level: Option<String>,
        around: Option<u32>,
        cursor: Option<u32>,
        max_tokens: Option<usize>,
    ) -> Result<GetResult, String> {
        let parsed_level = match level.as_deref() {
            Some("excerpt") => GetLevel::Excerpt,
            _ => GetLevel::Full,
        };
        let index = open_for_env(self.env.clone())?;
        index
            .get(&GetArgs {
                session_id,
                level: parsed_level,
                around,
                before: None,
                after: None,
                cursor,
                max_tokens,
            })
            .map_err(|e| match e {
                automater_local_index::IndexError::SessionNotFound(_) => {
                    "chat_session_missing".to_string()
                }
                other => format!("chats_read_failed: {other}"),
            })
    }

    pub fn session_folder(&self, session_id: &str) -> Result<PathBuf, String> {
        let detail = self.get_session(session_id.to_string(), Some("excerpt".into()), Some(0), None, Some(200))?;
        let Some(raw) = detail.project_raw.filter(|p| !p.trim().is_empty()) else {
            return Err("chat_folder_unavailable".to_string());
        };
        let path = PathBuf::from(raw);
        if !path.is_dir() {
            return Err("chat_folder_unavailable".to_string());
        }
        Ok(path)
    }

    /// Unified `Ctrl+K` Search Everything across Core-5 chats, dictation takes,
    /// spoken agent lines, and Mini quick actions.
    pub fn search_everything(
        &self,
        query: String,
        scope: SearchScope,
        limit: Option<usize>,
        takes: Vec<Take>,
        agents: Vec<AgentLine>,
    ) -> Result<UnifiedSearchResult, String> {
        let trimmed = query.trim().to_string();
        let per_group = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, 20);
        let terms: Vec<String> = trimmed
            .to_ascii_lowercase()
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect();

        let chats = if matches!(scope, SearchScope::All | SearchScope::Chats) {
            let chat_limit = if scope == SearchScope::Chats {
                per_group
            } else {
                per_group.min(6)
            };
            match self.list_sessions(
                (!trimmed.is_empty()).then(|| trimmed.clone()),
                None,
                None,
                Some(chat_limit),
                None,
            ) {
                Ok(res) => res.hits,
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };

        let matched_takes = if matches!(scope, SearchScope::All | SearchScope::Takes) {
            let take_limit = if scope == SearchScope::Takes {
                per_group
            } else {
                per_group.min(5)
            };
            filter_by_terms(takes, &terms, |t| t.text.as_str(), take_limit)
        } else {
            Vec::new()
        };

        let matched_agents = if matches!(scope, SearchScope::All | SearchScope::Agents) {
            let agent_limit = if scope == SearchScope::Agents {
                per_group
            } else {
                per_group.min(5)
            };
            filter_by_terms(agents, &terms, |a| a.text.as_str(), agent_limit)
        } else {
            Vec::new()
        };

        let matched_actions = if matches!(scope, SearchScope::All | SearchScope::Actions) {
            let action_limit = if scope == SearchScope::Actions {
                per_group
            } else {
                per_group.min(5)
            };
            builtin_actions()
                .into_iter()
                .filter(|action| {
                    if terms.is_empty() {
                        return true;
                    }
                    let hay = format!(
                        "{} {} {}",
                        action.label.to_ascii_lowercase(),
                        action.hint.to_ascii_lowercase(),
                        action.keywords
                    );
                    terms.iter().all(|term| hay.contains(term))
                })
                .take(action_limit)
                .collect()
        } else {
            Vec::new()
        };

        Ok(UnifiedSearchResult {
            query: trimmed,
            chats,
            takes: matched_takes,
            agents: matched_agents,
            actions: matched_actions,
            indexing: self.indexing.load(Ordering::Relaxed),
        })
    }
}

fn filter_by_terms<T>(
    items: Vec<T>,
    terms: &[String],
    text_of: impl Fn(&T) -> &str,
    limit: usize,
) -> Vec<T> {
    if terms.is_empty() {
        return items.into_iter().take(limit).collect();
    }
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for item in items {
        let lower = text_of(&item).to_ascii_lowercase();
        let matched = terms.iter().filter(|term| lower.contains(term.as_str())).count();
        if matched == terms.len() {
            exact.push(item);
        } else if matched > 0 {
            partial.push((matched, item));
        }
    }
    if exact.len() >= limit {
        exact.truncate(limit);
        return exact;
    }
    partial.sort_by(|a, b| b.0.cmp(&a.0));
    exact.extend(partial.into_iter().map(|(_, item)| item));
    exact.truncate(limit);
    exact
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_root(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "automater-mini-chats-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fixture(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn chats_store_indexes_and_runs_unified_search_in_temp_dir() {
        let root = temp_root("unified");
        write_fixture(
            &root.join(".claude/projects/payments/chat-1.jsonl"),
            &[
                json!({
                    "type": "user",
                    "cwd": root.to_string_lossy(),
                    "timestamp": "2026-12-01T10:00:00Z",
                    "message": {"role": "user", "content": "Investigate stripe webhook timeout in payments"}
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "timestamp": "2026-12-01T10:01:00Z",
                    "message": {"role": "assistant", "content": "Raised webhook retry budget to 15 seconds."}
                })
                .to_string(),
            ]
            .join("\n"),
        );
        write_fixture(
            &root.join(".gemini/tmp/payments/chats/session-g.json"),
            &json!({
                "sessionId": "gem-pay",
                "projectPath": root.to_string_lossy(),
                "messages": [
                    {"type": "user", "timestamp": "2026-12-02T10:00:00Z", "content": "Compare webhook retries across workers"},
                    {"type": "gemini", "timestamp": "2026-12-02T10:01:00Z", "content": "All workers now share exponential backoff."}
                ]
            })
            .to_string(),
        );

        let store = ChatsStore::for_test_dir(&root);
        assert!(store.refresh(true).unwrap());
        let summary = store.summary();
        assert!(summary.ready);
        assert_eq!(summary.total_sessions, 2);
        assert_eq!(summary.by_provider.get("claude-code"), Some(&1));
        assert_eq!(summary.by_provider.get("gemini"), Some(&1));

        let takes = vec![Take {
            id: "t1".into(),
            text: "fix the webhook retry timeout".into(),
            at: "2026-12-02T12:00:00Z".into(),
            ts: None,
            engine: "local".into(),
            model: "parakeet".into(),
            inserted: true,
            duration_ms: Some(1200),
            kept: None,
            raw_text: None,
            dictionary_text: None,
            snippet_triggered: None,
            snippet_warning: None,
            lens: None,
            routed_to_pad: None,
        }];
        let agents = vec![AgentLine {
            id: "a1".into(),
            text: "Webhook tests are green now.".into(),
            at: "2026-12-02T12:05:00Z".into(),
            voice: "af_heart".into(),
            duration_ms: 1400,
            volume: 1.0,
        }];

        let unified = store
            .search_everything("webhook".into(), SearchScope::All, Some(8), takes, agents)
            .unwrap();
        assert_eq!(unified.chats.len(), 2);
        assert_eq!(unified.takes.len(), 1);
        assert_eq!(unified.agents.len(), 1);

        let detail = store
            .get_session(unified.chats[0].session_id.clone(), Some("full".into()), None, None, None)
            .unwrap();
        assert_eq!(detail.messages.len(), 2);
        assert_eq!(store.session_folder(&detail.session_id).unwrap(), root);

        let _ = fs::remove_dir_all(&root);
    }
}
