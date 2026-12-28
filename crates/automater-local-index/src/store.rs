// SPDX-License-Identifier: MIT
//! SQLite FTS5 store, budgeted incremental refresh, masked ingestion, search,
//! and paginated excerpt/full session retrieval.

use crate::discover::{discover, now_iso};
use crate::mask::mask_secrets;
use crate::paths::{load_config, IndexEnv};
use crate::providers::parse_source;
use crate::query::{build_fts_match, parse_query, snippet_window};
use crate::sqlite::{harden_sqlite_permissions, CheckpointMode, Connection, SqlValue};
use crate::types::{
    GetArgs, GetLevel, GetResult, IndexConfig, IndexError, IndexStatus, IndexedMessage,
    ParsedSession, ProviderId, RefreshReport, RelaxationStage, Result, Role, SearchArgs,
    SearchEvidence, SearchHit, SearchResult, CHARS_PER_TOKEN, DEFAULT_LIMIT, DEFAULT_MAX_TOKENS,
    DEFAULT_REFRESH_BUDGET_MS, DEFAULT_STALE_AFTER_MS, MAX_LIMIT, MAX_TOKENS,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: &str = "1";
const DISCOVERY_FLOOR_MS: u64 = 25;
const MIN_HITS_BEFORE_RELAX: usize = 3;
const EVIDENCE_SNIPPET_CHARS: usize = 220;
const REPLY_PREVIEW_CHARS: usize = 260;
/// Cap on incomplete file paths returned in search/refresh JSON payloads so a
/// huge backlog never blows up an MCP client's context window.
const MAX_INCOMPLETE_SAMPLES: usize = 20;

const SCHEMA_DDL: &str = "
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
  path       TEXT PRIMARY KEY,
  provider   TEXT NOT NULL,
  size       INTEGER NOT NULL,
  mtime_ms   INTEGER NOT NULL,
  session_id TEXT,
  indexed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
  id          TEXT PRIMARY KEY,
  provider    TEXT NOT NULL,
  project     TEXT,
  project_raw TEXT,
  title       TEXT NOT NULL,
  ask         TEXT NOT NULL,
  started_at  TEXT,
  last_at     TEXT,
  turns       INTEGER NOT NULL,
  is_subagent INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_sessions_last_at ON sessions(last_at DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_provider ON sessions(provider);
CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project);

CREATE TABLE IF NOT EXISTS messages (
  session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  ordinal    INTEGER NOT NULL,
  role       TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
  text       TEXT NOT NULL,
  at         TEXT,
  PRIMARY KEY (session_id, ordinal)
);

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
  title,
  text,
  session_id UNINDEXED,
  ordinal    UNINDEXED,
  tokenize = 'unicode61 remove_diacritics 2'
);
";

/// A second connection sitting in a deferred read transaction that has
/// touched `meta`. Drop rolls it back.
///
/// The read mark blocks `wal_checkpoint(TRUNCATE)` from restarting the log.
/// Truncation is zero-wait: a busy snapshot returns `SQLITE_BUSY` immediately
/// instead of holding the checkpoint lock for SQLite's busy timeout. Tests
/// hold one of these across a budgeted refresh and a concurrent full index.
pub struct MetaReadSnapshot {
    conn: Connection,
}

impl MetaReadSnapshot {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        // Deferred, then a read: this takes a WAL read mark without a reserved
        // lock, so the writer can still commit. TRUNCATE sees the mark and
        // returns immediately instead of waiting it out.
        conn.execute_batch("BEGIN DEFERRED;")?;
        let _ = conn.query_one_text("SELECT value FROM meta LIMIT 1", &[])?;
        Ok(Self { conn })
    }
}

impl Drop for MetaReadSnapshot {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK;");
    }
}

/// Local read-only-source transcript index backed by one WAL SQLite FTS5 file.
pub struct LocalIndex {
    conn: Connection,
    index_path: String,
    config_path: Option<String>,
    env: IndexEnv,
    config: IndexConfig,
    last_refresh_at: Option<Instant>,
    last_incomplete: Vec<String>,
    last_incomplete_count: usize,
    last_discovery_incomplete: bool,
}

