// SPDX-License-Identifier: Apache-2.0
//! `wingsuit-owner.lock` seat arbitration between **Automater Mini**,
//! **Automater Lite**, and **Automater Desktop**.
//!
//! Mirrors `dictation-owner.lock` & `presence.rs`:
//! - Only one app owns the active Wingsuit hotkey & local screen-control seat.
//! - **Lite / Core (rank 2) and Desktop (rank 2) outrank Mini (rank 1).**
//! - Manual user `takeover` is sticky for the current run.

use automater_std::err::{Context, Result};
use automater_json::{JsonDeserialize, JsonSerialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const WINGSUIT_OWNER_LOCK_FILE: &str = "wingsuit-owner.lock";
/// Shared preference file written alongside `dictation-owner.lock` and
/// `wingsuit-owner.lock` so Automater Lite / Core / Desktop know when the user
/// has opted into `"mini"` always owning the global dictation & Wingsuit seats.
pub const SHORTCUT_OWNER_PREF_FILE: &str = "shortcut-owner.json";
pub const DEFAULT_STALE_TIMEOUT_MS: u64 = 30_000;

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
struct ShortcutOwnerPrefFile {
    pub version: u8,
    pub preferred: String,
}

/// Reads `<shared_dir>/shortcut-owner.json` (`"mini"` or `"auto"`).
/// Missing, unreadable, or unknown files return `None` cleanly.
pub fn read_shortcut_owner_preference(shared_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(shared_dir.join(SHORTCUT_OWNER_PREF_FILE)).ok()?;
    let parsed: ShortcutOwnerPrefFile = automater_json::from_str(&raw).ok()?;
    match parsed.preferred.trim().to_ascii_lowercase().as_str() {
        "mini" => Some("mini".to_string()),
        "auto" => Some("auto".to_string()),
        _ => None,
    }
}

/// True when `<shared_dir>/shortcut-owner.json` explicitly designates Automater Mini
/// as the persistent preferred owner for dictation & Wingsuit shortcuts.
pub fn mini_is_preferred_shortcut_owner(shared_dir: &Path) -> bool {
    read_shortcut_owner_preference(shared_dir).as_deref() == Some("mini")
}

/// Atomically writes `{"version":1,"preferred":"mini"|"auto"}` to
/// `<shared_dir>/shortcut-owner.json`.
pub fn write_shortcut_owner_preference(shared_dir: &Path, preferred: &str) -> Result<()> {
    let normalized = match preferred.trim().to_ascii_lowercase().as_str() {
        "mini" => "mini",
        _ => "auto",
    };
    fs::create_dir_all(shared_dir)
        .with_context(|| format!("creating {}", shared_dir.display()))?;
    let path = shared_dir.join(SHORTCUT_OWNER_PREF_FILE);
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let payload = ShortcutOwnerPrefFile {
        version: 1,
        preferred: normalized.to_string(),
    };
    fs::write(&tmp, automater_json::to_vec_pretty(&payload)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum WingsuitOwner {
    ThisApp,
    Foreign,
    None,
    Ambiguous,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct WingsuitOwnerLock {
    pub version: u8,
    pub app_id: String,
    pub owner_label: String,
    pub rank: u8,
    pub pid: u32,
    pub heartbeat_ms: u64,
    pub stale_timeout_ms: u64,
    pub manual_takeover: bool,
}

impl WingsuitOwnerLock {
    pub fn is_stale(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.heartbeat_ms) > self.stale_timeout_ms
    }
}

pub struct WingsuitSeatArbiter {
    lock_path: PathBuf,
    app_id: String,
    owner_label: String,
    rank: u8,
    pid: u32,
}

impl WingsuitSeatArbiter {
    pub fn new(
        shared_dir: &Path,
        app_id: impl Into<String>,
        owner_label: impl Into<String>,
        rank: u8,
        pid: u32,
    ) -> Self {
        Self {
            lock_path: shared_dir.join(WINGSUIT_OWNER_LOCK_FILE),
            app_id: app_id.into(),
            owner_label: owner_label.into(),
            rank,
            pid,
        }
    }

    pub fn read_lock(&self) -> Result<Option<WingsuitOwnerLock>> {
        if !self.lock_path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&self.lock_path)
            .with_context(|| format!("reading {}", self.lock_path.display()))?;
        let parsed: WingsuitOwnerLock = automater_json::from_str(&raw)?;
        Ok(Some(parsed))
    }

    pub fn current_owner(&self, now_ms: u64) -> (WingsuitOwner, Option<WingsuitOwnerLock>) {
        // Check the active turn, independently of the preferred shortcut host.
        if let Some(live) = crate::session::controls_screen() {
            return (if live { WingsuitOwner::ThisApp } else { WingsuitOwner::Ambiguous }, None);
        }
        if crate::session::available() {
            return (WingsuitOwner::None, None);
        }
        match self.read_lock() {
            Ok(None) => (WingsuitOwner::None, None),
            Ok(Some(lock)) if lock.is_stale(now_ms) => (WingsuitOwner::None, Some(lock)),
            Ok(Some(lock)) if lock.app_id == self.app_id && lock.pid == self.pid => {
                (WingsuitOwner::ThisApp, Some(lock))
            }
            Ok(Some(lock)) => (WingsuitOwner::Foreign, Some(lock)),
            Err(_) => (WingsuitOwner::Ambiguous, None),
        }
    }

    /// Claims the seat if free, stale, already ours, higher rank than a non-takeover
    /// foreign holder, or when `manual_takeover` is explicitly requested by the user.
    /// Respects `<shared_dir>/shortcut-owner.json` (`preferred: "mini"`): non-Mini
    /// apps step aside automatically unless explicitly taking over, while Mini
    /// marks its lock `manualTakeover: true` so older Lite builds stand aside too.
    pub fn try_claim(&self, now_ms: u64, manual_takeover: bool) -> Result<bool> {
        if crate::session::available() {
            // Core arbitrates each actual turn. Never rewrite another app's shortcut.
            return Ok(false);
        }
        let mini_preferred = self
            .lock_path
            .parent()
            .is_some_and(mini_is_preferred_shortcut_owner);
        if !manual_takeover && mini_preferred && self.app_id != "ai.automater.mini" {
            return Ok(false);
        }
        let effective_takeover =
            manual_takeover || (mini_preferred && self.app_id == "ai.automater.mini");
        let can_claim = match self.current_owner(now_ms) {
            (WingsuitOwner::None | WingsuitOwner::ThisApp, _) => true,
            (WingsuitOwner::Foreign, Some(foreign)) => {
                effective_takeover
                    || foreign.app_id == self.app_id
                    || (!foreign.manual_takeover && self.rank > foreign.rank)
            }
            (WingsuitOwner::Foreign, None) | (WingsuitOwner::Ambiguous, _) => effective_takeover,
        };
        if !can_claim {
            return Ok(false);
        }
        if let Some(parent) = self.lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = WingsuitOwnerLock {
            version: 1,
            app_id: self.app_id.clone(),
            owner_label: self.owner_label.clone(),
            rank: self.rank,
            pid: self.pid,
            heartbeat_ms: now_ms,
            stale_timeout_ms: DEFAULT_STALE_TIMEOUT_MS,
            manual_takeover: effective_takeover,
        };
        let tmp = self.lock_path.with_extension(format!("tmp.{}", self.pid));
        fs::write(&tmp, automater_json::to_vec_pretty(&lock)?)?;
        fs::rename(&tmp, &self.lock_path)?;
        Ok(true)
    }

    pub fn release(&self, now_ms: u64) -> Result<()> {
        // The process holding a Core turn might not own the legacy file.
        if self.read_lock()?.is_some_and(|lock| {
            !lock.is_stale(now_ms) && lock.app_id == self.app_id && lock.pid == self.pid
        }) {
            let _ = fs::remove_file(&self.lock_path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lite_outranks_mini_unless_manual_takeover() {
        let dir = std::env::temp_dir().join(format!("wingsuit-seat-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mini = WingsuitSeatArbiter::new(&dir, "ai.automater.mini", "Automater Mini", 1, 100);
        let lite = WingsuitSeatArbiter::new(&dir, "test.lite", "Automater Lite", 2, 200);

        assert!(mini.try_claim(1_000, false).unwrap());
        assert_eq!(mini.current_owner(1_000).0, WingsuitOwner::ThisApp);

        // Lite outranks Mini and claims the seat cleanly.
        assert!(lite.try_claim(2_000, false).unwrap());
        assert_eq!(mini.current_owner(2_000).0, WingsuitOwner::Foreign);

        // Mini yields automatically on normal poll, but honors explicit manual Take over.
        assert!(!mini.try_claim(3_000, false).unwrap());
        assert!(mini.try_claim(3_000, true).unwrap());
        assert_eq!(mini.current_owner(3_000).0, WingsuitOwner::ThisApp);

        // Same app restarting with a new PID immediately reclaims its own seat instead of showing self-standby.
        let mini_restarted = WingsuitSeatArbiter::new(&dir, "ai.automater.mini", "Automater Mini", 1, 101);
        assert!(mini_restarted.try_claim(4_000, false).unwrap());
        assert_eq!(mini_restarted.current_owner(4_000).0, WingsuitOwner::ThisApp);

        // When shortcut-owner.json prefers "mini", Lite stands aside automatically and Mini claims with manualTakeover: true.
        write_shortcut_owner_preference(&dir, "mini").unwrap();
        assert!(mini_is_preferred_shortcut_owner(&dir));
        assert!(!lite.try_claim(5_000, false).unwrap());
        assert!(mini_restarted.try_claim(5_000, false).unwrap());
        let lock = mini_restarted.read_lock().unwrap().expect("mini lock");
        assert_eq!(lock.app_id, "ai.automater.mini");
        assert!(lock.manual_takeover);
        let _ = fs::remove_dir_all(&dir);
    }
}
