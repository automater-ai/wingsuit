// SPDX-License-Identifier: MPL-2.0
//! "Add voice to Claude Code": Mini writes `Stop`, `Notification` and
//! `SubagentStop` entries into a project's `.claude/settings.local.json`
//! (never `settings.json`), the contract of Automater Desktop's project hook
//! installer: the user's other content stays, installing twice changes
//! nothing, the file is replaced atomically, and Remove takes out Mini's
//! entries only.
//!
//! The command is native, `"<Mini's executable>" hook`, so it needs no
//! Python or uv. A Mini entry is one whose command runs a program with
//! Mini's file name and `hook`, so an entry left by a Mini that has since
//! moved is still Mini's: installing points it at the current executable,
//! and Remove takes it out. Only entries naming the current executable count
//! as installed.
//!
//! The file is rewritten through `serde_json`, which keeps every value but
//! not the order of keys or the user's spacing.

use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

pub const HOOK_EVENTS: [&str; 3] = ["Stop", "Notification", "SubagentStop"];
const NOT_INSTALLED: &str = "hooks_not_installed";

/// `<project>/.claude/settings.local.json`
pub fn settings_path(project: &Path) -> PathBuf {
    project.join(".claude").join("settings.local.json")
}

/// Mini's own executable as a hook can run it: the AppImage itself when Mini
/// runs from one (its mount point is gone once it quits), else this binary.
pub fn mini_executable() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::current_exe().ok())
}

/// `"<exe>" hook`, double-quoted for the shell Claude Code runs hooks with:
/// on unix `\`, `"`, `$` and `` ` `` are escaped; a Windows path is taken as
/// it is (it cannot hold a quote).
pub fn hook_command(exe: &Path) -> String {
    let path = exe.to_string_lossy();
    let quoted: String = if cfg!(windows) {
        path.into_owned()
    } else {
        path.chars()
            .flat_map(|c| matches!(c, '\\' | '"' | '$' | '`').then_some('\\').into_iter().chain([c]))
            .collect()
    };
    format!("\"{quoted}\" hook")
}

/// A command running a program with Mini's file name and `hook`.
fn runs_mini(command: &str, exe: &Path) -> bool {
    if command == hook_command(exe) {
        return true;
    }
    let Some(name) = exe.file_name().and_then(|name| name.to_str()) else { return false };
    let Some(program) = command.strip_prefix('"').and_then(|rest| rest.strip_suffix("\" hook")) else { return false };
    program == name || program.ends_with(&format!("/{name}")) || program.ends_with(&format!("\\{name}"))
}

fn hook_runs_mini(hook: &Value, exe: &Path) -> bool {
    hook["type"] == "command" && hook["command"].as_str().is_some_and(|command| runs_mini(command, exe))
}

/// The settings object, `None` when there is no file. A file that is not a
/// JSON object is left alone.
fn read(path: &Path) -> Result<Option<Map<String, Value>>, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
        Err(error) => return Err(failed("read", &error)),
    };
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(Some(Map::new()));
    }
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(settings)) => Ok(Some(settings)),
        _ => Err(failed("read", &"not a JSON object")),
    }
}

fn failed(what: &str, error: &dyn std::fmt::Display) -> String {
    eprintln!("[mini] hooks: could not {what} a project's local settings: {error}");
    NOT_INSTALLED.to_string()
}

/// Temp file in the same directory, then rename.
fn write(path: &Path, settings: &Map<String, Value>) -> Result<(), String> {
    let write = || -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut bytes = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        let written = fs::File::create(&temp).and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
        written.and_then(|()| fs::rename(&temp, path)).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
    };
    write().map_err(|error| failed("write", &error))
}

/// Adds Mini's entry to each of the three events (`hooks_not_installed`
/// when the file cannot be read as settings or written).
pub fn install(project: &Path, exe: &Path) -> Result<(), String> {
    let path = settings_path(project);
    let mut settings = read(&path)?.unwrap_or_default();
    let command = hook_command(exe);
    let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
    let Some(hooks) = hooks.as_object_mut() else { return Err(failed("change", &"hooks is not an object")) };
    let mut changed = false;
    for event in HOOK_EVENTS {
        let Some(matchers) = hooks.entry(event).or_insert_with(|| json!([])).as_array_mut() else {
            return Err(failed("change", &"an event is not a list"));
        };
        let mut present = false;
        for hook in matchers.iter_mut().filter_map(|matcher| matcher.get_mut("hooks")?.as_array_mut()).flatten() {
            if hook_runs_mini(hook, exe) {
                if hook["command"] != command.as_str() {
                    hook["command"] = command.clone().into();
                    changed = true;
                }
                present = true;
            }
        }
        if !present {
            matchers.push(json!({ "matcher": "", "hooks": [{ "type": "command", "command": command }] }));
            changed = true;
        }
    }
    if changed {
        write(&path, &settings)?;
    }
    Ok(())
}

