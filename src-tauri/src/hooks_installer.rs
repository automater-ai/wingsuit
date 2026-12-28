// SPDX-License-Identifier: MPL-2.0
//! "Add a project folder": Mini writes four entries into a project's
//! `.claude/settings.local.json` (never `settings.json`): `Stop`,
//! `Notification` and `SubagentStop` for the voice, and `PermissionRequest`
//! so the person can answer Claude's question in Mini. It is the contract of
//! Automater Desktop's project hook installer: the user's other content
//! stays, installing twice changes nothing, the file is replaced atomically,
//! and Remove takes out Mini's entries only.
//!
//! The voice command is native, `"<Mini's executable>" hook`, so it needs no
//! Python or uv. The answer entry runs the same program without a shell: on
//! Windows without Git Bash a shell command that fails can refuse what
//! Claude asked for, and a failure must leave the question to Claude.
//!
//! Codex has one hook file for all projects, `<its folder>/hooks.json`. Mini
//! adds one group at its end while a project has answers on, never creates
//! Codex's folder, and Codex asks the person to confirm the group once.
//!
//! An entry is Mini's when it runs a program with Mini's file name and
//! `hook`, so one left by a Mini that has since moved is still Mini's:
//! installing points it at the current executable, and Remove takes it out.
//! Only entries naming the current executable count as installed.
//!
//! The files are rewritten through `serde_json`, which keeps every value but
//! not the order of keys or the user's spacing.

use serde_json::{json, Map, Value};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

/// The events Mini speaks for.
pub const HOOK_EVENTS: [&str; 3] = ["Stop", "Notification", "SubagentStop"];
/// The event Mini answers, in Claude Code and in Codex.
const ANSWER_EVENT: &str = "PermissionRequest";
/// Seconds Claude leaves the answer hook alone. Claude's own question stays
/// open next to it, and the hook ends by itself first (`hook::OPEN_HOLD`).
pub const CLAUDE_TIMEOUT: u64 = 86_400;
/// Seconds Codex leaves it alone. Codex hides its question meanwhile, so the
/// hook gives up after 30 (`hook::SHORT_HOLD`), before Codex calls it failed.
pub const CODEX_TIMEOUT: u64 = 40;
const CODEX_STATUS: &str = "Waiting up to 30 seconds for your answer in Automater Mini";
/// Codex hands the line to the person's shell. Windows PowerShell cannot
/// start a quoted path with arguments, `cmd` cannot start `& "…"`; this
/// works in both.
const VIA_CMD: &str = "cmd /d /c call ";
const NOT_INSTALLED: &str = "hooks_not_installed";

/// `<project>/.claude/settings.local.json`
pub fn settings_path(project: &Path) -> PathBuf {
    project.join(".claude").join("settings.local.json")
}

