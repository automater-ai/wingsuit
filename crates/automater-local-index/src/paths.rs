// SPDX-License-Identifier: MIT
//! Cross-platform index/config paths and injectable environment lookup for
//! deterministic testing without touching the host user's real home.

use crate::types::{IndexConfig, IndexError, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const INDEX_DIR_NAME: &str = "automater-recall";
pub const DOT_INDEX_DIR_NAME: &str = ".automater-recall";
pub const INDEX_FILE_NAME: &str = "index.db";
pub const CONFIG_FILE_NAME: &str = "config.json";
pub const RECALL_DIR_ENV: &str = "AUTOMATER_RECALL_DIR";
pub const RECALL_HOME_ENV: &str = "AUTOMATER_RECALL_HOME";

/// Snapshot of environment paths used for discovery and default DB location.
#[derive(Clone, Debug, Default)]
pub struct IndexEnv {
    pub home: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub vars: BTreeMap<String, String>,
    pub is_windows: bool,
}

impl IndexEnv {
    pub fn from_process() -> Self {
        let mut vars = BTreeMap::new();
        for key in [
            RECALL_DIR_ENV,
            RECALL_HOME_ENV,
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "CODEX_SESSIONS_DIR",
            "GEMINI_DIR",
            "GROK_DIR",
            "GROK_BOT_DIR",
            "XDG_DATA_HOME",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            if let Ok(value) = std::env::var(key) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    vars.insert(key.to_string(), trimmed.to_string());
                }
            }
        }
        let (home, app_data, local_app_data) = if let Some(override_home) = vars.get(RECALL_HOME_ENV)
        {
            let h = PathBuf::from(override_home);
            let app = h.join("AppData").join("Roaming");
            let local = h.join("AppData").join("Local");
            (Some(h), Some(app), Some(local))
        } else {
            let home = vars
                .get("USERPROFILE")
                .filter(|_| cfg!(windows))
                .or_else(|| vars.get("HOME"))
                .or_else(|| vars.get("USERPROFILE"))
                .map(PathBuf::from);
            let app_data = vars.get("APPDATA").map(PathBuf::from);
            let local_app_data = vars.get("LOCALAPPDATA").map(PathBuf::from);
            (home, app_data, local_app_data)
        };
        Self {
            home,
            app_data,
            local_app_data,
            vars,
            is_windows: cfg!(windows),
        }
    }

    pub fn for_test_home(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        let app_data = home.join("AppData").join("Roaming");
        let local_app_data = home.join("AppData").join("Local");
        Self {
            home: Some(home),
            app_data: Some(app_data),
            local_app_data: Some(local_app_data),
            vars: BTreeMap::new(),
            is_windows: cfg!(windows),
        }
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_var(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.vars.insert(key.into(), value.into());
    }

    /// Root directory for `index.db` and `config.json`:
    /// `AUTOMATER_RECALL_DIR`, else `%LOCALAPPDATA%\automater-recall` on Windows,
    /// else `~/.automater-recall`.
    pub fn default_data_dir(&self) -> Result<PathBuf> {
        if let Some(override_dir) = self.var(RECALL_DIR_ENV) {
            let dir = PathBuf::from(override_dir);
            let _ = crate::sqlite::validate_existing_recall_dir(&dir, INDEX_FILE_NAME)?;
            return Ok(dir);
        }
        if self.is_windows {
            if let Some(local) = self
                .local_app_data
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty())
            {
                return Ok(local.join(INDEX_DIR_NAME));
            }
        }
        if let Some(home) = self.home.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            return Ok(home.join(DOT_INDEX_DIR_NAME));
        }
        Err(IndexError::InvalidRequest(
            "cannot determine recall index data directory: set AUTOMATER_RECALL_DIR, HOME, or LOCALAPPDATA"
                .to_string(),
        ))
    }

    pub fn default_index_path(&self) -> Result<PathBuf> {
        Ok(self.default_data_dir()?.join(INDEX_FILE_NAME))
    }

    pub fn default_config_path(&self) -> Result<PathBuf> {
        Ok(self.default_data_dir()?.join(CONFIG_FILE_NAME))
    }
}

pub fn default_index_path() -> Result<PathBuf> {
    IndexEnv::from_process().default_index_path()
}

pub fn default_config_path() -> Result<PathBuf> {
    IndexEnv::from_process().default_config_path()
}

/// Load `config.json` if present; missing or unreadable configs return defaults.
pub fn load_config(path: &Path) -> IndexConfig {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return IndexConfig::default();
    };
    if !meta.file_type().is_file() || meta.len() > 256 * 1024 {
        return IndexConfig::default();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return IndexConfig::default();
    };
    automater_json::from_str::<IndexConfig>(&raw).unwrap_or_default()
}
