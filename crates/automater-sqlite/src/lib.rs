//! Thin, safe, synchronous SQLite wrapper directly over `libsqlite3-sys`.
//!
//! Zero `sqlx`, zero proc-macros, zero async runtime overhead.

mod connection;
mod error;
mod pool;
mod retry;
pub mod sqlx_compat;
mod value;

pub use connection::{
    CheckpointMode, Connection, ExecuteResult, JournalMode, OpenOptions, Statement, Synchronous,
    Transaction, WalCheckpointResult, WriteWaitGuard,
};
pub use error::{Error, Result};
pub use pool::{Pool, PooledConnection};
pub use retry::{retry_on_busy, wait_out_busy, BusyRetryPolicy};
pub use value::{FromSql, OwnedValue, Row, RowIndex, SqlValue, ToSql};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn open_in_memory_and_roundtrip_all_types() {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                score REAL NOT NULL,
                payload BLOB NOT NULL,
                active INTEGER NOT NULL,
                note TEXT
            );",
        )
        .expect("create table");

        let blob: &[u8] = &[0x00, 0x01, 0xfe, 0xff];
        let none_note: Option<&str> = None;
        let affected = conn
            .execute(
                "INSERT INTO items (id, name, score, payload, active, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                &[&1_i64, &"alpha", &3.5_f64, &blob, &true, &none_note],
            )
            .expect("insert row 1");
        assert_eq!(affected, 1);

        let some_note: Option<&str> = Some("hello");
        conn.execute(
            "INSERT INTO items (id, name, score, payload, active, note) VALUES (?, ?, ?, ?, ?, ?)",
            &[&2_i64, &"beta", &9.25_f64, &&b""[..], &false, &some_note],
        )
        .expect("insert row 2");

        let rows = conn
            .query_map(
                "SELECT id, name, score, payload, active, note FROM items ORDER BY id",
                &[],
                |row| {
                    Ok((
                        row.try_get::<i64, _>(0)?,
                        row.try_get::<String, _>("name")?,
                        row.try_get::<f64, _>("score")?,
                        row.try_get::<Vec<u8>, _>("payload")?,
                        row.try_get::<bool, _>("active")?,
                        row.try_get::<Option<String>, _>("note")?,
                    ))
                },
            )
            .expect("query_map");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], (1, "alpha".into(), 3.5, vec![0x00, 0x01, 0xfe, 0xff], true, None));
        assert_eq!(rows[1], (2, "beta".into(), 9.25, vec![], false, Some("hello".into())));

        let missing: Option<i64> = conn
            .query_scalar_optional("SELECT id FROM items WHERE name = ?", &[&"gamma"])
            .expect("optional");
        assert_eq!(missing, None);

        let err = conn
            .query_row("SELECT id FROM items WHERE name = ?", &[&"gamma"], |r| r.try_get::<i64, _>(0))
            .unwrap_err();
        assert!(matches!(err, Error::RowNotFound));
    }

    #[test]
    fn transaction_commit_and_auto_rollback() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch("CREATE TABLE t (x INTEGER PRIMARY KEY);")
            .expect("ddl");

        conn.transaction(|c| {
            c.execute("INSERT INTO t VALUES (?)", &[&1_i64])?;
            Ok(())
        })
        .expect("commit");
        assert_eq!(conn.query_scalar::<i64>("SELECT COUNT(*) FROM t", &[]).unwrap(), 1);

        let res: Result<()> = conn.transaction(|c| {
            c.execute("INSERT INTO t VALUES (?)", &[&2_i64])?;
            Err(Error::InvalidInput("abort".into()))
        });
        assert!(res.is_err());
        assert_eq!(conn.query_scalar::<i64>("SELECT COUNT(*) FROM t", &[]).unwrap(), 1);

        {
            let tx = conn.begin().expect("begin");
            tx.execute("INSERT INTO t VALUES (?)", &[&3_i64]).unwrap();
            assert!(tx.is_in_transaction());
            // dropped without commit -> rollback
        }
        assert!(!conn.is_in_transaction());
        assert_eq!(conn.query_scalar::<i64>("SELECT COUNT(*) FROM t", &[]).unwrap(), 1);
    }

    #[test]
    fn wal_and_read_only_query_only_enforcement() {
        let dir = std::env::temp_dir().join(format!("automater-sqlite-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("test.db");

        {
            let conn = Connection::open(&db_path).expect("open wal");
            let mode: String = conn.query_scalar("PRAGMA journal_mode;", &[]).unwrap();
            assert_eq!(mode.to_ascii_lowercase(), "wal");
            conn.execute_batch("CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);")
                .unwrap();
            conn.execute("INSERT INTO kv VALUES (?, ?)", &[&"a", &"1"])
                .unwrap();
        }

        {
            let ro = OpenOptions::new()
                .filename(&db_path)
                .read_only(true)
                .query_only(true)
                .busy_timeout(Duration::from_secs(2))
                .open()
                .expect("open ro");
            let val: String = ro
                .query_scalar("SELECT v FROM kv WHERE k = ?", &[&"a"])
                .unwrap();
            assert_eq!(val, "1");
            assert!(ro
                .execute("INSERT INTO kv VALUES (?, ?)", &[&"b", &"2"])
                .is_err());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_decode_rejects_blob_and_non_utf8_as_column_decode() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE bad (val TEXT);").unwrap();
        let raw_blob: &[u8] = &[0xff, 0xfe];
        conn.execute("INSERT INTO bad VALUES (?)", &[&raw_blob]).unwrap();
        let err = conn
            .query_row("SELECT val FROM bad", &[], |r| r.try_get::<String, _>(0))
            .unwrap_err();
        assert!(matches!(err, Error::ColumnDecode { .. }));
    }

    #[test]
    fn sqlx_compat_decodes_null_text_as_error_for_string_and_none_for_option() {
        use sqlx_compat::{self as sqlx, Row as _, SqliteConnectOptions, SqlitePoolOptions};
        fn block<F: std::future::Future>(f: F) -> F::Output {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut f = std::pin::pin!(f);
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(out) => out,
                std::task::Poll::Pending => panic!("automater-sqlite compat future must be ready"),
            }
        }
        let pool = block(SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().in_memory(true)))
            .unwrap();
        let row = block(sqlx::query("SELECT NULL AS col").fetch_one(&pool)).unwrap();
        assert_eq!(row.try_get::<Option<String>, _>("col").unwrap(), None);
        assert!(row.try_get::<String, _>("col").is_err());
        assert!(row.try_get::<&str, _>("col").is_err());
    }

    #[test]
    fn sqlx_compat_pool_query_builder_and_tuples() {
        use sqlx_compat::{
            self as sqlx, QueryBuilder, Row as _, Sqlite, SqliteConnectOptions,
            SqlitePoolOptions,
        };

        // Immediately-ready futures can be polled synchronously without any async runtime!
        fn block<F: std::future::Future>(f: F) -> F::Output {
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            let mut f = std::pin::pin!(f);
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(out) => out,
                std::task::Poll::Pending => panic!("automater-sqlite compat future must be ready"),
            }
        }

        let pool = block(
            SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(SqliteConnectOptions::new().in_memory(true)),
        )
        .unwrap();

        block(
            sqlx::raw_sql("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);")
                .execute(&pool),
        )
        .unwrap();

        let mut tx = block(pool.begin()).unwrap();
        block(
            sqlx::query("INSERT INTO users (id, name) VALUES (?, ?)")
                .bind(1_i64)
                .bind("alice")
                .execute(&mut *tx),
        )
        .unwrap();
        block(
            sqlx::query("INSERT INTO users (id, name) VALUES (?, ?)")
                .bind(2_i64)
                .bind("bob")
                .execute(&mut *tx),
        )
        .unwrap();
        block(tx.commit()).unwrap();

        let mut qb = QueryBuilder::<Sqlite>::new("SELECT id, name FROM users WHERE id IN (");
        let mut sep = qb.separated(", ");
        sep.push_bind(1_i64).push_bind(2_i64);
        qb.push(") ORDER BY id");

        let rows: Vec<(i64, String)> = block(qb.build_query_as().fetch_all(&pool)).unwrap();
        assert_eq!(rows, vec![(1, "alice".into()), (2, "bob".into())]);

        let count: i64 = block(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users").fetch_one(&pool),
        )
        .unwrap();
        assert_eq!(count, 2);

        let row = block(
            sqlx::query("SELECT name FROM users WHERE id = ?")
                .bind(1_i64)
                .fetch_one(&pool),
        )
        .unwrap();
        assert_eq!(row.get::<String, _>("name"), "alice");

        block(pool.close());
    }

    #[test]
    fn busy_reset_retries_statement_and_transaction_until_writer_commits() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-busy-reset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("busy.db");

        let writer = Connection::open(&db_path).expect("open writer");
        writer
            .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT NOT NULL);")
            .expect("create table");
        writer.execute_batch("BEGIN IMMEDIATE;").expect("hold lock");
        writer
            .execute("INSERT INTO items VALUES (?, ?)", &[&1_i64, &"first"])
            .expect("writer insert");

        let contender = OpenOptions::new()
            .filename(&db_path)
            .create_if_missing(false)
            .busy_timeout(Duration::from_millis(5))
            .busy_retry_policy(BusyRetryPolicy::bounded_reset(8, Duration::from_millis(20)))
            .open()
            .expect("open contender");

        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(55));
            writer.execute_batch("COMMIT;").expect("commit writer");
        });

        // Statement::step_done hits SQLITE_BUSY initially, calls sqlite3_reset, and
        // retries cleanly without degrading into SQLITE_MISUSE.
        let mut stmt = contender
            .prepare("INSERT INTO items VALUES (?1, ?2)")
            .expect("prepare");
        stmt.bind_all(&[&2_i64, &"second"]).expect("bind");
        stmt.step_done().expect("step_done succeeds after writer commits");
        drop(stmt);

        // Connection::transaction also retries BEGIN IMMEDIATE under contention.
        contender
            .transaction(|c| {
                c.execute("INSERT INTO items VALUES (?1, ?2)", &[&3_i64, &"third"])?;
                Ok(())
            })
            .expect("transaction succeeds");

        handle.join().expect("writer thread");
        let count: i64 = contender
            .query_scalar("SELECT COUNT(*) FROM items", &[])
            .expect("count");
        assert_eq!(count, 3);

        drop(contender);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_wait_guard_bounds_busy_timeout_and_restores_previous_ceiling() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-wait-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("guard.db");

        let holder = Connection::open(&db_path).expect("open holder");
        holder
            .execute_batch("CREATE TABLE kv (k TEXT PRIMARY KEY);")
            .expect("ddl");
        holder.execute_batch("BEGIN IMMEDIATE;").expect("hold lock");

        let contender = OpenOptions::new()
            .filename(&db_path)
            .busy_timeout(Duration::from_secs(5))
            .busy_retry_policy(BusyRetryPolicy::bounded_reset(6, Duration::from_millis(25)))
            .open()
            .expect("open contender");

        let started = std::time::Instant::now();
        {
            let _guard = contender.bound_write_waits(Duration::from_millis(45));
            let err = contender
                .execute_batch("BEGIN IMMEDIATE;")
                .expect_err("must fail busy within budget");
            assert!(err.is_busy(), "expected busy error, got {err}");
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(600),
            "WriteWaitGuard took {elapsed:?}, expected well under 5s default busy_timeout"
        );

        let restored_ms: i64 = contender
            .query_scalar("PRAGMA busy_timeout;", &[])
            .expect("read busy_timeout");
        assert_eq!(restored_ms, 5_000, "previous busy_timeout must be restored");

        holder.execute_batch("ROLLBACK;").expect("release");
        drop(holder);
        drop(contender);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_checkpoint_truncate_is_zero_wait_with_snapshot_and_passive_succeeds() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-wal-ckpt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("wal.db");

        let writer = Connection::open(&db_path).expect("open writer");
        writer
            .execute_batch("CREATE TABLE log (id INTEGER PRIMARY KEY, body TEXT);")
            .expect("ddl");
        writer.wal_checkpoint(CheckpointMode::Truncate).expect("initial truncate");

        // Hold a deferred read snapshot so TRUNCATE cannot restart the WAL.
        let reader = Connection::open(&db_path).expect("open reader");
        reader.execute_batch("BEGIN DEFERRED;").expect("begin read");
        let _: Option<i64> = reader
            .query_scalar_optional("SELECT id FROM log LIMIT 1", &[])
            .expect("acquire WAL read mark");

        let payload = "x".repeat(4096);
        for i in 0..8_i64 {
            writer
                .execute("INSERT INTO log VALUES (?, ?)", &[&i, &payload])
                .expect("insert into wal");
        }
        let wal_path = std::path::PathBuf::from(format!("{}-wal", db_path.display()));
        assert!(
            std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0) > 0,
            "writes must land in WAL"
        );

        let passive = writer
            .wal_checkpoint(CheckpointMode::Passive)
            .expect("passive checkpoint");
        assert!(passive.log_frames > 0);

        let started = std::time::Instant::now();
        let truncate_while_pinned = writer
            .wal_checkpoint(CheckpointMode::Truncate)
            .expect("zero-wait truncate returns Ok(busy=true)");
        let elapsed = started.elapsed();
        assert!(
            truncate_while_pinned.busy,
            "TRUNCATE must report busy while reader holds WAL snapshot"
        );
        assert!(
            elapsed < Duration::from_millis(250),
            "zero-wait TRUNCATE waited {elapsed:?} instead of returning immediately"
        );

        let restored_ms: i64 = writer
            .query_scalar("PRAGMA busy_timeout;", &[])
            .expect("busy_timeout");
        assert_eq!(restored_ms, 5_000, "zero-wait guard must restore busy_timeout");

        // Release snapshot -> TRUNCATE now empties the WAL.
        reader.execute_batch("ROLLBACK;").expect("release snapshot");
        drop(reader);
        let truncate_clear = writer
            .wal_checkpoint(CheckpointMode::Truncate)
            .expect("truncate after snapshot release");
        assert!(!truncate_clear.busy, "truncate must complete once snapshot closes");
        assert_eq!(
            std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0),
            0,
            "WAL must be truncated to 0 bytes"
        );

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_on_busy_and_wait_out_busy_bounded_semantics() {
        let mut attempts = 0_u32;
        let ok = retry_on_busy(
            3,
            Duration::from_millis(2),
            |e: &&'static str| *e == "busy",
            |_, _, _, _| {},
            || {
                attempts += 1;
                if attempts < 3 {
                    Err("busy")
                } else {
                    Ok(99_u32)
                }
            },
        );
        assert_eq!(ok.unwrap(), 99);
        assert_eq!(attempts, 3);

        let mut fatal_calls = 0_u32;
        let err: std::result::Result<(), &'static str> = retry_on_busy(
            5,
            Duration::from_millis(50),
            |e| *e == "busy",
            |_, _, _, _| {},
            || {
                fatal_calls += 1;
                Err("fatal")
            },
        );
        assert_eq!(err.unwrap_err(), "fatal");
        assert_eq!(fatal_calls, 1, "non-busy error must not retry");

        let mut wait_calls = 0_u32;
        let waited = wait_out_busy(
            Duration::from_millis(200),
            Duration::from_millis(5),
            |e: &&'static str| *e == "busy",
            |_, _| {},
            || {
                wait_calls += 1;
                if wait_calls < 3 {
                    Err("busy")
                } else {
                    Ok("cleared")
                }
            },
        );
        assert_eq!(waited.unwrap(), "cleared");
        assert_eq!(wait_calls, 3);
    }

    #[test]
    fn sqlx_compat_pool_wal_checkpoint_and_error_classification() {
        use sqlx_compat::{self as sqlx, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-compat-ckpt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("compat.db");

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .into_inner()
            .expect("open compat pool");

        sqlx::raw_sql("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .execute(&pool)
            .into_inner()
            .expect("seed");

        let passive = pool.wal_checkpoint(CheckpointMode::Passive).expect("passive");
        assert!(!passive.busy);

        let truncate = pool.wal_checkpoint(CheckpointMode::Truncate).expect("truncate");
        assert!(!truncate.busy);

        // Verify extended SQLITE_BUSY_SNAPSHOT (517) and SQLITE_CORRUPT (11) classification.
        let busy_snapshot = sqlx::Error::from(Error::Sqlite {
            code: 5,
            extended_code: 517,
            message: "database is locked".to_string(),
        });
        assert!(busy_snapshot.is_busy());
        assert!(!busy_snapshot.is_corrupt());

        let corrupt = sqlx::Error::from(Error::Sqlite {
            code: 11,
            extended_code: 267,
            message: "database disk image is malformed".to_string(),
        });
        assert!(corrupt.is_corrupt());
        assert!(!corrupt.is_busy());

        let _ = pool.close().into_inner();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_writers_snapshot_reader_and_budgeted_guard_make_progress() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-concurrency-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("concurrent.db");

        let setup = Connection::open(&db_path).expect("setup");
        setup
            .execute_batch("CREATE TABLE hits (id INTEGER PRIMARY KEY AUTOINCREMENT, worker INTEGER NOT NULL);")
            .expect("ddl");
        drop(setup);

        let reader = Connection::open(&db_path).expect("open reader");
        reader.execute_batch("BEGIN DEFERRED;").expect("begin read");
        let _: i64 = reader
            .query_scalar("SELECT COUNT(*) FROM hits", &[])
            .expect("pin snapshot");

        let mut workers = Vec::new();
        for worker_id in 0..4_i64 {
            let path = db_path.clone();
            workers.push(std::thread::spawn(move || {
                let conn = OpenOptions::new()
                    .filename(&path)
                    .busy_timeout(Duration::from_millis(500))
                    .busy_retry_policy(
                        BusyRetryPolicy::bounded_reset(8, Duration::from_millis(10))
                            .with_transaction_backoff_unit(Duration::from_millis(15)),
                    )
                    .open()
                    .expect("open worker");
                for _ in 0..10 {
                    conn.transaction(|c| {
                        c.execute("INSERT INTO hits (worker) VALUES (?)", &[&worker_id])?;
                        Ok(())
                    })
                    .expect("worker insert");
                    let ckpt = conn
                        .wal_checkpoint(CheckpointMode::Truncate)
                        .expect("zero-wait truncate under pinned reader");
                    assert!(
                        ckpt.busy || ckpt.log_frames == 0,
                        "pinned snapshot must report busy cleanly instead of failing"
                    );
                }
            }));
        }

        for handle in workers {
            handle.join().expect("worker joined");
        }

        reader.execute_batch("ROLLBACK;").expect("release snapshot");
        drop(reader);

        let verify = Connection::open(&db_path).expect("verify");
        let total: i64 = verify
            .query_scalar("SELECT COUNT(*) FROM hits", &[])
            .expect("total count");
        assert_eq!(total, 40);
        let final_ckpt = verify
            .wal_checkpoint(CheckpointMode::Truncate)
            .expect("final truncate");
        assert!(!final_ckpt.busy);
        drop(verify);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_checkpoint_blocking_reports_busy_when_reader_holds_latest_wal_frame() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-wal-blocking-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("blocking.db");

        let writer = Connection::open(&db_path).expect("open writer");
        writer
            .execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .expect("seed");

        let reader = OpenOptions::new()
            .filename(&db_path)
            .create_if_missing(false)
            .open()
            .expect("open reader");
        reader.execute_batch("BEGIN;").expect("begin");
        let _: i64 = reader.query_scalar("SELECT COUNT(*) FROM t", &[]).expect("read");

        drop(writer);

        let ckpt_conn = OpenOptions::new()
            .filename(&db_path)
            .create_if_missing(false)
            .busy_timeout(Duration::from_millis(100))
            .open()
            .expect("open ckpt");
        let res = ckpt_conn
            .wal_checkpoint_blocking(CheckpointMode::Truncate)
            .expect("ckpt");
        assert!(res.busy, "expected busy=true, got {res:?}");

        reader.execute_batch("ROLLBACK;").expect("rollback");
        drop(reader);
        drop(ckpt_conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_batch_retries_only_contended_statement_without_duplicating_committed_statements() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-batch-stmt-retry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("batch.db");

        let setup = Connection::open(&db_path).expect("setup");
        setup
            .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, tag TEXT NOT NULL);")
            .expect("ddl");
        drop(setup);

        let mut contender = OpenOptions::new()
            .filename(&db_path)
            .busy_timeout(Duration::from_millis(5))
            .busy_retry_policy(BusyRetryPolicy::bounded_reset(8, Duration::from_millis(20)))
            .open()
            .expect("open contender");

        let locker = OpenOptions::new()
            .filename(&db_path)
            .busy_timeout(Duration::from_secs(2))
            .open()
            .expect("open locker");

        let (lock_req_tx, lock_req_rx) = std::sync::mpsc::channel::<()>();
        let (lock_ack_tx, lock_ack_rx) = std::sync::mpsc::channel::<()>();
        let locker_thread = std::thread::spawn(move || {
            lock_req_rx.recv().expect("wait for trigger");
            locker.execute_batch("BEGIN IMMEDIATE;").expect("lock");
            lock_ack_tx.send(()).expect("ack lock");
            std::thread::sleep(Duration::from_millis(55));
            locker.execute_batch("COMMIT;").expect("release lock");
        });

        // Statement 1 commits ('first'). Statement 2 evaluates a read-only recursive CTE
        // before taking the write lock; our progress handler fires once 'first' is in the
        // table and has `locker` hold BEGIN IMMEDIATE so statement 2 hits SQLITE_BUSY and retries.
        let triggered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let triggered_cb = std::sync::Arc::clone(&triggered);
        let db_for_cb = db_path.clone();
        contender.set_progress_handler(2, move || {
            if !triggered_cb.load(std::sync::atomic::Ordering::Acquire) {
                let probe = OpenOptions::new()
                    .filename(&db_for_cb)
                    .read_only(true)
                    .open()
                    .expect("probe");
                let count: i64 = probe
                    .query_scalar("SELECT COUNT(*) FROM items", &[])
                    .expect("count");
                if count == 1 && !triggered_cb.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    lock_req_tx.send(()).expect("signal locker");
                    lock_ack_rx.recv().expect("wait for locker");
                }
            }
            true
        });

        contender
            .execute_batch(
                "INSERT INTO items (tag) VALUES ('first'); \
                 WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM cnt WHERE x < 30) \
                 INSERT INTO items (tag) SELECT 'second' FROM cnt WHERE x = 1;",
            )
            .expect("batch succeeds after statement 2 retry");
        contender.clear_progress_handler();
        locker_thread.join().expect("locker thread");

        assert!(
            triggered.load(std::sync::atomic::Ordering::Acquire),
            "test must have triggered contention between statement 1 and statement 2"
        );
        let tags: Vec<String> = contender
            .query_map("SELECT tag FROM items ORDER BY id", &[], |r| r.try_get(0))
            .expect("read tags");
        assert_eq!(
            tags,
            vec!["first".to_string(), "second".to_string()],
            "committed statement 1 must execute once, never duplicate on statement 2 retry"
        );

        drop(contender);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_checkpoint_passive_and_truncate_are_zero_wait_even_before_pager_init() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-uninit-ckpt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("uninit.db");

        let holder = Connection::open(&db_path).expect("open holder");
        holder
            .execute_batch("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);")
            .expect("ddl");
        // Exclusive locking mode + active write transaction blocks even schema_version reads.
        holder
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN IMMEDIATE; INSERT INTO t VALUES (2);")
            .expect("exclusive lock");

        // Fresh connection that has executed zero statements and has a 5s busy_timeout.
        let fresh = OpenOptions::new()
            .filename(&db_path)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(5))
            .open()
            .expect("open fresh");

        let started_passive = std::time::Instant::now();
        let passive = fresh
            .wal_checkpoint(CheckpointMode::Passive)
            .expect("zero-wait passive init");
        assert!(passive.busy, "expected busy=true under exclusive lock");
        assert!(
            started_passive.elapsed() < Duration::from_millis(120),
            "PASSIVE init probe stalled for {:?}",
            started_passive.elapsed()
        );

        let started_truncate = std::time::Instant::now();
        let truncate = fresh
            .wal_checkpoint(CheckpointMode::Truncate)
            .expect("zero-wait truncate init");
        assert!(truncate.busy, "expected busy=true under exclusive lock");
        assert!(
            started_truncate.elapsed() < Duration::from_millis(120),
            "TRUNCATE init probe stalled for {:?}",
            started_truncate.elapsed()
        );

        holder
            .execute_batch("COMMIT; PRAGMA locking_mode = NORMAL;")
            .expect("release exclusive");
        drop(holder);

        let restored_ms: i64 = fresh
            .query_scalar("PRAGMA busy_timeout;", &[])
            .expect("busy_timeout restored");
        assert_eq!(restored_ms, 5_000);
        drop(fresh);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_order_write_wait_guard_drops_preserve_remaining_deadline_and_restore_base() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-ooo-guards-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("ooo.db");

        let holder = Connection::open(&db_path).expect("open holder");
        holder.execute_batch("CREATE TABLE t (x INTEGER);").expect("ddl");
        holder.execute_batch("BEGIN IMMEDIATE;").expect("hold");

        let contender = OpenOptions::new()
            .filename(&db_path)
            .busy_timeout(Duration::from_secs(5))
            .open()
            .expect("open contender");

        let g1 = contender.bound_write_waits(Duration::from_millis(400));
        let g2 = contender.bound_write_waits(Duration::from_millis(40));
        let active_before = contender.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap();
        assert!(
            (1..=40).contains(&active_before),
            "expected active busy_timeout in 1..=40, got {active_before}"
        );

        // Drop outer g1 BEFORE inner g2: g2's 40ms cap and deadline must stay intact.
        drop(g1);
        let active_after_g1 = contender.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap();
        assert!(
            (1..=40).contains(&active_after_g1),
            "dropping g1 out of order must keep g2's <=40ms ceiling, got {active_after_g1}"
        );
        let started = std::time::Instant::now();
        let err = contender
            .execute_batch("BEGIN IMMEDIATE;")
            .expect_err("must still respect g2's 40ms deadline");
        assert!(err.is_busy());
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "out-of-order drop leaked g1's 400ms / 5s timeout: {:?}",
            started.elapsed()
        );

        // Drop g2 -> base 5000ms must now be restored (not g1's 400ms).
        drop(g2);
        assert_eq!(
            contender.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap(),
            5_000,
            "dropping final guard must restore base 5000ms timeout"
        );

        holder.execute_batch("ROLLBACK;").expect("release");
        drop(holder);
        drop(contender);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pragma_busy_timeout_is_preserved_across_guards_and_checkpoints() {
        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-pragma-bt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("pragma_bt.db");

        let conn = Connection::open(&db_path).expect("open");
        conn.execute_batch("CREATE TABLE t (x INTEGER); PRAGMA busy_timeout = 73;")
            .expect("set pragma busy_timeout");

        conn.wal_checkpoint(CheckpointMode::Truncate)
            .expect("truncate");
        assert_eq!(
            conn.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap(),
            73,
            "wal_checkpoint must preserve PRAGMA-configured 73ms busy_timeout"
        );

        conn.with_write_wait_budget(Duration::from_millis(25), |c| {
            let active = c.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap();
            assert!(
                (1..=25).contains(&active),
                "expected active busy_timeout in 1..=25, got {active}"
            );
        });
        assert_eq!(
            conn.query_scalar::<i64>("PRAGMA busy_timeout;", &[]).unwrap(),
            73,
            "WriteWaitGuard must restore PRAGMA-configured 73ms busy_timeout"
        );

        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sqlx_compat_bound_write_waits_and_with_write_wait_budget_allow_mutable_queries() {
        use sqlx_compat::{
            self as sqlx, ConnectOptions as _, SqliteConnectOptions, SqliteJournalMode,
        };

        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-compat-budget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("compat_budget.db");

        let holder = Connection::open(&db_path).expect("open holder");
        holder.execute_batch("CREATE TABLE t (x INTEGER);").expect("ddl");
        holder.execute_batch("BEGIN IMMEDIATE;").expect("hold");

        let mut contender = SqliteConnectOptions::new()
            .filename(&db_path)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5))
            .connect()
            .into_inner()
            .expect("open contender");

        let started = std::time::Instant::now();
        {
            let mut guarded = contender.bound_write_waits(Duration::from_millis(40));
            let err = sqlx::query("INSERT INTO t VALUES (1)")
                .execute(&mut *guarded)
                .into_inner()
                .expect_err("must fail busy inside budget");
            assert!(err.is_busy(), "expected busy error, got {err}");
        }
        assert!(started.elapsed() < Duration::from_millis(400));

        let restored: i64 = contender.with_write_wait_budget(Duration::from_millis(30), |c| {
            let active: i64 = sqlx::query_scalar("PRAGMA busy_timeout;")
                .fetch_one(&mut *c)
                .into_inner()
                .expect("read active");
            assert!(
                (1..=30).contains(&active),
                "expected active busy_timeout in 1..=30, got {active}"
            );
            active
        });
        assert!((1..=30).contains(&restored));
        let after: i64 = sqlx::query_scalar("PRAGMA busy_timeout;")
            .fetch_one(&mut contender)
            .into_inner()
            .expect("read after");
        assert_eq!(after, 5_000);

        holder.execute_batch("ROLLBACK;").expect("release");
        drop(holder);
        drop(contender);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_out_busy_never_runs_attempt_after_sleep_overshoots_deadline() {
        let budget = Duration::from_millis(15);
        let started = std::time::Instant::now();
        let mut call_offsets = Vec::new();
        let err: std::result::Result<(), &'static str> = wait_out_busy(
            budget,
            Duration::from_millis(25),
            |e| *e == "busy",
            |_, _| {},
            || {
                call_offsets.push(started.elapsed());
                Err("busy")
            },
        );
        assert_eq!(err.unwrap_err(), "busy");
        assert_eq!(
            call_offsets.len(),
            1,
            "after sleeping to deadline, wait_out_busy must not launch a post-deadline attempt: {call_offsets:?}"
        );
    }

    #[test]
    fn dropping_pool_without_close_releases_all_idle_handles() {
        for lazy in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "automater-sqlite-pool-drop-{}-{lazy}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let options = OpenOptions::new()
                .filename(dir.join("pool.db"))
                .create_if_missing(true)
                .journal_mode(JournalMode::Wal);
            let pool = if lazy {
                Pool::connect_lazy_with(options, 2, Duration::from_secs(1))
            } else {
                Pool::connect_with(options, 2, Duration::from_secs(1)).unwrap()
            };
            let writer = pool.acquire().unwrap();
            let reader = pool.try_acquire().unwrap();
            writer.execute_batch("CREATE TABLE t (n INTEGER);").unwrap();
            assert_eq!(reader.query_scalar::<i64>("SELECT count(*) FROM t", &[]).unwrap(), 0);
            drop((writer, reader));
            let wal = dir.join("pool.db-wal");
            assert!(wal.exists(), "idle connections keep the WAL open");
            drop(pool);
            // SQLite deletes the WAL only when the last native handle closes.
            assert!(!wal.exists(), "an idle handle outlived the last pool owner");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn busy_close_keeps_live_handle_until_statement_finalized_and_close_retried() {
        for explicit in [false, true] {
            let pool = Pool::connect_with(OpenOptions::new().in_memory(), 1, Duration::from_secs(1))
                .unwrap();
            let conn = pool.acquire().unwrap().detach();
            // A raw statement, unlike Statement<'_>, can outlive its connection wrapper.
            let stmt = conn.prepare_raw_owned("SELECT 1", &[]).unwrap();
            if explicit {
                assert_eq!(conn.close().unwrap_err().primary_code(), Some(libsqlite3_sys::SQLITE_BUSY));
            } else {
                drop(conn);
            }
            for _ in 0..2 {
                let err = pool.close_and_drain(Duration::from_secs(1)).unwrap_err();
                assert_eq!(err.primary_code(), Some(libsqlite3_sys::SQLITE_BUSY));
            }
            drop(stmt);
            pool.close_and_drain(Duration::from_secs(1)).expect("retry physical close");
        }
    }

    #[test]
    fn pool_close_and_drain_waits_for_active_connections_and_times_out_when_pinned() {
        let pool = Pool::connect_with(OpenOptions::new().in_memory(), 2, Duration::from_secs(1))
            .expect("pool");
        let conn = pool.acquire().expect("acquire");
        let err = pool
            .close_and_drain(Duration::from_millis(40))
            .expect_err("pinned connection must prevent drain");
        assert!(matches!(err, Error::PoolTimedOut));

        let pool2 = Pool::connect_with(OpenOptions::new().in_memory(), 2, Duration::from_secs(1))
            .expect("pool2");
        let conn2 = pool2.acquire().expect("acquire2");
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(35));
            drop(conn2);
        });
        pool2
            .close_and_drain(Duration::from_secs(1))
            .expect("drain succeeds once connection drops");
        handle.join().expect("join");
        drop(conn);
    }

    #[test]
    fn pool_close_and_drain_waits_for_detached_connection_physical_close() {
        let pool = Pool::connect_with(OpenOptions::new().in_memory(), 2, Duration::from_secs(1))
            .expect("pool");
        let detached = pool.acquire().expect("acquire").detach();
        // `checked_out` is now 0, yet the physical SQLite handle is still alive.
        let err = pool
            .close_and_drain(Duration::from_millis(45))
            .expect_err("detached open connection must still block close_and_drain");
        assert!(matches!(err, Error::PoolTimedOut));

        let started = std::time::Instant::now();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(55));
            detached.close().expect("close detached handle");
        });
        pool.close_and_drain(Duration::from_secs(2))
            .expect("close_and_drain must succeed once detached handle closes");
        assert!(
            started.elapsed() >= Duration::from_millis(45),
            "close_and_drain returned prematurely before physical close: {:?}",
            started.elapsed()
        );
        closer.join().expect("join");
    }

    #[test]
    fn prepare_and_raw_streaming_enforce_expired_write_budget_immediately() {
        use sqlx_compat::{
            self as sqlx, ConnectOptions as _, SqliteConnectOptions, SqliteJournalMode,
        };
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct NoopWake;
        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
        }

        let dir = std::env::temp_dir().join(format!(
            "automater-sqlite-raw-budget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("raw_budget.db");

        let holder = Connection::open_with(
            &OpenOptions::new()
                .filename(&db_path)
                .create_if_missing(true)
                .journal_mode(JournalMode::Delete),
        )
        .expect("open holder");
        holder.execute_batch("CREATE TABLE t (x INTEGER);").expect("ddl");

        let contender = Connection::open_with(
            &OpenOptions::new()
                .filename(&db_path)
                .busy_timeout(Duration::from_secs(2)),
        )
        .expect("open contender");

        let mut compat_contender = SqliteConnectOptions::new()
            .filename(&db_path)
            .busy_timeout(Duration::from_secs(2))
            .journal_mode(SqliteJournalMode::Delete)
            .connect()
            .into_inner()
            .expect("open compat contender");

        holder.execute_batch("BEGIN EXCLUSIVE;").expect("hold exclusive lock");

        let _guard = contender.bound_write_waits(Duration::from_millis(15));
        std::thread::sleep(Duration::from_millis(25));

        // 1. Direct Connection::prepare under expired budget must fail immediately (<< 2s).
        let t_prep = std::time::Instant::now();
        let err = contender
            .prepare("INSERT INTO t VALUES (1)")
            .err()
            .expect("prepare under exclusive lock + expired budget must fail busy");
        assert!(err.is_busy(), "expected busy error from prepare, got {err}");
        assert!(
            t_prep.elapsed() < Duration::from_millis(300),
            "prepare slept past expired budget: {:?}",
            t_prep.elapsed()
        );

        // 2. prepare_raw_owned + RawStatement::next_row_on under expired budget must fail immediately.
        {
            let mut guarded = compat_contender.bound_write_waits(Duration::from_millis(15));
            std::thread::sleep(Duration::from_millis(25));

            let t_stream = std::time::Instant::now();
            let mut stream = sqlx::query("SELECT x FROM t").fetch(&mut *guarded);
            let waker = Waker::from(Arc::new(NoopWake));
            let mut cx = Context::from_waker(&waker);
            match stream.poll_next(&mut cx) {
                Poll::Ready(Some(Err(err))) => {
                    assert!(err.is_busy(), "expected busy error from fetch stream, got {err}");
                }
                other => panic!(
                    "expected immediate Ready(Some(Err(busy))), got {}",
                    match other {
                        Poll::Pending => "Pending",
                        Poll::Ready(None) => "Ready(None)",
                        Poll::Ready(Some(Ok(_))) => "Ready(Some(Ok))",
                        Poll::Ready(Some(Err(_))) => unreachable!(),
                    }
                ),
            }
            assert!(
                t_stream.elapsed() < Duration::from_millis(300),
                "raw fetch stream slept past expired budget: {:?}",
                t_stream.elapsed()
            );
        }

        drop(_guard);
        holder.execute_batch("ROLLBACK;").expect("release");
        drop(holder);
        drop(contender);
        drop(compat_contender);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