/// `<Codex's folder>/hooks.json`
pub fn codex_hooks_path(codex_home: &Path) -> PathBuf {
    codex_home.join("hooks.json")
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

/// The line Codex runs: `"<exe>" hook codex`.
pub fn codex_command(exe: &Path) -> String {
    format!("{}{} codex", if cfg!(windows) { VIA_CMD } else { "" }, hook_command(exe))
}

/// A program with Mini's file name, wherever it is.
fn names_mini(program: &str, exe: &Path) -> bool {
    let Some(name) = exe.file_name().and_then(|name| name.to_str()) else { return false };
    program == name || program.ends_with(&format!("/{name}")) || program.ends_with(&format!("\\{name}"))
}

/// A command running a program with Mini's file name and `hook`.
fn runs_mini(command: &str, exe: &Path) -> bool {
    let program = command.strip_prefix('"').and_then(|rest| rest.strip_suffix("\" hook"));
    command == hook_command(exe) || program.is_some_and(|program| names_mini(program, exe))
}

/// One of Mini's entries for Claude, with a shell (voice) or without (answers).
fn hook_runs_mini(hook: &Value, exe: &Path) -> bool {
    let Some(command) = hook["command"].as_str().filter(|_| hook["type"] == "command") else { return false };
    match hook.get("args") {
        None => runs_mini(command, exe),
        Some(args) => *args == json!(["hook"]) && names_mini(command, exe),
    }
}

fn codex_runs_mini(hook: &Value, exe: &Path) -> bool {
    let Some(command) = hook["command"].as_str().filter(|_| hook["type"] == "command") else { return false };
    let command = command.strip_prefix(VIA_CMD).unwrap_or(command);
    command.strip_suffix(" codex").is_some_and(|command| runs_mini(command, exe))
}

/// Mini's four entries for Claude: the event and its hook.
fn claude_hooks(exe: &Path) -> Vec<(&'static str, Value)> {
    let voice = json!({ "type": "command", "command": hook_command(exe) });
    let answers = json!({
        "type": "command", "command": exe.to_string_lossy(), "args": ["hook"],
        "timeout": CLAUDE_TIMEOUT, "onFailure": "continue",
    });
    HOOK_EVENTS.iter().map(|event| (*event, voice.clone())).chain([(ANSWER_EVENT, answers)]).collect()
}

fn codex_hook(exe: &Path) -> Value {
    json!({ "type": "command", "command": codex_command(exe), "timeout": CODEX_TIMEOUT, "statusMessage": CODEX_STATUS })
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
    eprintln!("[mini] hooks: could not {what} a hook file: {error}");
    NOT_INSTALLED.to_string()
}

/// Temp file in the same directory, then rename. A linked file is changed
/// where it is, one that only its owner may read stays that way, and a
/// write-protected one is left alone.
fn write(path: &Path, settings: &Map<String, Value>) -> Result<(), String> {
    let write = || -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rights = fs::metadata(&path).ok().map(|there| there.permissions());
        if rights.as_ref().is_some_and(fs::Permissions::readonly) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut bytes = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        let written = fs::File::create(&temp).and_then(|mut file| {
            if let Some(rights) = rights {
                file.set_permissions(rights)?;
            }
            file.write_all(&bytes)?;
            file.sync_all()
        });
        written.and_then(|()| fs::rename(&temp, &path)).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
    };
    write().map_err(|error| failed("write", &error))
}

/// Puts each hook into its event's list, after what is there; one that is
/// Mini's already is brought up to date in its place. `matcher` is the
/// group's, when it needs one. The file is written once, or not at all.
fn add_to(
    path: &Path,
    wanted: &[(&str, Value)],
    matcher: Option<&str>,
    is_minis: &dyn Fn(&Value) -> bool,
) -> Result<(), String> {
    let mut settings = read(path)?.unwrap_or_default();
    let hooks = settings.entry("hooks").or_insert_with(|| json!({}));
    let Some(hooks) = hooks.as_object_mut() else { return Err(failed("change", &"hooks is not an object")) };
    let mut changed = false;
    for (event, wanted) in wanted {
        let Some(groups) = hooks.entry(*event).or_insert_with(|| json!([])).as_array_mut() else {
            return Err(failed("change", &"an event is not a list"));
        };
        let mut present = false;
        let theirs_and_minis = groups.iter_mut().filter_map(|group| group.get_mut("hooks")?.as_array_mut()).flatten();
        for hook in theirs_and_minis.filter(|hook| is_minis(hook)) {
            present = true;
            for (key, value) in wanted.as_object().into_iter().flatten() {
                if hook.get(key) != Some(value) {
                    hook[key] = value.clone();
                    changed = true;
                }
            }
        }
        if !present {
            let mut group = json!({ "hooks": [wanted] });
            if let Some(matcher) = matcher {
                group["matcher"] = matcher.into();
            }
            groups.push(group);
            changed = true;
        }
    }
    if changed {
        write(path, &settings)?;
    }
    Ok(())
}

