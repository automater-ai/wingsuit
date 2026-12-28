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

#[cfg(unix)]
fn unix_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path)
        .expect("read unix metadata")
        .permissions()
        .mode()
        & 0o777
}

#[cfg(unix)]
#[test]
fn enforces_owner_only_permissions_on_index_dir_and_sqlite_files() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("perms");
    let home = scratch.path().join("home");
    seed_all_five_providers(&home);
    let recall_dir = scratch.path().join("recall");
    fs::create_dir_all(&recall_dir).expect("create recall dir");
    fs::set_permissions(&recall_dir, fs::Permissions::from_mode(0o755))
        .expect("seed permissive dir mode");
    let db_path = recall_dir.join("index.db");

    let env = IndexEnv::for_test_home(&home);
    let mut index =
        LocalIndex::open_with(&db_path, None, env, IndexConfig::default()).expect("open");
    index.refresh(None).expect("refresh");

    assert_eq!(
        unix_mode(&recall_dir),
        0o700,
        "recall index directory must be tightened to 0700"
    );
    assert_eq!(
        unix_mode(&db_path),
        0o600,
        "index.db must have 0600 permissions"
    );
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    assert!(wal_path.exists(), "WAL file should exist while open");
    for suffix in ["-wal", "-shm"] {
        let sibling = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if sibling.exists() {
            assert_eq!(
                unix_mode(&sibling),
                0o600,
                "SQLite sibling {} must have 0600 permissions",
                sibling.display()
            );
        }
    }
}

#[test]
fn open_default_fails_closed_when_home_and_recall_env_are_unset() {
    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>, bool, PathBuf);
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(val) => std::env::set_var(key, val),
                    None => std::env::remove_var(key),
                }
            }
            if !self.1 {
                let _ = fs::remove_dir_all(&self.2);
            }
        }
    }

    let keys = [
        "AUTOMATER_RECALL_DIR",
        "AUTOMATER_RECALL_HOME",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
    ];
    let tmp_recall_dir = std::env::temp_dir().join("automater-recall");
    let tmp_existed = tmp_recall_dir.exists();
    let saved = keys
        .iter()
        .map(|&k| (k, std::env::var_os(k)))
        .collect::<Vec<_>>();
    let _guard = EnvRestore(saved, tmp_existed, tmp_recall_dir);

    for key in keys {
        std::env::remove_var(key);
    }

    let err = match LocalIndex::open_default() {
        Ok(idx) => panic!(
            "LocalIndex::open_default must fail closed instead of falling back to /tmp (opened {})",
            idx.index_path()
        ),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("AUTOMATER_RECALL_DIR")
            || err.to_string().contains("cannot determine"),
        "unexpected error for missing home/env: {err}"
    );
}

