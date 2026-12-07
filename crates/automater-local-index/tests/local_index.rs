// SPDX-License-Identifier: MIT
//! End-to-end integration tests for `automater-local-index`:
//! all 5 providers (Claude Code, Codex, Gemini CLI, Grok CLI, Grok Bot),
//! secret-masking byte audit on SQLite DB, thinking/tool stripping,
//! truncated trailing JSONL resilience, 3-stage relaxation, excerpt/full get,
//! and concurrent WAL multi-handle access.

use automater_local_index::{
    GetArgs, GetLevel, IndexConfig, IndexEnv, LocalIndex, ProviderId, RelaxationStage, SearchArgs,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "automater-local-index-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn base32_encode_lower(input: &str) -> String {
    const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let (mut buf, mut bits) = (0u32, 0u32);
    let mut out = String::new();
    for b in input.bytes() {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHA[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHA[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write fixture");
}

fn seed_all_five_providers(home: &Path) -> String {
    let synthetic_secret = format!("{}{}{}", "sk-", "ant-", "api03-TESTFIXTURE1234567890ABCDEF");

    // 1. Claude Code (with thinking + tool_use + secret + truncated final line)
    let claude_jsonl = format!(
        concat!(
            r#"{{"type":"user","sessionId":"claude-s1","cwd":"/work/checkout","timestamp":"2026-11-01T10:00:00Z","message":{{"role":"user","content":"Why does checkout fail with ECONNREFUSED? key={}"}}}}"#, "\n",
            r#"{{"type":"assistant","sessionId":"claude-s1","cwd":"/work/checkout","timestamp":"2026-11-01T10:01:00Z","message":{{"role":"assistant","content":[{{"type":"thinking","thinking":"SECRET_THOUGHT_NEVER_INDEX"}},{{"type":"tool_use","name":"Bash","input":{{"cmd":"SECRET_TOOL_NEVER_INDEX"}}}},{{"type":"text","text":"Redis port was bound to 6380 instead of 6379 in docker compose."}}]}}}}"#, "\n",
            r#"{{"type":"user","sessionId":"claude-s1","timestamp":"2026-11-01T10:02:00Z","message":{{"role":"user","content":"TRUNCATED_HALF_LINE"#
        ),
        synthetic_secret
    );
    write_file(
        &home.join(".claude/projects/checkout/claude-s1.jsonl"),
        &claude_jsonl,
    );

    // 2. OpenAI Codex
    let codex_jsonl = concat!(
        r#"{"type":"session_meta","timestamp":"2026-11-02T11:00:00Z","payload":{"id":"codex-s1","cwd":"/work/billing"}}"#, "\n",
        r#"{"type":"response_item","timestamp":"2026-11-02T11:00:05Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix stripe webhook signature verification timeout"}]}}"#, "\n",
        r#"{"type":"response_item","timestamp":"2026-11-02T11:00:10Z","payload":{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"echo hidden\"}"}}"#, "\n",
        r#"{"type":"response_item","timestamp":"2026-11-02T11:00:20Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Pass raw body buffer before express json middleware parses it."}]}}"#, "\n"
    );
    write_file(
        &home.join(".codex/sessions/2026/11/02/rollout-2026-11-02T11-00-00-codex-s1.jsonl"),
        codex_jsonl,
    );

    // 3. Gemini CLI
    let gemini_json = r#"{
      "sessionId": "gem-s1",
      "projectPath": "/work/analytics",
      "messages": [
        {"type": "user", "timestamp": "2026-11-03T12:00:00Z", "content": "How to tune DuckDB parquet compression?"},
        {"type": "gemini", "timestamp": "2026-11-03T12:00:30Z", "parts": [
          {"thought": true, "text": "HIDDEN_GEMINI_THOUGHT"},
          {"text": "Use ZSTD row group size 122880 for best query scan throughput."}
        ]}
      ]
    }"#;
    write_file(
        &home.join(".gemini/tmp/analytics/chats/session-gem-s1.json"),
        gemini_json,
    );

    // 4. Grok CLI
    let grok_summary = r#"{"title":"Nginx upstream keepalive","created_at":"2026-11-04T09:00:00Z","last_active_at":"2026-11-04T09:05:00Z","info":{"cwd":"/work/gateway"}}"#;
    let grok_history = r#"[
      {"role":"user","timestamp":"2026-11-04T09:00:00Z","content":"Why are upstream sockets stuck in TIME_WAIT?"},
      {"role":"assistant","timestamp":"2026-11-04T09:01:00Z","content":"[tool_request: read_file]\nEnable proxy_http_version 1.1 and clear Connection header for keepalive pools."}
    ]"#;
    write_file(&home.join(".grok/sessions/gw/grok-s1/summary.json"), grok_summary);
    write_file(&home.join(".grok/sessions/gw/grok-s1/chat_history.json"), grok_history);

    // 5. Grok Bot (base32 replica + sibling roster)
    let bot_dir = home.join("AppData/Roaming/Grok Bot/sand-client-persistence");
    let replica_stem = base32_encode_lower("sand.client.slice.account.acct1.transcript.replicas.bot-uuid-9");
    let roster_stem = base32_encode_lower("sand.client.slice.account.acct1.roster.last-roster");
    let roster_json = r#"{"schemaVersion":1,"value":{"bots":[{"id":"bot-uuid-9","name":"Release Ops Bot"}]}}"#;
    let replica_json = r#"{
      "schemaVersion": 1,
      "value": {
        "entries": [
          {"kind": "message", "role": "user", "timestampMs": 1762300000000, "content": "Check canary deploy rollback checklist"},
          {"kind": "send-message", "timestampMs": 1762300010000, "message": {"type": "text", "content": "Pin digest rollback verified in component-promote workflow."}}
        ]
      }
    }"#;
    write_file(&bot_dir.join(format!("{roster_stem}.json")), roster_json);
    write_file(&bot_dir.join(format!("{replica_stem}.json")), replica_json);

    synthetic_secret
}