/// Takes Mini's hooks out of the events, and the lists only they filled; a
/// file that is not there has nothing to take out.
fn take_out(path: &Path, events: &[&str], is_minis: &dyn Fn(&Value) -> bool) -> Result<(), String> {
    let Some(mut settings) = read(path)? else { return Ok(()) };
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(()) };
    let mut changed = false;
    for event in events {
        let Some(matchers) = hooks.get_mut(*event).and_then(Value::as_array_mut) else { continue };
        let mut emptied = false;
        matchers.retain_mut(|matcher| {
            let Some(list) = matcher.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
            let before = list.len();
            list.retain(|hook| !is_minis(hook));
            if list.len() == before {
                return true;
            }
            emptied = true;
            !list.is_empty()
        });
        if emptied && matchers.is_empty() {
            hooks.remove(*event);
        }
        changed |= emptied;
    }
    if !changed {
        return Ok(());
    }
    if hooks.is_empty() {
        settings.remove("hooks");
    }
    write(path, &settings)
}

/// Whether the event runs exactly this program (what else the person set on
/// the entry does not matter).
fn has(settings: &Map<String, Value>, event: &str, wanted: &Value) -> bool {
    let groups = settings.get("hooks").and_then(|hooks| hooks[event].as_array());
    groups.into_iter().flatten().filter_map(|group| group["hooks"].as_array()).flatten().any(|hook| {
        ["type", "command", "args"].iter().all(|key| hook.get(key) == wanted.get(key))
    })
}

/// Adds Mini's four entries (`hooks_not_installed` when the file cannot be
/// read as settings or written).
pub fn install(project: &Path, exe: &Path) -> Result<(), String> {
    add_to(&settings_path(project), &claude_hooks(exe), Some(""), &|hook| hook_runs_mini(hook, exe))
}

/// Takes Mini's four entries out again.
pub fn remove(project: &Path, exe: &Path) -> Result<(), String> {
    let events: Vec<&str> = HOOK_EVENTS.into_iter().chain([ANSWER_EVENT]).collect();
    take_out(&settings_path(project), &events, &|hook| hook_runs_mini(hook, exe))
}

/// How many of the three voice events run the current Mini (read from disk).
pub fn installed(project: &Path, exe: &Path) -> u32 {
    let Ok(Some(settings)) = read(&settings_path(project)) else { return 0 };
    claude_hooks(exe).iter().filter(|(event, hook)| *event != ANSWER_EVENT && has(&settings, event, hook)).count() as u32
}

/// Whether Claude lets the current Mini answer in this project (read from disk).
pub fn answers_installed(project: &Path, exe: &Path) -> bool {
    let Ok(Some(settings)) = read(&settings_path(project)) else { return false };
    claude_hooks(exe).iter().any(|(event, hook)| *event == ANSWER_EVENT && has(&settings, event, hook))
}

/// Lets Mini answer Codex. Codex remembers what the person confirmed by its
/// place in the list, so the group goes last. Without Codex: nothing.
pub fn install_codex(codex_home: &Path, exe: &Path) -> Result<(), String> {
    if !codex_home.is_dir() {
        return Ok(());
    }
    add_to(&codex_hooks_path(codex_home), &[(ANSWER_EVENT, codex_hook(exe))], None, &|hook| codex_runs_mini(hook, exe))
}

pub fn remove_codex(codex_home: &Path, exe: &Path) -> Result<(), String> {
    take_out(&codex_hooks_path(codex_home), &[ANSWER_EVENT], &|hook| codex_runs_mini(hook, exe))
}