impl LocalIndex {
    /// Open the default platform index (`~/.automater-recall/index.db` or
    /// `%LOCALAPPDATA%\automater-recall\index.db`).
    pub fn open_default() -> Result<Self> {
        let env = IndexEnv::from_process();
        let index_path = env.default_index_path()?;
        let config_path = env.default_config_path()?;
        let config = load_config(&config_path);
        Self::open_with(&index_path, Some(&config_path), env, config)
    }

    /// Open a specific SQLite file with explicit environment and config
    /// (recommended for isolated tests and embedded hosts).
    pub fn open_with(
        index_path: &Path,
        config_path: Option<&Path>,
        env: IndexEnv,
        config: IndexConfig,
    ) -> Result<Self> {
        let conn = Connection::open(index_path)?;
        init_schema(&conn)?;
        harden_sqlite_permissions(index_path)?;
        Ok(Self {
            conn,
            index_path: index_path.display().to_string(),
            config_path: config_path.map(|p| p.display().to_string()),
            env,
            config,
            last_refresh_at: None,
            last_incomplete: Vec::new(),
            last_incomplete_count: 0,
            last_discovery_incomplete: false,
        })
    }

    pub fn open_in_memory(env: IndexEnv, config: IndexConfig) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        Ok(Self {
            conn,
            index_path: ":memory:".to_string(),
            config_path: None,
            env,
            config,
            last_refresh_at: None,
            last_incomplete: Vec::new(),
            last_incomplete_count: 0,
            last_discovery_incomplete: false,
        })
    }

    pub fn index_path(&self) -> &str {
        &self.index_path
    }

    /// Incrementally scan, parse, secret-mask, and index changed transcript
    /// files within `budget_ms` (`None` = unbounded full refresh).
    pub fn refresh(&mut self, budget_ms: Option<u64>) -> Result<RefreshReport> {
        let started = Instant::now();
        // Budgeted MCP `status(refresh=true)` shares this database with a full
        // `index`. Cap SQLite's busy handler at the time still allowed for
        // this call so `BEGIN IMMEDIATE` cannot sit for the 5s default while
        // another connection holds the write lock. The guard restores the
        // default on every exit, including `?` and panic.
        let _write_bound = budget_ms.map(|ms| self.conn.bound_write_waits(Duration::from_millis(ms)));
        let total_deadline = budget_ms.map(|ms| started + Duration::from_millis(ms));
        let discovery_deadline = budget_ms.map(|ms| {
            let disc_ms = (ms / 3).max(DISCOVERY_FLOOR_MS).min(ms);
            started + Duration::from_millis(disc_ms)
        });

        let discovery = discover(&self.env, &self.config, discovery_deadline);
        let existing = self.load_file_states()?;

        let mut discovered_paths: HashSet<String> = HashSet::with_capacity(discovery.files.len());
        let mut to_parse = Vec::new();
        let mut skipped = 0usize;

        for file in discovery.files {
            let key = path_key(&file.path);
            discovered_paths.insert(key.clone());
            if let Some((size, mtime_ms)) = existing.get(&key) {
                if *size == file.size as i64 && *mtime_ms == file.mtime_ms {
                    skipped += 1;
                    continue;
                }
            }
            to_parse.push((key, file));
        }

        let mut indexed = 0usize;
        let mut incomplete_total = 0usize;
        let mut incomplete = Vec::new();
        let mut batch: Vec<(String, i64, i64, String, Option<ParsedSession>)> = Vec::new();

        for (key, file) in to_parse {
            if total_deadline.is_some_and(|d| Instant::now() >= d) && indexed > 0 {
                incomplete_total += 1;
                if incomplete.len() < MAX_INCOMPLETE_SAMPLES {
                    incomplete.push(key);
                }
                continue;
            }
            let parsed = parse_source(&file).and_then(|session| {
                if self.config.is_project_excluded(
                    session.project.as_deref(),
                    session.project_raw.as_deref(),
                ) {
                    None
                } else {
                    Some(mask_session(session))
                }
            });
            batch.push((
                key,
                file.size as i64,
                file.mtime_ms,
                file.provider.as_str().to_string(),
                parsed,
            ));
            indexed += 1;
            if batch.len() >= 32 {
                self.apply_batch(&batch)?;
                batch.clear();
            }
        }
        if !batch.is_empty() {
            self.apply_batch(&batch)?;
        }

        // Only prune vanished files when discovery finished completely.
        let mut removed = 0usize;
        if !discovery.stopped_early && incomplete_total == 0 {
            let stale: Vec<String> = existing
                .keys()
                .filter(|k| !discovered_paths.contains(*k))
                .cloned()
                .collect();
            if !stale.is_empty() {
                removed = self.prune_files(&stale)?;
            }
        }

        let now_str = now_iso();
        let incomplete_count_str = incomplete_total.to_string();
        let discovery_flag_str = if discovery.stopped_early { "1" } else { "0" };
        self.conn.transaction(|conn| {
            for (k, v) in [
                ("last_refreshed_at", now_str.as_str()),
                ("last_incomplete_count", incomplete_count_str.as_str()),
                ("last_discovery_incomplete", discovery_flag_str),
            ] {
                conn.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    &[SqlValue::Text(k), SqlValue::Text(v)],
                )?;
            }
            Ok(())
        })?;

        // A long-lived connection otherwise keeps the ingest in the WAL until
        // the default 1000-page autocheckpoint. TRUNCATE is zero-wait: if a
        // reader still holds a snapshot it returns immediately and leaves the
        // log for a later pass, instead of pinning the checkpoint lock for
        // the 5s busy timeout (that lock stalls other connections'
        // `BEGIN IMMEDIATE`). Budgeted refreshes stay on PASSIVE, which never
        // invokes the busy handler at all.
        let mode = if budget_ms.is_none() {
            CheckpointMode::Truncate
        } else {
            CheckpointMode::Passive
        };
        let _ = self.conn.wal_checkpoint(mode);
        drop(_write_bound);

        self.last_refresh_at = Some(Instant::now());
        self.last_incomplete = incomplete.clone();
        self.last_incomplete_count = incomplete_total;
        self.last_discovery_incomplete = discovery.stopped_early;

        Ok(RefreshReport {
            indexed,
            skipped,
            removed,
            incomplete,
            discovery_incomplete: discovery.stopped_early,
        })
    }

    /// Manually insert or update a parsed session (masked before storage).
    /// Useful for tests and custom callers.
    pub fn upsert_session(&mut self, session: ParsedSession) -> Result<()> {
        let masked = mask_session(session);
        let now_ms = unix_millis();
        self.conn.transaction(|conn| write_session(conn, &masked, now_ms))
    }

    /// Refresh only if the index has not been refreshed within `stale_after_ms`.
    pub fn refresh_if_stale(&mut self, stale_after_ms: u64, budget_ms: u64) -> Result<bool> {
        let stale = match self.last_refresh_at {
            None => true,
            Some(at) => at.elapsed() >= Duration::from_millis(stale_after_ms),
        };
        if stale {
            let _ = self.refresh(Some(budget_ms))?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn search(&mut self, args: &SearchArgs) -> Result<SearchResult> {
        if args.auto_refresh {
            let _ = self.refresh_if_stale(DEFAULT_STALE_AFTER_MS, DEFAULT_REFRESH_BUDGET_MS);
        }
        let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
        if limit == 0 || limit > MAX_LIMIT {
            return Err(IndexError::InvalidRequest(format!(
                "limit must be between 1 and {MAX_LIMIT}"
            )));
        }
        let cursor = args.cursor.unwrap_or(0);
        if let Some(from) = &args.from {
            validate_iso(from, "from")?;
        }
        if let Some(to) = &args.to {
            validate_iso(to, "to")?;
        }

        let raw_query = args.query.as_deref().unwrap_or("").trim();
        let parsed = parse_query(raw_query);

        if parsed.is_empty() {
            return self.list_recent(args, limit, cursor);
        }

        let needles = parsed.highlight_needles();
        let mut collected: Vec<SearchHit> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut relaxed = RelaxationStage::None;
        let needed = cursor + limit + 1;

        for stage in [
            RelaxationStage::None,
            RelaxationStage::Identifiers,
            RelaxationStage::Or,
        ] {
            if stage != RelaxationStage::None && collected.len() >= MIN_HITS_BEFORE_RELAX.max(needed) {
                break;
            }
            if stage != RelaxationStage::None && collected.len() >= MIN_HITS_BEFORE_RELAX && cursor == 0 {
                break;
            }
            let Some(match_expr) = build_fts_match(&parsed, stage) else {
                continue;
            };
            let stage_hits = self.run_fts_stage(&match_expr, args, needed, &needles)?;
            let mut added = 0usize;
            for hit in stage_hits {
                if seen_ids.insert(hit.session_id.clone()) {
                    collected.push(hit);
                    added += 1;
                }
            }
            if added > 0 && stage != RelaxationStage::None {
                relaxed = stage;
            }
        }

        let considered = collected.len();
        let page: Vec<SearchHit> = collected.into_iter().skip(cursor).take(limit + 1).collect();
        let truncated = page.len() > limit;
        let hits: Vec<SearchHit> = page.into_iter().take(limit).collect();
        let returned_hits = hits.len();
        let next_cursor = truncated.then_some(cursor + returned_hits);

        Ok(SearchResult {
            hits,
            returned_hits,
            considered_hits: considered,
            relaxed,
            truncated,
            next_cursor,
            incomplete: self.last_incomplete.clone(),
            discovery_incomplete: self.last_discovery_incomplete,
        })
    }

    pub fn get(&self, args: &GetArgs) -> Result<GetResult> {
        let session_id = args.session_id.trim();
        if session_id.is_empty() {
            return Err(IndexError::InvalidRequest("session_id is required".to_string()));
        }
        let max_tokens = args.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        if max_tokens < 200 || max_tokens > MAX_TOKENS {
            return Err(IndexError::InvalidRequest(format!(
                "max_tokens must be between 200 and {MAX_TOKENS}"
            )));
        }
        let char_budget = max_tokens.saturating_mul(CHARS_PER_TOKEN);

        let mut sess_stmt = self.conn.prepare(
            "SELECT provider, project, project_raw, title, started_at, last_at, turns, is_subagent
             FROM sessions WHERE id = ?1",
        )?;
        sess_stmt.bind_all(&[SqlValue::Text(session_id)])?;
        if !sess_stmt.step_row()? {
            return Err(IndexError::SessionNotFound(session_id.to_string()));
        }
        let provider_str = sess_stmt.col_text(0);
        let provider = ProviderId::parse(&provider_str).unwrap_or(ProviderId::Claude);
        let project = sess_stmt.col_opt_text(1);
        let project_raw = sess_stmt.col_opt_text(2);
        let title = sess_stmt.col_text(3);
        let started_at = sess_stmt.col_opt_text(4);
        let last_at = sess_stmt.col_opt_text(5);
        let turns = sess_stmt.col_i64(6).max(0) as u32;
        let is_subagent = sess_stmt.col_i64(7) != 0;
        drop(sess_stmt);

        let (start_ord, end_ord): (u32, Option<u32>) = match args.level {
            GetLevel::Excerpt => {
                if let Some(cursor) = args.cursor {
                    let span = args.after.unwrap_or(6).max(1);
                    (cursor, Some(cursor.saturating_add(span)))
                } else {
                    let anchor = args.around.unwrap_or(0);
                    let before = args.before.unwrap_or(2);
                    let after = args.after.unwrap_or(4);
                    (anchor.saturating_sub(before), Some(anchor.saturating_add(after)))
                }
            }
            GetLevel::Full => (args.cursor.unwrap_or(0), None),
        };

        let mut msg_stmt = if let Some(end) = end_ord {
            let mut s = self.conn.prepare(
                "SELECT ordinal, role, text, at FROM messages
                 WHERE session_id = ?1 AND ordinal >= ?2 AND ordinal <= ?3
                 ORDER BY ordinal ASC",
            )?;
            s.bind_all(&[
                SqlValue::Text(session_id),
                SqlValue::Int(i64::from(start_ord)),
                SqlValue::Int(i64::from(end)),
            ])?;
            s
        } else {
            let mut s = self.conn.prepare(
                "SELECT ordinal, role, text, at FROM messages
                 WHERE session_id = ?1 AND ordinal >= ?2
                 ORDER BY ordinal ASC",
            )?;
            s.bind_all(&[
                SqlValue::Text(session_id),
                SqlValue::Int(i64::from(start_ord)),
            ])?;
            s
        };

        let mut messages = Vec::new();
        let mut used_chars = 0usize;
        let mut hit_budget = false;

        while msg_stmt.step_row()? {
            let ordinal = msg_stmt.col_i64(0).max(0) as u32;
            let role = Role::parse(&msg_stmt.col_text(1)).unwrap_or(Role::User);
            let text = msg_stmt.col_text(2);
            let at = msg_stmt.col_opt_text(3);

            let msg_chars = text.len() + 32;
            if !messages.is_empty() && used_chars + msg_chars > char_budget {
                hit_budget = true;
                break;
            }
            used_chars += msg_chars;
            messages.push(IndexedMessage {
                ordinal,
                role,
                text,
                at,
            });
        }
        drop(msg_stmt);

        let first_ordinal = messages.first().map(|m| m.ordinal).unwrap_or(0);
        let last_ordinal = messages.last().map(|m| m.ordinal).unwrap_or(0);
        let truncated_before = first_ordinal > 0;
        let has_more_after = if messages.is_empty() {
            false
        } else {
            hit_budget || (last_ordinal + 1) < turns
        };
        let next_cursor = has_more_after.then_some(last_ordinal + 1);

        Ok(GetResult {
            session_id: session_id.to_string(),
            provider,
            provider_label: provider.label().to_string(),
            project,
            project_raw,
            title,
            started_at,
            last_at,
            turns,
            is_subagent,
            level: args.level,
            messages,
            first_ordinal,
            last_ordinal,
            truncated_before,
            truncated_after: has_more_after,
            next_cursor,
        })
    }

    pub fn status(&self) -> Result<IndexStatus> {
        let sessions = self
            .conn
            .query_one_i64("SELECT COUNT(*) FROM sessions", &[])?
            .unwrap_or(0)
            .max(0) as u64;
        let messages = self
            .conn
            .query_one_i64("SELECT COUNT(*) FROM messages", &[])?
            .unwrap_or(0)
            .max(0) as u64;
        let last_refreshed_at = self
            .conn
            .query_one_text("SELECT value FROM meta WHERE key = 'last_refreshed_at'", &[])?;
        let persisted_incomplete = self
            .conn
            .query_one_text(
                "SELECT value FROM meta WHERE key = 'last_incomplete_count'",
                &[],
            )?
            .and_then(|s| s.parse::<usize>().ok());
        let persisted_discovery = self
            .conn
            .query_one_text(
                "SELECT value FROM meta WHERE key = 'last_discovery_incomplete'",
                &[],
            )?
            .map(|s| s == "1");

        let mut by_provider = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT provider, COUNT(*) FROM sessions GROUP BY provider ORDER BY provider")?;
        while stmt.step_row()? {
            let p = stmt.col_text(0);
            let n = stmt.col_i64(1).max(0) as u64;
            by_provider.insert(p, n);
        }

        Ok(IndexStatus {
            index_path: self.index_path.clone(),
            config_path: self.config_path.clone(),
            sessions,
            messages,
            by_provider,
            last_refreshed_at,
            incomplete_count: persisted_incomplete.unwrap_or(self.last_incomplete_count),
            discovery_incomplete: persisted_discovery.unwrap_or(self.last_discovery_incomplete),
        })
    }

    /// Paths stored in `files`, in index order. Callers use this to prove a
    /// refresh indexed the seeded fixture and nothing outside it.
    pub fn indexed_source_paths(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT path FROM files ORDER BY path")?;
        let mut paths = Vec::new();
        while stmt.step_row()? {
            paths.push(stmt.col_text(0));
        }
        Ok(paths)
    }

    fn load_file_states(&self) -> Result<HashMap<String, (i64, i64)>> {
        let mut map = HashMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, mtime_ms FROM files")?;
        while stmt.step_row()? {
            map.insert(stmt.col_text(0), (stmt.col_i64(1), stmt.col_i64(2)));
        }
        Ok(map)
    }

    fn apply_batch(
        &self,
        batch: &[(String, i64, i64, String, Option<ParsedSession>)],
    ) -> Result<()> {
        let now_ms = unix_millis();
        self.conn.transaction(|conn| {
            for (path, size, mtime_ms, provider, session) in batch {
                // If this file previously mapped to a different session_id, remove old session.
                let old_id = conn.query_one_text(
                    "SELECT session_id FROM files WHERE path = ?1",
                    &[SqlValue::Text(path)],
                )?;
                let new_id = session.as_ref().map(|s| s.id.as_str());
                if let Some(old) = old_id.as_deref() {
                    if Some(old) != new_id {
                        delete_session(conn, old)?;
                    }
                }
                if let Some(session) = session {
                    write_session(conn, session, now_ms)?;
                }
                conn.execute(
                    "INSERT INTO files (path, provider, size, mtime_ms, session_id, indexed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(path) DO UPDATE SET
                       provider = excluded.provider,
                       size = excluded.size,
                       mtime_ms = excluded.mtime_ms,
                       session_id = excluded.session_id,
                       indexed_at = excluded.indexed_at",
                    &[
                        SqlValue::Text(path),
                        SqlValue::Text(provider),
                        SqlValue::Int(*size),
                        SqlValue::Int(*mtime_ms),
                        match new_id {
                            Some(id) => SqlValue::Text(id),
                            None => SqlValue::Null,
                        },
                        SqlValue::Int(now_ms),
                    ],
                )?;
            }
            Ok(())
        })
    }

    fn prune_files(&self, paths: &[String]) -> Result<usize> {
        let mut removed = 0usize;
        self.conn.transaction(|conn| {
            for path in paths {
                if let Some(session_id) = conn.query_one_text(
                    "SELECT session_id FROM files WHERE path = ?1",
                    &[SqlValue::Text(path)],
                )? {
                    delete_session(conn, &session_id)?;
                }
                removed += conn.execute("DELETE FROM files WHERE path = ?1", &[SqlValue::Text(path)])?;
            }
            Ok(())
        })?;
        Ok(removed)
    }

    fn list_recent(
        &self,
        args: &SearchArgs,
        limit: usize,
        cursor: usize,
    ) -> Result<SearchResult> {
        let mut sql = String::from(
            "SELECT s.id, s.provider, s.project, s.project_raw, s.title, s.last_at,
                    s.turns, s.is_subagent, s.ask
             FROM sessions s WHERE 1=1",
        );
        let mut filter_values: Vec<String> = Vec::new();
        append_filters(&mut sql, &mut filter_values, args);
        sql.push_str(" ORDER BY COALESCE(s.last_at, '') DESC, s.id DESC LIMIT ? OFFSET ?");

        let mut stmt = self.conn.prepare(&sql)?;
        let mut params: Vec<SqlValue<'_>> =
            filter_values.iter().map(|s| SqlValue::Text(s)).collect();
        params.push(SqlValue::Int((limit + 1) as i64));
        params.push(SqlValue::Int(cursor as i64));
        stmt.bind_all(&params)?;

        let mut hits = Vec::new();
        while stmt.step_row()? {
            let provider_str = stmt.col_text(1);
            let provider = ProviderId::parse(&provider_str).unwrap_or(ProviderId::Claude);
            hits.push(SearchHit {
                session_id: stmt.col_text(0),
                provider,
                provider_label: provider.label().to_string(),
                project: stmt.col_opt_text(2),
                project_raw: stmt.col_opt_text(3),
                title: stmt.col_text(4),
                last_at: stmt.col_opt_text(5),
                turns: stmt.col_i64(6).max(0) as u32,
                is_subagent: stmt.col_i64(7) != 0,
                ask: stmt.col_text(8),
                evidence: None,
            });
        }
        let truncated = hits.len() > limit;
        hits.truncate(limit);
        let returned_hits = hits.len();
        let next_cursor = truncated.then_some(cursor + returned_hits);
        Ok(SearchResult {
            hits,
            returned_hits,
            considered_hits: cursor + returned_hits + usize::from(truncated),
            relaxed: RelaxationStage::None,
            truncated,
            next_cursor,
            incomplete: self.last_incomplete.clone(),
            discovery_incomplete: self.last_discovery_incomplete,
        })
    }

    fn run_fts_stage(
        &self,
        match_expr: &str,
        args: &SearchArgs,
        max_sessions: usize,
        needles: &[String],
    ) -> Result<Vec<SearchHit>> {
        // Fetch best matching row per session ranked by BM25 (title ×3, text ×1).
        let mut sql = String::from(
            "SELECT s.id, s.provider, s.project, s.project_raw, s.title, s.last_at,
                    s.turns, s.is_subagent, s.ask, f.ordinal, m.role, m.text
             FROM messages_fts f
             JOIN sessions s ON s.id = f.session_id
             JOIN messages m ON m.session_id = f.session_id AND m.ordinal = f.ordinal
             WHERE messages_fts MATCH ?",
        );
        let mut filter_values: Vec<String> = Vec::new();
        append_filters(&mut sql, &mut filter_values, args);
        sql.push_str(
            " ORDER BY bm25(messages_fts, 3.0, 1.0) ASC, COALESCE(s.last_at, '') DESC LIMIT ?",
        );

        let fetch_rows = (max_sessions * 6).clamp(32, 400);
        let mut stmt = self.conn.prepare(&sql)?;
        let mut params: Vec<SqlValue<'_>> = Vec::with_capacity(filter_values.len() + 2);
        params.push(SqlValue::Text(match_expr));
        for v in &filter_values {
            params.push(SqlValue::Text(v));
        }
        params.push(SqlValue::Int(fetch_rows as i64));
        stmt.bind_all(&params)?;

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        while stmt.step_row()? {
            let session_id = stmt.col_text(0);
            if !seen.insert(session_id.clone()) {
                continue;
            }
            let provider_str = stmt.col_text(1);
            let provider = ProviderId::parse(&provider_str).unwrap_or(ProviderId::Claude);
            let ordinal = stmt.col_i64(9).max(0) as u32;
            let role = stmt.col_text(10);
            let msg_text = stmt.col_text(11);
            let match_text = snippet_window(&msg_text, needles, EVIDENCE_SNIPPET_CHARS);
            let reply = if role == "user" {
                self.next_assistant_reply(&session_id, ordinal)?
            } else {
                None
            };
            out.push(SearchHit {
                session_id,
                provider,
                provider_label: provider.label().to_string(),
                project: stmt.col_opt_text(2),
                project_raw: stmt.col_opt_text(3),
                title: stmt.col_text(4),
                last_at: stmt.col_opt_text(5),
                turns: stmt.col_i64(6).max(0) as u32,
                is_subagent: stmt.col_i64(7) != 0,
                ask: stmt.col_text(8),
                evidence: Some(SearchEvidence {
                    ordinal,
                    match_text,
                    reply,
                }),
            });
            if out.len() >= max_sessions {
                break;
            }
        }
        Ok(out)
    }

    fn next_assistant_reply(&self, session_id: &str, ordinal: u32) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT text FROM messages
             WHERE session_id = ?1 AND ordinal > ?2 AND role = 'assistant'
             ORDER BY ordinal ASC LIMIT 1",
        )?;
        stmt.bind_all(&[
            SqlValue::Text(session_id),
            SqlValue::Int(i64::from(ordinal)),
        ])?;
        if stmt.step_row()? {
            let text = stmt.col_text(0);
            Ok(Some(snippet_window(&text, &[], REPLY_PREVIEW_CHARS)))
        } else {
            Ok(None)
        }
    }
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_DDL)?;
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES ('schema_version', ?1)",
        &[SqlValue::Text(SCHEMA_VERSION)],
    )?;
    Ok(())
}

