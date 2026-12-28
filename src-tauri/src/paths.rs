// SPDX-License-Identifier: MPL-2.0
//! Where Mini finds the state it shares with Automater Lite and Desktop
//! (`dictation-owner.lock`, `voice-models.json`, download locks).
//!
//! The on-disk locations must stay identical to Lite's shared-state path rule:
//! writes go to `<home>/.automater/shared`; reads try that first, then the
//! legacy per-OS `Automater/shared` data dir; `AUTOMATER_SHARED_STATE_DIR`
//! replaces both. Only the directory rule is re-implemented here.

use automater_dictation::owner_lock::SharedPaths;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

const SHARED_STATE_DIR_ENV: &str = "AUTOMATER_SHARED_STATE_DIR";
/// Lite's redacted plan-usage file, beside `dictation-owner.lock`.
pub const USAGE_SNAPSHOT_FILE: &str = "usage-snapshot.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Os {
    Windows,
    MacOs,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Other
        }
    }
}

/// The process environment, for [`resolve_shared_state_paths`].
pub fn process_env(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

/// Tauri's app_data_dir without starting the GUI in a stdio client.
pub fn mini_data_dir(os: Os, env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = || user_home(os, &env);
    let data = match os {
        Os::Windows => non_empty_env_path(&env, "APPDATA")?,
        Os::MacOs => home()?.join("Library/Application Support"),
        Os::Other => non_empty_env_path(&env, "XDG_DATA_HOME")
            .filter(|dir| dir.is_absolute())
            .or_else(|| home().map(|dir| dir.join(".local/share")))?,
    };
    data.is_absolute().then(|| data.join("ai.automater.mini"))
}

/// Lite's rule, with the OS and the environment passed in so tests never read
/// the real home directory.
pub fn resolve_shared_state_paths(
    app_data_dir: &Path,
    os: Os,
    env: impl Fn(&str) -> Option<OsString>,
) -> SharedPaths {
    if let Some(write_dir) = non_empty_env_path(&env, SHARED_STATE_DIR_ENV) {
        return SharedPaths {
            read_dirs: vec![write_dir.clone()],
            write_dir,
        };
    }
    let primary_dir = resolve_home_dir(app_data_dir, os, &env)
        .join(".automater")
        .join("shared");
    let legacy_dir = resolve_legacy_shared_state_dir(app_data_dir, os, &env);
    let mut read_dirs = vec![primary_dir.clone()];
    if legacy_dir != primary_dir {
        read_dirs.push(legacy_dir);
    }
    SharedPaths {
        write_dir: primary_dir,
        read_dirs,
    }
}

/// `<home>/.automater`, Lite's `resolve_automater_home_dir`: where the
/// per-app voice endpoint files live.
pub fn resolve_automater_home(app_data_dir: &Path, os: Os, env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    resolve_home_dir(app_data_dir, os, &env).join(".automater")
}

fn non_empty_env_path(env: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    env(key)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().to_string_lossy().trim().is_empty())
}

fn resolve_home_dir(
    app_data_dir: &Path,
    os: Os,
    env: &impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    user_home(os, env).unwrap_or_else(|| app_data_dir.to_path_buf())
}

/// The user's home by Lite's rule, when the environment names one.
pub fn user_home(os: Os, env: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = if os == Os::Windows {
        non_empty_env_path(env, "USERPROFILE").or_else(|| non_empty_env_path(env, "HOME"))
    } else {
        non_empty_env_path(env, "HOME").or_else(|| non_empty_env_path(env, "USERPROFILE"))
    };
    home.or_else(|| match (env("HOMEDRIVE").filter(|value| !value.is_empty()), env("HOMEPATH").filter(|value| !value.is_empty())) {
        (Some(drive), Some(home_path)) => Some(PathBuf::from(drive).join(home_path)),
        _ => None,
    })
}

/// Where Codex keeps its files: `CODEX_HOME`, else `~/.codex`.
pub fn codex_home(home: &Path, env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    non_empty_env_path(&env, "CODEX_HOME").unwrap_or_else(|| home.join(".codex"))
}

