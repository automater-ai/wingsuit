// SPDX-License-Identifier: Apache-2.0
//! Durable dictation history — EVERY generation, append-only JSONL.
//!
//! The webview's localStorage "Recent dictation" list is a small session UI;
//! this file is the never-lose record (Handy parity: transcripts survive
//! restarts and webview resets). One JSON object per line at
//! `<app_data_dir>/dictation-history.jsonl`; when the file passes the size cap
//! it rotates once to `.1` (older history ages out — this is a dictation log,
//! not an archive).

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
use automater_json::json;
use automater_json::Value;
use automater_std::err::{self as anyhow, Context, Result};

const HISTORY_FILE: &str = "dictation-history.jsonl";
const ROTATE_BYTES: u64 = 5 * 1024 * 1024;
/// Dictations frequently contain credentials/2FA codes: the rotated slot ages
/// out by time as well as size (S13) — a quiet machine must not keep a
/// months-old `.1` around just because the live file never filled.
const ROTATION_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_ENTRY_BYTES: usize = 16 * 1024;
const MAX_READ_LIMIT: usize = 200;

pub fn history_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(HISTORY_FILE)
}

/// Dictation text is secret-class: the ledgers are 0600 on unix (Windows relies
/// on the per-user profile ACL).
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn rotation_is_stale(rotated: &Path) -> bool {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return false;
    };
    let Ok(modified) = fs::metadata(rotated).and_then(|meta| meta.modified()) else {
        return false;
    };
    let Ok(age) = modified.duration_since(UNIX_EPOCH) else {
        return false;
    };
    now.as_secs().saturating_sub(age.as_secs()) > ROTATION_MAX_AGE_SECS
}

/// Durable wipe used by sign-out (S13): removes the live ledger and its
/// rotation. The webview's localStorage copy is cleared JS-side.
pub fn wipe_history(app_data_dir: &Path) -> Result<()> {
    let rotated = app_data_dir.join(format!("{HISTORY_FILE}.1"));
    let _ = fs::remove_file(history_path(app_data_dir));
    let _ = fs::remove_file(&rotated);
    Ok(())
}

/// Append one entry (any JSON object; caller owns the schema). Oversized
/// entries are rejected rather than truncated so the file stays line-parseable.
pub fn append_entry(app_data_dir: &Path, entry: &Value) -> Result<()> {
    if !entry.is_object() {
        anyhow::bail!("dictation history entries must be JSON objects");
    }
    let line = automater_json::to_string(entry).context("serialize dictation history entry")?;
    if line.len() > MAX_ENTRY_BYTES {
        anyhow::bail!("dictation history entry exceeds {MAX_ENTRY_BYTES} bytes");
    }
    fs::create_dir_all(app_data_dir).context("create app data dir")?;
    let path = history_path(app_data_dir);
    let rotated = app_data_dir.join(format!("{HISTORY_FILE}.1"));
    if rotation_is_stale(&rotated) {
        let _ = fs::remove_file(&rotated);
    }
    if fs::metadata(&path)
        .map(|meta| meta.len() > ROTATE_BYTES)
        .unwrap_or(false)
    {
        // Single-slot rotation: newest 5 MB live, previous 5 MB in `.1`.
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&path, &rotated);
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    restrict_permissions(&path);
    file.write_all(line.as_bytes())
        .context("append dictation history entry")?;
    file.write_all(b"\n")
        .context("terminate dictation history entry")?;
    Ok(())
}

