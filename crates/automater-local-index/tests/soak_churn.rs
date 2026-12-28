// SPDX-License-Identifier: MIT
//! Ingest/search churn for the recall index. A second pass over unchanged
//! transcripts must not reindex them, and the WAL must not keep the whole
//! ingest after refresh returns.

use automater_local_index::{IndexConfig, IndexEnv, LocalIndex, SearchArgs};
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

#[test]
fn ingest_search_churn_skips_unchanged_files_and_bounds_the_wal() {
    let scratch = Scratch::new();
    let home = scratch.path.join("home");
    let projects = home.join(".claude/projects/soak");
    fs::create_dir_all(&projects).unwrap();
    let needle = "soak-needle-wal-bound";
    for index in 0..24 {
        let session = format!("soak-{index:02}");
        let body = format!(
            concat!(
                r#"{{"type":"user","sessionId":"{session}","cwd":"/work/soak","timestamp":"2026-11-02T10:00:00Z","message":{{"role":"user","content":"session {session} asks about {needle}"}}}}"#,
                "\n",
                r#"{{"type":"assistant","sessionId":"{session}","cwd":"/work/soak","timestamp":"2026-11-02T10:01:00Z","message":{{"role":"assistant","content":[{{"type":"text","text":"session {session} notes {needle}"}}]}}}}"#,
                "\n",
            ),
            session = session,
            needle = needle,
        );
        fs::write(projects.join(format!("{session}.jsonl")), body).unwrap();
    }
    let db_path = scratch.path.join("recall/index.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let started = Instant::now();
    let mut index = LocalIndex::open_with(
        &db_path,
        None,
        IndexEnv::for_test_home(&home),
        IndexConfig::default(),
    )
    .unwrap();
    let first = index.refresh(None).unwrap();
    assert_eq!(first.indexed, 24, "every seeded transcript is indexed");
    let second = index.refresh(None).unwrap();
    assert_eq!(second.indexed, 0, "unchanged files must not be reindexed");
    assert_eq!(second.skipped, 24);
    let hits = index
        .search(&SearchArgs {
            query: Some(needle.into()),
            auto_refresh: false,
            ..SearchArgs::default()
        })
        .unwrap();
    assert_eq!(
        hits.hits.len(),
        8,
        "search returns the default page of hits"
    );
    // This process is the only connection, and no reader holds a snapshot of
    // `meta`, so the unbudgeted refresh's zero-wait TRUNCATE checkpoint can
    // finish. A busy reader makes that checkpoint return immediately and
    // leave the WAL in place.
    let wal = PathBuf::from(format!("{}-wal", db_path.display()));
    let wal_len = fs::metadata(&wal).map(|meta| meta.len()).unwrap_or(0);
    assert!(
        wal_len <= 64 * 1024,
        "refresh left a {wal_len} byte WAL; unbudgeted ingest must checkpoint it when no reader holds a snapshot"
    );
    eprintln!(
        "SOAK_INDEX {{\"indexed\":{},\"skipped\":{},\"searchHits\":{},\"walBytes\":{},\"elapsedMs\":{}}}",
        first.indexed,
        second.skipped,
        hits.hits.len(),
        wal_len,
        started.elapsed().as_millis(),
    );
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "automater-local-index-soak-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
