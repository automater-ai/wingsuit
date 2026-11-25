// SPDX-License-Identifier: MPL-2.0
//! The computer-owned Automater look: Mini's bounded read of the report Core
//! publishes beside the shared discovery files (`appearance.json`, Core's
//! `APPEARANCE_REPORT_FILE` in its core-control module). Core is the only
//! writer; Mini never writes it and never opens the daemon socket — a report
//! is the LAST look Core saved on this computer, not proof that a Core is
//! running or installed. One read per command call (boot, the Appearance
//! page, the opt-in flip): no timers, no watching, no reads per state event.

use automater_dictation::owner_lock::SharedPaths;
use serde::Serialize;
use std::{fs, io::Read};

/// Core's `APPEARANCE_REPORT_FILE`; the names must stay in lockstep.
pub const APPEARANCE_REPORT_FILE: &str = "appearance.json";
/// The report Core writes is a few hundred bytes. Anything bigger is not a
/// report, and Mini must not read arbitrary amounts on the webview's behalf.
const MAX_REPORT_BYTES: u64 = 16 * 1024;

/// The fixed native command exposes only the three documented appearance fields.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum SharedLookRead {
    /// No report on this computer: Core never saved one here.
    Missing,
    /// A file is there, but it is not a readable report.
    Invalid,
    /// A parsed report (the shared parser may still reject it).
    Report { report: serde_json::Value },
}

/// One bounded read across the shared dirs, primary first, legacy second —
/// the same resolver every other shared file uses (`paths.rs`).
pub fn read_report(shared: &SharedPaths) -> SharedLookRead {
    for directory in &shared.read_dirs {
        let path = directory.join(APPEARANCE_REPORT_FILE);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_REPORT_BYTES => return read_file(&path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return SharedLookRead::Invalid,
        }
    }
    SharedLookRead::Missing
}

fn read_file(path: &std::path::Path) -> SharedLookRead {
    let Ok(mut file) = fs::File::open(path) else {
        return SharedLookRead::Invalid;
    };
    let mut bytes = Vec::new();
    if file.by_ref().take(MAX_REPORT_BYTES + 1).read_to_end(&mut bytes).is_err() {
        return SharedLookRead::Invalid;
    }
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return SharedLookRead::Invalid;
    }
    let Ok(report) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return SharedLookRead::Invalid;
    };
    let mode = report.get("mode").and_then(serde_json::Value::as_str);
    let accent = report.get("accent").and_then(serde_json::Value::as_str);
    if report.get("version").and_then(serde_json::Value::as_u64) != Some(1)
        || !matches!(mode, Some("system" | "light" | "dark"))
        || !matches!(accent, Some("blue" | "green" | "purple" | "orange" | "pink" | "teal" | "steel" | "bronze"))
    {
        return SharedLookRead::Invalid;
    }
    SharedLookRead::Report { report: serde_json::json!({ "version": 1, "mode": mode, "accent": accent }) }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use std::path::PathBuf;

    fn paths(primary: &PathBuf, legacy: Option<PathBuf>) -> SharedPaths {
        let mut read_dirs = vec![primary.clone()];
        read_dirs.extend(legacy);
        SharedPaths { write_dir: primary.clone(), read_dirs }
    }

    #[test]
    fn a_valid_report_reads_with_the_extra_keys_core_may_add() {
        let scratch = Scratch::new("shared-look-valid");
        let primary = scratch.0.join("shared");
        fs::create_dir_all(&primary).expect("dir");
        fs::write(
            primary.join(APPEARANCE_REPORT_FILE),
            "{\n  \"version\": 1,\n  \"mode\": \"light\",\n  \"accent\": \"teal\",\n  \"updatedAt\": 1770000000\n}\n",
        )
        .expect("write");
        assert_eq!(
            read_report(&paths(&primary, None)),
            SharedLookRead::Report {
                report: serde_json::json!({
                    "version": 1, "mode": "light", "accent": "teal"
                })
            }
        );
    }

    #[test]
    fn the_primary_dir_masks_the_legacy_one_and_stands_alone() {
        let scratch = Scratch::new("shared-look-order");
        let primary = scratch.0.join("shared");
        let legacy = scratch.0.join("legacy");
        fs::create_dir_all(&primary).expect("dir");
        fs::create_dir_all(&legacy).expect("dir");
        fs::write(legacy.join(APPEARANCE_REPORT_FILE), r#"{"version":1,"mode":"dark","accent":"bronze"}"#).expect("legacy");
        fs::write(primary.join(APPEARANCE_REPORT_FILE), r#"{"version":1,"mode":"system","accent":"pink"}"#).expect("primary");
        assert_eq!(
            read_report(&paths(&primary, Some(legacy.clone()))),
            SharedLookRead::Report { report: serde_json::json!({"version":1,"mode":"system","accent":"pink"}) }
        );

        // Without a primary report the legacy one is still read.
        fs::remove_file(primary.join(APPEARANCE_REPORT_FILE)).expect("remove");
        assert_eq!(
            read_report(&paths(&primary, Some(legacy))),
            SharedLookRead::Report { report: serde_json::json!({"version":1,"mode":"dark","accent":"bronze"}) }
        );
    }

    #[test]
    fn no_report_anywhere_is_missing() {
        let scratch = Scratch::new("shared-look-missing");
        let primary = scratch.0.join("shared");
        let legacy = scratch.0.join("legacy");
        fs::create_dir_all(&primary).expect("dir");
        // A differently named file never stands in for the report.
        fs::write(primary.join("appearance.json.bak"), "{}").expect("decoy");
        assert_eq!(read_report(&paths(&primary, Some(legacy))), SharedLookRead::Missing);

        // The dirs not existing at all (no Core, first run) is missing too.
        assert_eq!(read_report(&paths(&scratch.0.join("none"), None)), SharedLookRead::Missing);
    }

    #[test]
    fn garbage_empty_and_oversized_files_are_invalid() {
        let scratch = Scratch::new("shared-look-invalid");
        let primary = scratch.0.join("shared");
        fs::create_dir_all(&primary).expect("dir");
        let at = |bytes: &str| {
            fs::write(primary.join(APPEARANCE_REPORT_FILE), bytes).expect("write");
            read_report(&paths(&primary, None))
        };
        assert_eq!(at("not json at all"), SharedLookRead::Invalid);
        assert_eq!(at(""), SharedLookRead::Invalid);
        assert_eq!(at("{"), SharedLookRead::Invalid);
        // Only the public report fields may cross the native boundary.
        assert_eq!(at("42"), SharedLookRead::Invalid);
        // Oversized: well past the 16 KiB bound a real report never reaches.
        fs::write(primary.join(APPEARANCE_REPORT_FILE), "x".repeat(64 * 1024)).expect("write");
        assert_eq!(read_report(&paths(&primary, None)), SharedLookRead::Invalid);
    }
}