fn mask_session(mut session: ParsedSession) -> ParsedSession {
    session.title = mask_secrets(&session.title);
    session.ask = mask_secrets(&session.ask);
    for msg in &mut session.messages {
        msg.text = mask_secrets(&msg.text);
    }
    session
}

fn delete_session(conn: &Connection, session_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM messages_fts WHERE session_id = ?1",
        &[SqlValue::Text(session_id)],
    )?;
    conn.execute(
        "DELETE FROM messages WHERE session_id = ?1",
        &[SqlValue::Text(session_id)],
    )?;
    conn.execute(
        "DELETE FROM sessions WHERE id = ?1",
        &[SqlValue::Text(session_id)],
    )?;
    Ok(())
}

fn write_session(conn: &Connection, session: &ParsedSession, _now_ms: i64) -> Result<()> {
    delete_session(conn, &session.id)?;
    conn.execute(
        "INSERT INTO sessions (id, provider, project, project_raw, title, ask, started_at, last_at, turns, is_subagent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        &[
            SqlValue::Text(&session.id),
            SqlValue::Text(session.provider.as_str()),
            opt_sql(session.project.as_deref()),
            opt_sql(session.project_raw.as_deref()),
            SqlValue::Text(&session.title),
            SqlValue::Text(&session.ask),
            opt_sql(session.started_at.as_deref()),
            opt_sql(session.last_at.as_deref()),
            SqlValue::Int(session.messages.len() as i64),
            SqlValue::Int(i64::from(session.is_subagent)),
        ],
    )?;

    let mut msg_stmt = conn.prepare(
        "INSERT INTO messages (session_id, ordinal, role, text, at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut fts_stmt = conn.prepare(
        "INSERT INTO messages_fts (title, text, session_id, ordinal)
         VALUES (?1, ?2, ?3, ?4)",
    )?;

    for msg in &session.messages {
        msg_stmt.reset();
        msg_stmt.bind_all(&[
            SqlValue::Text(&session.id),
            SqlValue::Int(i64::from(msg.ordinal)),
            SqlValue::Text(msg.role.as_str()),
            SqlValue::Text(&msg.text),
            opt_sql(msg.at.as_deref()),
        ])?;
        msg_stmt.step_done()?;

        fts_stmt.reset();
        fts_stmt.bind_all(&[
            SqlValue::Text(&session.title),
            SqlValue::Text(&msg.text),
            SqlValue::Text(&session.id),
            SqlValue::Int(i64::from(msg.ordinal)),
        ])?;
        fts_stmt.step_done()?;
    }
    Ok(())
}