/// Newest-first tail of the history (malformed lines are skipped, not fatal).
pub fn read_recent(app_data_dir: &Path, limit: usize) -> Vec<Value> {
    let limit = limit.clamp(1, MAX_READ_LIMIT);
    let raw = fs::read_to_string(history_path(app_data_dir)).unwrap_or_default();
    let mut entries: Vec<Value> = raw
        .lines()
        .rev()
        .filter_map(|line| automater_json::from_str::<Value>(line).ok())
        .filter(|value| value.is_object())
        .take(limit)
        .collect();
    if entries.len() < limit {
        // Top up from the rotated file so a fresh rotation doesn't blank the UI.
        let rotated =
            fs::read_to_string(app_data_dir.join(format!("{HISTORY_FILE}.1"))).unwrap_or_default();
        entries.extend(
            rotated
                .lines()
                .rev()
                .filter_map(|line| automater_json::from_str::<Value>(line).ok())
                .filter(|value| value.is_object())
                .take(limit - entries.len()),
        );
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEMP_DIR_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        // Counter suffix: the old thread-name-LENGTH scheme collided between
        // tests with same-length names running concurrently.
        let dir = std::env::temp_dir().join(format!(
            "automater-voice-history-{}-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t").len(),
            TEMP_DIR_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// Linux procfs only. A missing `/proc` must fail the test, not look like
    /// zero descriptors, and the count is this history file alone so parallel
    /// tests cannot hide a leak or cause a false failure.
    #[cfg(target_os = "linux")]
    #[test]
    fn repeated_appends_do_not_leak_file_descriptors() {
        let dir = temp_dir();
        let history = history_path(&dir);
        let open_history_fds = || {
            let entries =
                fs::read_dir("/proc/self/fd").expect("linux procfs /proc/self/fd must be readable");
            let mut pointing_at_history = 0usize;
            for entry in entries {
                let entry = entry.expect("read /proc/self/fd entry");
                let Ok(target) = fs::read_link(entry.path()) else {
                    // The fd can close between readdir and readlink.
                    continue;
                };
                if target == history {
                    pointing_at_history += 1;
                }
            }
            pointing_at_history
        };
        assert_eq!(
            open_history_fds(),
            0,
            "history file was already open before appends"
        );
        for index in 0..200 {
            append_entry(&dir, &json!({ "n": index, "text": "soak chunk" })).expect("append");
        }
        let _ = read_recent(&dir, 20);
        assert_eq!(
            open_history_fds(),
            0,
            "dictation history left the temp history file open"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_then_read_returns_newest_first() {
        let dir = temp_dir();
        for index in 0..5 {
            append_entry(&dir, &json!({ "n": index })).expect("append");
        }
        let recent = read_recent(&dir, 3);
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0]["n"], 4);
        assert_eq!(recent[2]["n"], 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_objects_and_oversized_entries() {
        let dir = temp_dir();
        assert!(append_entry(&dir, &json!("nope")).is_err());
        let huge = json!({ "text": "x".repeat(MAX_ENTRY_BYTES) });
        assert!(append_entry(&dir, &huge).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_keeps_reading_older_entries() {
        let dir = temp_dir();
        append_entry(&dir, &json!({ "n": "old" })).expect("append");
        // Force rotation by making the live file oversized on disk.
        let path = history_path(&dir);
        let padding = "p".repeat((ROTATE_BYTES as usize) + 16);
        fs::write(
            &path,
            format!("{{\"n\":\"old\"}}\n{{\"pad\":\"{padding}\"}}\n"),
        )
        .expect("write oversized history");
        append_entry(&dir, &json!({ "n": "new" })).expect("append after rotate");
        let recent = read_recent(&dir, 5);
        assert_eq!(recent[0]["n"], "new");
        // The rotated file still contributes the old entry.
        assert!(recent.iter().any(|entry| entry["n"] == "old"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_skips_malformed_lines() {
        let dir = temp_dir();
        fs::write(history_path(&dir), "{not-json\n{\"ok\":1}\n").expect("write");
        let recent = read_recent(&dir, 5);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0]["ok"], 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wipe_removes_live_and_rotated_ledgers() {
        let dir = temp_dir();
        append_entry(&dir, &json!({ "n": 1 })).expect("append");
        let rotated = dir.join(format!("{HISTORY_FILE}.1"));
        fs::write(&rotated, "{\"n\":\"old\"}\n").expect("write rotated");
        wipe_history(&dir).expect("wipe");
        assert!(!history_path(&dir).exists());
        assert!(!rotated.exists());
        assert!(read_recent(&dir, 5).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_rotation_ages_out_on_append() {
        let dir = temp_dir();
        let rotated = dir.join(format!("{HISTORY_FILE}.1"));
        fs::write(&rotated, "{\"n\":\"ancient\"}\n").expect("write rotated");
        // mtime backdated beyond the age cap → the next append drops it.
        let stale = std::time::SystemTime::now()
            - std::time::Duration::from_secs(ROTATION_MAX_AGE_SECS + 60 * 60);
        let _ = fs::File::options()
            .write(true)
            .open(&rotated)
            .and_then(|file| file.set_modified(stale));
        append_entry(&dir, &json!({ "n": "new" })).expect("append");
        assert!(!rotated.exists());
        assert!(!read_recent(&dir, 5)
            .iter()
            .any(|entry| entry["n"] == "ancient"));
        let _ = fs::remove_dir_all(&dir);
    }
}