/// Takes Mini's entries out, and the lists only they filled; a project
/// without the file has nothing to take out.
pub fn remove(project: &Path, exe: &Path) -> Result<(), String> {
    let path = settings_path(project);
    let Some(mut settings) = read(&path)? else { return Ok(()) };
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    let mut changed = false;
    for event in HOOK_EVENTS {
        let Some(matchers) = hooks.get_mut(event).and_then(Value::as_array_mut) else { continue };
        let mut emptied = false;
        matchers.retain_mut(|matcher| {
            let Some(list) = matcher.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
            let before = list.len();
            list.retain(|hook| !hook_runs_mini(hook, exe));
            if list.len() == before {
                return true;
            }
            emptied = true;
            !list.is_empty()
        });
        if emptied && matchers.is_empty() {
            hooks.remove(event);
        }
        changed |= emptied;
    }
    if !changed {
        return Ok(());
    }
    if hooks.is_empty() {
        settings.remove("hooks");
    }
    write(&path, &settings)
}

/// How many of the three events run the current Mini (read from disk).
pub fn installed(project: &Path, exe: &Path) -> u32 {
    let command = hook_command(exe);
    let Ok(Some(settings)) = read(&settings_path(project)) else { return 0 };
    let settings = Value::Object(settings);
    HOOK_EVENTS
        .iter()
        .filter(|event| {
            settings["hooks"][**event].as_array().is_some_and(|matchers| {
                matchers
                    .iter()
                    .filter_map(|matcher| matcher["hooks"].as_array())
                    .flatten()
                    .any(|hook| hook["type"] == "command" && hook["command"] == command.as_str())
            })
        })
        .count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;

    fn exe(scratch: &Scratch) -> PathBuf {
        scratch.0.join("Automater Mini").join(if cfg!(windows) { "automater-mini.exe" } else { "automater-mini" })
    }

    fn json_of(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).expect("settings")).expect("json")
    }

    fn entry(command: &str) -> Value {
        json!({ "matcher": "", "hooks": [{ "type": "command", "command": command }] })
    }

    #[test]
    fn the_command_is_the_quoted_executable_and_hook() {
        if cfg!(windows) {
            assert_eq!(hook_command(Path::new(r"C:\Program Files\Automater Mini\automater-mini.exe")), r#""C:\Program Files\Automater Mini\automater-mini.exe" hook"#);
        } else {
            assert_eq!(hook_command(Path::new("/opt/Automater Mini/automater-mini")), r#""/opt/Automater Mini/automater-mini" hook"#);
            assert_eq!(hook_command(Path::new(r#"/a "b" $c `d` \e/automater-mini"#)), r#""/a \"b\" \$c \`d\` \\e/automater-mini" hook"#);
        }
        let exe = Path::new("/opt/Mini/automater-mini");
        assert!(runs_mini(r#""/opt/Mini/automater-mini" hook"#, exe));
        assert!(runs_mini(r#""/old/place/automater-mini" hook"#, exe), "a Mini that moved");
        assert!(runs_mini(r#""C:\Mini\automater-mini" hook"#, exe));
        assert!(!runs_mini(r#""/opt/Mini/not-automater-mini" hook"#, exe));
        assert!(!runs_mini("uv run .claude/hooks/utils/tts/automater_tts.py --hook", exe));
        assert!(!runs_mini(r#""/opt/Mini/automater-mini" hook --other"#, exe));
    }

    #[test]
    fn installing_writes_the_three_entries_once_and_never_settings_json() {
        let scratch = Scratch::new("hooks-install");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        fs::create_dir_all(project.join(".claude")).expect("project");
        fs::write(project.join(".claude/settings.json"), b"{\"shared\": true}\n").expect("settings.json");
        assert_eq!(installed(&project, &exe), 0);
        assert_eq!(install(&project, &exe), Ok(()));
        let command = hook_command(&exe);
        let path = settings_path(&project);
        assert_eq!(
            json_of(&path),
            json!({ "hooks": { "Stop": [entry(&command)], "Notification": [entry(&command)], "SubagentStop": [entry(&command)] } })
        );
        assert_eq!(installed(&project, &exe), 3);
        let bytes = fs::read(&path).expect("bytes");
        assert!(bytes.ends_with(b"}\n"));
        assert_eq!(install(&project, &exe), Ok(()));
        assert_eq!(fs::read(&path).expect("bytes"), bytes, "installing twice changes nothing");
        assert_eq!(fs::read(project.join(".claude/settings.json")).expect("shared"), b"{\"shared\": true}\n");
        assert_eq!(fs::read_dir(project.join(".claude")).expect("dir").count(), 2, "no temp file is left");

        // A project folder without .claude gets one.
        let bare = scratch.0.join("bare");
        fs::create_dir_all(&bare).expect("bare");
        assert_eq!(install(&bare, &exe), Ok(()));
        assert_eq!(installed(&bare, &exe), 3);
    }

    #[test]
    fn the_users_settings_stay_and_remove_takes_out_only_minis_entries() {
        let scratch = Scratch::new("hooks-keep");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        let theirs = "uv run .claude/hooks/utils/tts/automater_tts.py --hook";
        let original = json!({
            "permissions": { "allow": ["Bash(npm test)"] },
            "env": { "DEBUG": "1" },
            "hooks": {
                "Stop": [entry(theirs)],
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo hi" }] }]
            },
            "futureKey": [1, 2, 3]
        });
        fs::create_dir_all(project.join(".claude")).expect("project");
        fs::write(settings_path(&project), serde_json::to_vec_pretty(&original).expect("json")).expect("settings");
        assert_eq!(install(&project, &exe), Ok(()));
        let command = hook_command(&exe);
        let installed_json = json_of(&settings_path(&project));
        assert_eq!(installed_json["permissions"], original["permissions"]);
        assert_eq!(installed_json["env"], original["env"]);
        assert_eq!(installed_json["futureKey"], original["futureKey"]);
        assert_eq!(installed_json["hooks"]["PreToolUse"], original["hooks"]["PreToolUse"]);
        assert_eq!(installed_json["hooks"]["Stop"], json!([entry(theirs), entry(&command)]), "theirs first, Mini's after");
        assert_eq!(installed(&project, &exe), 3);

        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(json_of(&settings_path(&project)), original, "back to what the user had");
        assert_eq!(installed(&project, &exe), 0);
        let bytes = fs::read(settings_path(&project)).expect("bytes");
        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(fs::read(settings_path(&project)).expect("bytes"), bytes, "nothing left to take out");

        // A matcher shared with the user's own hook keeps theirs.
        let shared = json!({ "hooks": { "Notification": [{ "matcher": "", "hooks": [
            { "type": "command", "command": theirs }, { "type": "command", "command": command }
        ] }] } });
        fs::write(settings_path(&project), shared.to_string()).expect("shared");
        assert_eq!(installed(&project, &exe), 1);
        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(json_of(&settings_path(&project)), json!({ "hooks": { "Notification": [entry(theirs)] } }));
    }

    #[test]
    fn an_entry_of_a_mini_that_moved_is_pointed_here_and_counts_only_then() {
        let scratch = Scratch::new("hooks-moved");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        let name = exe.file_name().expect("name").to_str().expect("utf-8");
        let old = format!("\"/old/place/{name}\" hook");
        fs::create_dir_all(project.join(".claude")).expect("project");
        fs::write(settings_path(&project), json!({ "hooks": { "Stop": [entry(&old)], "SubagentStop": [entry(&old)] } }).to_string()).expect("settings");
        assert_eq!(installed(&project, &exe), 0, "a hook that runs nothing is not installed");
        assert_eq!(install(&project, &exe), Ok(()));
        let command = hook_command(&exe);
        let settings = json_of(&settings_path(&project));
        for event in HOOK_EVENTS {
            assert_eq!(settings["hooks"][event], json!([entry(&command)]), "{event}: one entry, here");
        }
        fs::write(settings_path(&project), json!({ "hooks": { "Stop": [entry(&old)] } }).to_string()).expect("settings");
        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(json_of(&settings_path(&project)), json!({}));
    }

    #[test]
    fn a_file_that_is_not_settings_is_left_alone() {
        let scratch = Scratch::new("hooks-strange");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        fs::create_dir_all(project.join(".claude")).expect("project");
        for strange in ["{ torn", "[1, 2]", r#"{"hooks": []}"#, r#"{"hooks": {"Stop": {}}}"#] {
            fs::write(settings_path(&project), strange).expect("strange");
            assert_eq!(install(&project, &exe), Err(NOT_INSTALLED.into()), "{strange}");
            assert_eq!(fs::read_to_string(settings_path(&project)).expect("same"), strange);
            assert_eq!(installed(&project, &exe), 0);
        }
        fs::write(settings_path(&project), "  \n").expect("blank");
        assert_eq!(install(&project, &exe), Ok(()), "a blank file is empty settings");
        // Removing from a project whose folder is gone is nothing to do.
        assert_eq!(remove(&scratch.0.join("gone"), &exe), Ok(()));
        assert!(!scratch.0.join("gone").exists());
    }
}