fn append_filters(sql: &mut String, values: &mut Vec<String>, args: &SearchArgs) {
    if !args.providers.is_empty() {
        let placeholders = vec!["?"; args.providers.len()].join(", ");
        sql.push_str(&format!(" AND s.provider IN ({placeholders})"));
        for p in &args.providers {
            values.push(p.as_str().to_string());
        }
    }
    if let Some(project) = args.project.as_deref().map(str::trim).filter(|p| !p.is_empty() && *p != "*") {
        let norm = project.replace('\\', "/").trim_end_matches('/').to_string();
        if norm.contains('/') {
            sql.push_str(" AND LOWER(REPLACE(COALESCE(s.project_raw, ''), '\\', '/')) = LOWER(?)");
            values.push(norm);
        } else {
            sql.push_str(" AND LOWER(COALESCE(s.project, '')) = LOWER(?)");
            values.push(norm);
        }
    }
    if let Some(from) = args.from.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND COALESCE(s.last_at, '') >= ?");
        values.push(from.to_string());
    }
    if let Some(to) = args.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND COALESCE(s.last_at, '') <= ?");
        values.push(to.to_string());
    }
}

fn opt_sql(v: Option<&str>) -> SqlValue<'_> {
    match v {
        Some(s) => SqlValue::Text(s),
        None => SqlValue::Null,
    }
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn validate_iso(raw: &str, field: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    // Accept full RFC3339 or YYYY-MM-DD date prefix.
    if automater_std::time::is_valid_rfc3339(trimmed) {
        return Ok(());
    }
    let valid_date = trimmed.len() == 10
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && trimmed[0..4].bytes().all(|b| b.is_ascii_digit())
        && trimmed[5..7].bytes().all(|b| b.is_ascii_digit())
        && trimmed[8..10].bytes().all(|b| b.is_ascii_digit());
    if valid_date {
        return Ok(());
    }
    Err(IndexError::InvalidRequest(format!(
        "{field} must be an ISO-8601 timestamp or YYYY-MM-DD date"
    )))
}