#[test]
fn indexes_all_five_providers_strips_private_blocks_and_masks_secrets_on_disk() {
    let scratch = ScratchDir::new("five");
    let home = scratch.path().join("home");
    let secret = seed_all_five_providers(&home);
    let db_path = scratch.path().join("recall/index.db");

    let env = IndexEnv::for_test_home(&home);
    let mut index = LocalIndex::open_with(&db_path, None, env, IndexConfig::default()).expect("open");
    let report = index.refresh(None).expect("refresh");
    assert_eq!(report.indexed, 5);
    assert!(report.incomplete.is_empty());

    let status = index.status().expect("status");
    assert_eq!(status.sessions, 5);
    assert_eq!(status.messages, 10);
    assert_eq!(status.by_provider.get("claude-code"), Some(&1));
    assert_eq!(status.by_provider.get("codex"), Some(&1));
    assert_eq!(status.by_provider.get("gemini"), Some(&1));
    assert_eq!(status.by_provider.get("grok"), Some(&1));
    assert_eq!(status.by_provider.get("grok-bot"), Some(&1));

    // Verify zero raw secrets, thoughts, or tool inputs exist anywhere in index.db bytes!
    let db_bytes = fs::read(&db_path).expect("read db");
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(!db_lossy.contains(&secret), "raw secret leaked to index.db");
    assert!(!db_lossy.contains("SECRET_THOUGHT_NEVER_INDEX"));
    assert!(!db_lossy.contains("SECRET_TOOL_NEVER_INDEX"));
    assert!(!db_lossy.contains("HIDDEN_GEMINI_THOUGHT"));
    assert!(!db_lossy.contains("TRUNCATED_HALF_LINE"));

    // Verify each provider is searchable by keyword.
    for (query, expected_provider) in [
        ("ECONNREFUSED", ProviderId::Claude),
        ("webhook signature", ProviderId::Codex),
        ("DuckDB parquet", ProviderId::Gemini),
        ("TIME_WAIT keepalive", ProviderId::Grok),
        ("canary deploy rollback", ProviderId::GrokBot),
    ] {
        let res = index
            .search(&SearchArgs {
                query: Some(query.into()),
                ..Default::default()
            })
            .expect("search");
        assert_eq!(res.hits.len(), 1, "query {query} hits");
        assert_eq!(res.hits[0].provider, expected_provider);
        assert!(res.hits[0].evidence.is_some());
    }

    // Verify Grok Bot resolved roster display name.
    let bot_res = index
        .search(&SearchArgs {
            providers: vec![ProviderId::GrokBot],
            ..Default::default()
        })
        .expect("bot search");
    assert_eq!(bot_res.hits[0].title, "Release Ops Bot");

    // Verify full and excerpt retrieval both work without paywall errors.
    let full = index
        .get(&GetArgs {
            session_id: "claude-code:claude-s1".into(),
            level: GetLevel::Full,
            around: None,
            before: None,
            after: None,
            cursor: None,
            max_tokens: None,
        })
        .expect("get full");
    assert_eq!(full.messages.len(), 2);
    assert!(full.messages[0].text.contains("[REDACTED:anthropic-key]"));

    // Second refresh with unchanged files skips all 5.
    let second = index.refresh(None).expect("second refresh");
    assert_eq!(second.indexed, 0);
    assert_eq!(second.skipped, 5);
}

#[test]
fn relaxes_query_and_supports_concurrent_wal_readers() {
    let scratch = ScratchDir::new("wal");
    let home = scratch.path().join("home");
    seed_all_five_providers(&home);
    let db_path = scratch.path().join("recall/index.db");

    let env1 = IndexEnv::for_test_home(&home);
    let env2 = IndexEnv::for_test_home(&home);
    let mut writer = LocalIndex::open_with(&db_path, None, env1, IndexConfig::default()).expect("writer");
    let mut reader = LocalIndex::open_with(&db_path, None, env2, IndexConfig::default()).expect("reader");

    writer.refresh(None).expect("writer refresh");
    let relaxed = reader
        .search(&SearchArgs {
            query: Some("nonexistentterm ECONNREFUSED".into()),
            ..Default::default()
        })
        .expect("relaxed search");
    assert_eq!(relaxed.hits.len(), 1);
    assert_eq!(relaxed.hits[0].provider, ProviderId::Claude);
    assert_ne!(relaxed.relaxed, RelaxationStage::None);
}