#[test]
fn index_env_path_helpers_fail_closed_when_home_and_recall_dir_are_unset() {
    let env = IndexEnv::default();
    for res in [
        env.default_data_dir(),
        env.default_index_path(),
        env.default_config_path(),
    ] {
        let err = res.expect_err("unset IndexEnv must return Err without /tmp fallback");
        assert_eq!(err.code(), "invalid_request");
        assert!(
            err.to_string().contains("cannot determine recall index data directory"),
            "unexpected error message: {err}"
        );
    }

    let windows_env = IndexEnv {
        is_windows: true,
        ..IndexEnv::default()
    };
    assert!(
        windows_env.default_data_dir().is_err(),
        "Windows IndexEnv without LOCALAPPDATA, HOME or AUTOMATER_RECALL_DIR must return Err"
    );

    let with_home = IndexEnv::for_test_home("/tmp/example-recall-home");
    assert_eq!(
        with_home.default_data_dir().expect("home data dir"),
        PathBuf::from("/tmp/example-recall-home/.automater-recall")
    );
    assert_eq!(
        with_home.default_index_path().expect("home index path"),
        PathBuf::from("/tmp/example-recall-home/.automater-recall/index.db")
    );
    assert_eq!(
        with_home.default_config_path().expect("home config path"),
        PathBuf::from("/tmp/example-recall-home/.automater-recall/config.json")
    );

    let mut with_override = IndexEnv::default();
    with_override.set_var(
        automater_local_index::paths::RECALL_DIR_ENV,
        "/tmp/custom-recall-dir",
    );
    assert_eq!(
        with_override.default_data_dir().expect("override data dir"),
        PathBuf::from("/tmp/custom-recall-dir")
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_sqlite_db_and_sidecars_before_opening() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let scratch = ScratchDir::new("symlink-db");
    let home = scratch.path().join("home");
    let real_dir = scratch.path().join("real");
    let link_dir = scratch.path().join("recall");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&real_dir).expect("create real dir");
    fs::create_dir_all(&link_dir).expect("create link dir");
    fs::set_permissions(&real_dir, fs::Permissions::from_mode(0o755))
        .expect("seed traversable real dir");

    let real_db = real_dir.join("real.db");
    let real_wal = real_dir.join("real.db-wal");
    fs::write(&real_db, b"").expect("create real db");
    fs::write(&real_wal, b"wal-bytes").expect("create real wal");
    fs::set_permissions(&real_db, fs::Permissions::from_mode(0o600))
        .expect("set real db mode");
    fs::set_permissions(&real_wal, fs::Permissions::from_mode(0o644))
        .expect("seed permissive real wal");

    let link_db = link_dir.join("index.db");
    symlink(&real_db, &link_db).expect("symlink db");

    let env = IndexEnv::for_test_home(&home);
    let err = match LocalIndex::open_with(&link_db, None, env.clone(), IndexConfig::default()) {
        Ok(_) => panic!("opening symlinked SQLite DB path must fail closed"),
        Err(err) => err,
    };
    assert_eq!(err.code(), "invalid_request");
    assert!(
        err.to_string().contains("symlink"),
        "unexpected error for symlinked DB: {err}"
    );
    assert_eq!(
        unix_mode(&real_wal),
        0o644,
        "real WAL behind rejected symlink must not be mutated or opened"
    );

    // Also reject a regular DB with a symlinked -wal sidecar before opening.
    let regular_dir = scratch.path().join("regular-recall");
    fs::create_dir_all(&regular_dir).expect("create regular dir");
    let regular_db = regular_dir.join("index.db");
    let regular_wal_link = regular_dir.join("index.db-wal");
    fs::write(&regular_db, b"").expect("create regular db");
    symlink(&real_wal, &regular_wal_link).expect("symlink wal");

    let wal_err = match LocalIndex::open_with(&regular_db, None, env, IndexConfig::default()) {
        Ok(_) => panic!("opening DB with symlinked -wal sidecar must fail closed"),
        Err(err) => err,
    };
    assert_eq!(wal_err.code(), "invalid_request");
    assert!(
        wal_err.to_string().contains("symlink"),
        "unexpected error for symlinked WAL: {wal_err}"
    );
}

#[cfg(unix)]
#[test]
fn recall_dir_override_never_chmods_existing_unrelated_directory() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("unrelated-dir");
    let shared_dir = scratch.path().join("shared-project");
    fs::create_dir_all(&shared_dir).expect("create shared dir");
    fs::write(shared_dir.join("collaborator-notes.txt"), "shared").expect("write marker");
    fs::set_permissions(&shared_dir, fs::Permissions::from_mode(0o755))
        .expect("seed 0755 shared dir");

    let mut env = IndexEnv::for_test_home(scratch.path().join("home"));
    env.set_var(
        automater_local_index::paths::RECALL_DIR_ENV,
        shared_dir.to_string_lossy().into_owned(),
    );

    let path_err = env
        .default_data_dir()
        .expect_err("existing unrelated AUTOMATER_RECALL_DIR must be rejected");
    assert_eq!(path_err.code(), "invalid_request");
    assert_eq!(
        unix_mode(&shared_dir),
        0o755,
        "shared directory mode must remain 0755"
    );

    let direct_db = shared_dir.join("index.db");
    let open_err = match LocalIndex::open_with(&direct_db, None, env, IndexConfig::default()) {
        Ok(_) => panic!("opening index in unrelated non-empty directory must fail closed"),
        Err(err) => err,
    };
    assert_eq!(open_err.code(), "invalid_request");
    assert_eq!(
        unix_mode(&shared_dir),
        0o755,
        "shared directory mode must still remain 0755 after direct open refusal"
    );
    assert!(
        !direct_db.exists(),
        "index.db must not be created inside rejected unrelated directory"
    );

    // Newly created subdirectory under an existing 0755 parent gets 0700 without changing parent.
    let app_recall_dir = shared_dir.join("recall-subdir");
    let mut valid_env = IndexEnv::for_test_home(scratch.path().join("home"));
    valid_env.set_var(
        automater_local_index::paths::RECALL_DIR_ENV,
        app_recall_dir.to_string_lossy().into_owned(),
    );
    let resolved_db = valid_env.default_index_path().expect("resolve subdir index");
    let _index = LocalIndex::open_with(&resolved_db, None, valid_env, IndexConfig::default())
        .expect("open in newly created Recall subdir");
    assert_eq!(unix_mode(&app_recall_dir), 0o700);
    assert_eq!(unix_mode(&shared_dir), 0o755);
}