/// Whether Codex runs the current Mini (read from disk; whether the person
/// confirmed it is Codex's to know).
pub fn codex_installed(codex_home: &Path, exe: &Path) -> bool {
    let Ok(Some(hooks)) = read(&codex_hooks_path(codex_home)) else { return false };
    has(&hooks, ANSWER_EVENT, &codex_hook(exe))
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

    /// Started without a shell, and a failure leaves the question to Claude.
    fn answer_entry(program: &str) -> Value {
        json!({ "matcher": "", "hooks": [{
            "type": "command", "command": program, "args": ["hook"], "timeout": 86_400, "onFailure": "continue"
        }] })
    }

    fn path_of(exe: &Path) -> &str {
        exe.to_str().expect("utf-8")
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
    fn installing_writes_the_four_entries_once_and_never_settings_json() {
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
            json!({ "hooks": {
                "Stop": [entry(&command)], "Notification": [entry(&command)], "SubagentStop": [entry(&command)],
                "PermissionRequest": [answer_entry(path_of(&exe))]
            } })
        );
        assert_eq!(installed(&project, &exe), 3);
        assert!(answers_installed(&project, &exe));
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
        assert!(answers_installed(&bare, &exe));
    }

    #[test]
    fn a_project_added_by_an_earlier_mini_has_no_answers_until_they_are_added() {
        let scratch = Scratch::new("hooks-earlier");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        let command = hook_command(&exe);
        let earlier = json!({ "hooks": { "Stop": [entry(&command)], "Notification": [entry(&command)], "SubagentStop": [entry(&command)] } });
        fs::create_dir_all(project.join(".claude")).expect("project");
        fs::write(settings_path(&project), earlier.to_string()).expect("settings");
        assert_eq!((installed(&project, &exe), answers_installed(&project, &exe)), (3, false));
        assert_eq!(install(&project, &exe), Ok(()));
        assert_eq!((installed(&project, &exe), answers_installed(&project, &exe)), (3, true));
        let mut expected = earlier;
        expected["hooks"]["PermissionRequest"] = json!([answer_entry(path_of(&exe))]);
        assert_eq!(json_of(&settings_path(&project)), expected, "the voice entries stay single");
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
                "PermissionRequest": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "/usr/bin/their-check", "args": ["hook"] }] }],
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
        assert_eq!(
            installed_json["hooks"]["PermissionRequest"],
            json!([original["hooks"]["PermissionRequest"][0], answer_entry(path_of(&exe))])
        );
        assert_eq!(installed(&project, &exe), 3);

        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(json_of(&settings_path(&project)), original, "back to what the user had");
        assert_eq!((installed(&project, &exe), answers_installed(&project, &exe)), (0, false));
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
        let old_answers = answer_entry(&format!("/old/place/{name}"));
        fs::write(
            settings_path(&project),
            json!({ "hooks": { "Stop": [entry(&old)], "SubagentStop": [entry(&old)], "PermissionRequest": [old_answers] } }).to_string(),
        )
        .expect("settings");
        assert_eq!(installed(&project, &exe), 0, "a hook that runs nothing is not installed");
        assert!(!answers_installed(&project, &exe));
        assert_eq!(install(&project, &exe), Ok(()));
        let command = hook_command(&exe);
        let settings = json_of(&settings_path(&project));
        for event in HOOK_EVENTS {
            assert_eq!(settings["hooks"][event], json!([entry(&command)]), "{event}: one entry, here");
        }
        assert_eq!(settings["hooks"]["PermissionRequest"], json!([answer_entry(path_of(&exe))]), "one entry, here");
        fs::write(settings_path(&project), json!({ "hooks": { "Stop": [entry(&old)], "PermissionRequest": [old_answers] } }).to_string())
            .expect("settings");
        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!(json_of(&settings_path(&project)), json!({}));
    }

    #[test]
    fn a_file_that_is_not_settings_is_left_alone() {
        let scratch = Scratch::new("hooks-strange");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        fs::create_dir_all(project.join(".claude")).expect("project");
        for strange in ["{ torn", "[1, 2]", r#"{"hooks": []}"#, r#"{"hooks": {"Stop": {}}}"#, r#"{"hooks": {"PermissionRequest": 1}}"#] {
            fs::write(settings_path(&project), strange).expect("strange");
            assert_eq!(install(&project, &exe), Err(NOT_INSTALLED.into()), "{strange}");
            assert_eq!(fs::read_to_string(settings_path(&project)).expect("same"), strange);
            assert_eq!(installed(&project, &exe), 0);
            assert!(!answers_installed(&project, &exe));
        }
        fs::write(settings_path(&project), "  \n").expect("blank");
        assert_eq!(install(&project, &exe), Ok(()), "a blank file is empty settings");
        // Removing from a project whose folder is gone is nothing to do.
        assert_eq!(remove(&scratch.0.join("gone"), &exe), Ok(()));
        assert!(!scratch.0.join("gone").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_stays_a_link_and_a_private_one_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let scratch = Scratch::new("hooks-link");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        let kept = scratch.0.join("dotfiles/shop.json");
        fs::create_dir_all(project.join(".claude")).expect("project");
        fs::create_dir_all(kept.parent().expect("dir")).expect("dotfiles");
        fs::write(&kept, "{}").expect("kept");
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o600)).expect("private");
        symlink(&kept, settings_path(&project)).expect("link");
        let is_link = || fs::symlink_metadata(settings_path(&project)).expect("link").file_type().is_symlink();
        let rights = || fs::metadata(&kept).expect("kept").permissions().mode() & 0o777;

        assert_eq!(install(&project, &exe), Ok(()));
        assert_eq!((is_link(), rights(), answers_installed(&project, &exe)), (true, 0o600, true));
        assert_eq!(remove(&project, &exe), Ok(()));
        assert_eq!((is_link(), rights(), answers_installed(&project, &exe)), (true, 0o600, false));
        assert_eq!(json_of(&kept), json!({}));
        assert_eq!(fs::read_dir(kept.parent().expect("dir")).expect("dir").count(), 1, "no temp file is left");
    }

    #[test]
    fn a_write_protected_file_is_left_alone() {
        let scratch = Scratch::new("hooks-read-only");
        let (project, exe) = (scratch.0.join("shop"), exe(&scratch));
        let file = settings_path(&project);
        let dir = file.parent().expect("dir");
        fs::create_dir_all(dir).expect("project");
        fs::write(&file, "{}").expect("file");
        let mut rights = fs::metadata(&file).expect("file").permissions();
        rights.set_readonly(true);
        fs::set_permissions(&file, rights).expect("protected");
        assert_eq!(install(&project, &exe), Err(NOT_INSTALLED.into()));
        assert_eq!(fs::read(&file).expect("file"), b"{}");
        assert_eq!(fs::read_dir(dir).expect("dir").count(), 1, "no temp file is left");
    }

    /// Codex's hook file with Mini's group in it.
    fn codex_group(command: &str) -> Value {
        json!({ "hooks": [{
            "type": "command", "command": command, "timeout": 40,
            "statusMessage": "Waiting up to 30 seconds for your answer in Automater Mini"
        }] })
    }

    #[test]
    fn codex_runs_mini_through_whatever_shell_the_person_has() {
        // PowerShell cannot start a quoted path with arguments and cmd cannot
        // start `& "…"`: only this line works in both.
        let expected = if cfg!(windows) {
            r#"cmd /d /c call "/opt/Automater Mini/automater-mini" hook codex"#
        } else {
            r#""/opt/Automater Mini/automater-mini" hook codex"#
        };
        assert_eq!(codex_command(Path::new("/opt/Automater Mini/automater-mini")), expected);
    }

    #[test]
    fn codex_gets_one_group_at_the_end_and_only_where_codex_is() {
        let scratch = Scratch::new("hooks-codex");
        let (codex, exe) = (scratch.0.join(".codex"), exe(&scratch));
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        assert!(!codex.exists(), "no Codex here: nothing is written");
        assert!(!codex_installed(&codex, &exe));

        fs::create_dir_all(&codex).expect("codex");
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        let group = codex_group(&codex_command(&exe));
        assert_eq!(json_of(&codex_hooks_path(&codex)), json!({ "hooks": { "PermissionRequest": [group] } }));
        assert!(codex_installed(&codex, &exe));
        assert_eq!(remove_codex(&codex, &exe), Ok(()));
        assert_eq!(json_of(&codex_hooks_path(&codex)), json!({}));

        // Codex remembers what the person confirmed by its place in the list,
        // so Mini's group goes last and theirs keep their places.
        let theirs = json!({ "hooks": {
            "PermissionRequest": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "/usr/bin/check hook codex" }] }],
            "Stop": [{ "hooks": [{ "type": "command", "command": "echo done" }] }]
        }, "futureKey": true });
        fs::write(codex_hooks_path(&codex), theirs.to_string()).expect("hooks.json");
        assert!(!codex_installed(&codex, &exe));
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        let mut expected = theirs.clone();
        expected["hooks"]["PermissionRequest"] = json!([theirs["hooks"]["PermissionRequest"][0], group]);
        assert_eq!(json_of(&codex_hooks_path(&codex)), expected);
        let bytes = fs::read(codex_hooks_path(&codex)).expect("bytes");
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        assert_eq!(fs::read(codex_hooks_path(&codex)).expect("bytes"), bytes, "adding twice changes nothing");
        assert_eq!(remove_codex(&codex, &exe), Ok(()));
        assert_eq!(json_of(&codex_hooks_path(&codex)), theirs, "back to what the person had");
    }

    #[test]
    fn a_codex_group_of_a_mini_that_moved_is_pointed_here_in_its_place() {
        let scratch = Scratch::new("hooks-codex-moved");
        let (codex, exe) = (scratch.0.join(".codex"), exe(&scratch));
        let old = scratch.0.join("old place").join(exe.file_name().expect("name"));
        let theirs = json!({ "hooks": [{ "type": "command", "command": "echo hi" }] });
        fs::create_dir_all(&codex).expect("codex");
        fs::write(
            codex_hooks_path(&codex),
            json!({ "hooks": { "PermissionRequest": [codex_group(&codex_command(&old)), theirs] } }).to_string(),
        )
        .expect("hooks.json");
        assert!(!codex_installed(&codex, &exe));
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        assert_eq!(
            json_of(&codex_hooks_path(&codex)),
            json!({ "hooks": { "PermissionRequest": [codex_group(&codex_command(&exe)), theirs] } })
        );
    }

    #[test]
    fn a_codex_file_that_is_not_hooks_is_left_alone() {
        let scratch = Scratch::new("hooks-codex-strange");
        let (codex, exe) = (scratch.0.join(".codex"), exe(&scratch));
        fs::create_dir_all(&codex).expect("codex");
        for strange in ["{ torn", "[]", r#"{"hooks": {"PermissionRequest": 1}}"#] {
            fs::write(codex_hooks_path(&codex), strange).expect("strange");
            assert_eq!(install_codex(&codex, &exe), Err(NOT_INSTALLED.into()), "{strange}");
            assert_eq!(fs::read_to_string(codex_hooks_path(&codex)).expect("same"), strange);
            assert!(!codex_installed(&codex, &exe));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_codex_file_stays_a_link() {
        let scratch = Scratch::new("hooks-codex-link");
        let (codex, exe) = (scratch.0.join(".codex"), exe(&scratch));
        let kept = scratch.0.join("dotfiles/hooks.json");
        fs::create_dir_all(&codex).expect("codex");
        fs::create_dir_all(kept.parent().expect("dir")).expect("dotfiles");
        fs::write(&kept, "{}").expect("kept");
        std::os::unix::fs::symlink(&kept, codex_hooks_path(&codex)).expect("link");
        assert_eq!(install_codex(&codex, &exe), Ok(()));
        assert!(fs::symlink_metadata(codex_hooks_path(&codex)).expect("link").file_type().is_symlink());
        assert_eq!(json_of(&kept)["hooks"]["PermissionRequest"].as_array().map(Vec::len), Some(1));
    }
}