fn resolve_legacy_shared_state_dir(
    app_data_dir: &Path,
    os: Os,
    env: &impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    if os == Os::Windows {
        if let Some(local_app_data) = env("LOCALAPPDATA") {
            return PathBuf::from(local_app_data)
                .join("Automater")
                .join("shared");
        }
    }
    if os == Os::MacOs {
        if let Some(home) = env("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Automater")
                .join("shared");
        }
    }
    if let Some(xdg_data_home) = env("XDG_DATA_HOME") {
        return PathBuf::from(xdg_data_home).join("Automater").join("shared");
    }
    if let Some(home) = env("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("Automater")
            .join("shared");
    }
    app_data_dir.join("shared")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    /// A fresh directory under the system temp dir, removed on drop.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "automater-mini-{label}-{}-{}",
                std::process::id(),
                SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create scratch dir");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn env_of(pairs: &[(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.as_os_str().to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn codex_is_where_its_own_variable_says_else_in_the_home() {
        let (home, elsewhere) = (Path::new("/ann"), Path::new("/data/codex"));
        assert_eq!(codex_home(home, env_of(&[("CODEX_HOME", elsewhere)])), elsewhere);
        assert_eq!(codex_home(home, env_of(&[("CODEX_HOME", Path::new(""))])), home.join(".codex"));
        assert_eq!(codex_home(home, env_of(&[])), home.join(".codex"));
    }

    #[test]
    fn linux_writes_under_home_and_reads_the_xdg_legacy_dir_second() {
        let scratch = Scratch::new("paths-linux");
        let home = scratch.0.join("home");
        let app_data = scratch.0.join("app-data");
        let paths = resolve_shared_state_paths(&app_data, Os::Other, env_of(&[("HOME", &home)]));
        let primary = home.join(".automater").join("shared");
        let legacy = home.join(".local").join("share").join("Automater").join("shared");
        assert_eq!(paths.write_dir, primary);
        assert_eq!(paths.read_dirs, vec![primary.clone(), legacy.clone()]);

        // A lock only the legacy dir holds is read there; once the primary dir
        // has one, the primary masks it.
        fs::create_dir_all(&legacy).expect("create legacy");
        fs::write(legacy.join("dictation-owner.lock"), "legacy").expect("write legacy");
        assert_eq!(
            paths.read_path("dictation-owner.lock"),
            legacy.join("dictation-owner.lock")
        );
        fs::create_dir_all(&primary).expect("create primary");
        fs::write(primary.join("dictation-owner.lock"), "primary").expect("write primary");
        assert_eq!(
            paths.read_path("dictation-owner.lock"),
            primary.join("dictation-owner.lock")
        );

        let xdg = scratch.0.join("xdg");
        let paths = resolve_shared_state_paths(
            &app_data,
            Os::Other,
            env_of(&[("HOME", &home), ("XDG_DATA_HOME", &xdg)]),
        );
        assert_eq!(paths.read_dirs[1], xdg.join("Automater").join("shared"));
    }

    #[test]
    fn windows_prefers_userprofile_and_reads_localappdata_second() {
        let scratch = Scratch::new("paths-windows");
        let profile = scratch.0.join("profile");
        let other_home = scratch.0.join("other-home");
        let local = scratch.0.join("local");
        let paths = resolve_shared_state_paths(
            &scratch.0,
            Os::Windows,
            env_of(&[("USERPROFILE", &profile), ("HOME", &other_home), ("LOCALAPPDATA", &local)]),
        );
        assert_eq!(paths.write_dir, profile.join(".automater").join("shared"));
        assert_eq!(paths.read_dirs[1], local.join("Automater").join("shared"));
        let env = env_of(&[("USERPROFILE", &profile), ("HOME", &other_home)]);
        assert_eq!(resolve_automater_home(&scratch.0, Os::Windows, &env), profile.join(".automater"));
        assert_eq!(resolve_automater_home(&scratch.0, Os::Other, &env), other_home.join(".automater"));
    }

    #[test]
    fn macos_reads_application_support_second() {
        let scratch = Scratch::new("paths-macos");
        let home = scratch.0.join("home");
        let paths = resolve_shared_state_paths(&scratch.0, Os::MacOs, env_of(&[("HOME", &home)]));
        assert_eq!(paths.write_dir, home.join(".automater").join("shared"));
        assert_eq!(
            paths.read_dirs[1],
            home.join("Library")
                .join("Application Support")
                .join("Automater")
                .join("shared")
        );
    }

    #[test]
    fn the_override_is_the_only_dir_and_blank_values_are_ignored() {
        let scratch = Scratch::new("paths-override");
        let home = scratch.0.join("home");
        let override_dir = scratch.0.join("override");
        let paths = resolve_shared_state_paths(
            &scratch.0,
            Os::Other,
            env_of(&[("HOME", &home), (SHARED_STATE_DIR_ENV, &override_dir)]),
        );
        assert_eq!(paths.write_dir, override_dir);
        assert_eq!(paths.read_dirs, vec![override_dir]);

        let paths = resolve_shared_state_paths(
            &scratch.0,
            Os::Other,
            env_of(&[("HOME", &home), (SHARED_STATE_DIR_ENV, Path::new("  "))]),
        );
        assert_eq!(paths.write_dir, home.join(".automater").join("shared"));
    }

    #[test]
    fn no_home_at_all_falls_back_to_the_app_data_dir() {
        let scratch = Scratch::new("paths-fallback");
        let paths = resolve_shared_state_paths(&scratch.0, Os::Other, env_of(&[]));
        assert_eq!(paths.write_dir, scratch.0.join(".automater").join("shared"));
        assert_eq!(paths.read_dirs[1], scratch.0.join("shared"));
    }
}
