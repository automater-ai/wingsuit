// SPDX-License-Identifier: Apache-2.0
//! Finds the AI chats that changed within a day, cheaply enough to ask every few seconds.
//!
//! Nearly the whole cost of a Watchtower scan was finding the files: one PC held 2,700 chats, of
//! which 66 had changed within the day. So each chat folder is walked once, and after that only
//! the newest chats found in it are looked at, plus what may hold a new one:
//! - in a local Windows folder, the files that Windows reports as changed,
//! - in any other, the folders whose date says that something was added since the last look.
//! Now and then everything is walked again for what both miss: someone continues a chat that is not
//! among the newest, on Linux or with a tool that keeps its file open.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Instant, UNIX_EPOCH},
};

use automater_std::watch::{Error as WatchError, EventKind, RecursiveMode, WatchEvent, Watcher};

use crate::boss::{file_mtime_and_size, ACTIVE_WINDOW_MS};

/// Walking one folder may take at most about a thousandth of the time.
const WALK_GAP_PER_COST: u64 = 1000;
const MIN_WALK_GAP_MS: u64 = 60 * 1000;
const MAX_WALK_GAP_MS: u64 = 15 * 60 * 1000;
/// How far the clock of a Linux system may be off, and how long a tool may take to put the chat
/// into a folder that it just made.
const DATE_SLACK_MS: u64 = 2 * 60 * 1000;
/// The newest chats per folder, also those older than a day, are looked at between walks: large
/// enough that bursts of subagent / approval-judge logs never evict active parent chats.
const MAX_CHATS: usize = 160;

/// Date (Unix ms), size and path of a chat file.
pub(crate) type ChatFile = (u64, u64, PathBuf);

/// One entry of a folder with the date and size that the listing itself carries: asking again for
/// every file was most of a walk's cost on Windows. Links are followed.
pub(crate) struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub mtime_ms: u64,
    pub size: u64,
}

pub(crate) fn list_dir(dir: &Path) -> impl Iterator<Item = Entry> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        let path = entry.path();
        let mut meta = entry.metadata().ok()?;
        if meta.is_symlink() {
            meta = fs::metadata(&path).ok()?;
        }
        Some(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            mtime_ms: meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64,
            size: meta.len(),
            path,
        })
    })
}

/// What a walk may conclude from the dates in a listing.
#[derive(Clone, Copy)]
pub(crate) struct Dates {
    /// The dates are current. In a local Windows folder they are not: a folder keeps its old date
    /// in the listing above it until someone opens it, and an open file until it is closed.
    pub live: bool,
    /// A folder with an older date got no new entry: skip it.
    pub groups_since_ms: u64,
    /// The same for the folder of a single chat, if the tool renews its date with every change.
    pub chats_since_ms: u64,
}

/// The chats that earlier looks found, per chat folder.
#[derive(Default)]
pub(crate) struct ChatFiles {
    /// Let Windows report changes, for a caller that keeps asking.
    pub watch: bool,
    /// Walk every folder now.
    pub walk_all: bool,
    folders: HashMap<PathBuf, Folder>,
}

#[derive(Default)]
struct Folder {
    /// With the time when each was last asked for its date.
    chats: Vec<(u64, ChatFile)>,
    looked_at_ms: u64,
    walked_at_ms: u64,
    walk_gap_ms: u64,
    watch: Option<FolderWatch>,
}

impl ChatFiles {
    /// The chats below `root` that changed within the last day, newest first. `find` walks `root`
    /// and adds the date and path of every chat that its [`Dates`] do not rule out.
    pub(crate) fn active(
        &mut self,
        root: &Path,
        now_ms: u64,
        find: impl Fn(&Path, Dates, &mut Vec<(u64, PathBuf)>),
    ) -> Vec<ChatFile> {
        let day_ago_ms = now_ms.saturating_sub(ACTIVE_WINDOW_MS);
        let live = cfg!(not(windows)) || root.to_string_lossy().starts_with(LINUX_SHARE);
        let folder = self.folders.entry(root.to_path_buf()).or_default();
        let last_look_ms = folder.looked_at_ms.min(now_ms).saturating_sub(DATE_SLACK_MS);
        folder.looked_at_ms = now_ms;
        let reported = folder.reported_changes();
        let news = folder.is_news(root, &reported);
        // `abs_diff`, so that a clock that was set back cannot stop the walks.
        let its_turn = now_ms.abs_diff(folder.walked_at_ms) >= folder.walk_gap_ms;

        let mut found = Vec::new();
        if news || its_turn || self.walk_all {
            if self.watch && !live && folder.watch.is_none() {
                folder.watch = FolderWatch::start(root);
            }
            let chats_since_ms = if live { now_ms.saturating_sub(7 * ACTIVE_WINDOW_MS) } else { 0 };
            let started = Instant::now();
            find(root, Dates { live, groups_since_ms: 0, chats_since_ms }, &mut found);
            let cost_ms = started.elapsed().as_millis() as u64;
            folder.walked_at_ms = now_ms;
            folder.walk_gap_ms = (cost_ms * WALK_GAP_PER_COST).clamp(MIN_WALK_GAP_MS, MAX_WALK_GAP_MS);
            if let Some(watch) = &mut folder.watch {
                for (_, path) in &found {
                    watch.others.remove(path);
                }
            }
            folder.chats.clear();
        } else if live {
            let since = Dates { live, groups_since_ms: last_look_ms, chats_since_ms: last_look_ms };
            find(root, since, &mut found);
            found.retain(|(date, path)| *date >= day_ago_ms && !folder.knows(path));
        }
        found.sort_by(|a, b| b.0.cmp(&a.0));
        found.truncate(MAX_CHATS);

        let mut failed = false;
        for (asked_at_ms, chat) in &mut folder.chats {
            // The longer a chat has been quiet, the later it may be looked at: 2 s after an hour,
            // 9 s after a day, 25 s after a week.
            let may_wait = now_ms.abs_diff(*asked_at_ms) < now_ms.saturating_sub(chat.0).isqrt();
            if may_wait && !reported.contains(&chat.2) {
                continue;
            }
            match file_mtime_and_size(&chat.2) {
                Some((date, size)) => {
                    *asked_at_ms = now_ms;
                    (chat.0, chat.1) = (date, size);
                }
                None => failed = true,
            }
        }
        for (_, path) in found {
            match file_mtime_and_size(&path) {
                Some((date, size)) => folder.chats.push((now_ms, (date, size, path))),
                None => failed = true,
            }
        }
        if failed {
            // Deleted, or an error that passes: a walk tells soon. Until then the chat stays.
            folder.walk_gap_ms = folder.walk_gap_ms.min(MIN_WALK_GAP_MS);
        }
        folder.chats.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
        folder.chats.truncate(MAX_CHATS);
        folder.chats.iter().map(|(_, chat)| chat.clone()).filter(|chat| chat.0 >= day_ago_ms).collect()
    }
}

impl Folder {
    fn knows(&self, path: &Path) -> bool {
        self.chats.iter().any(|(_, chat)| chat.2 == path)
    }

    fn reported_changes(&self) -> HashSet<PathBuf> {
        let changed = self.watch.as_ref().map(|watch| watch.changed.lock().unwrap_or_else(|e| e.into_inner()));
        changed.map(|mut changed| std::mem::take(&mut *changed)).unwrap_or_default()
    }

    /// True when Windows reported a change that the known chats do not explain.
    fn is_news(&mut self, root: &Path, reported: &HashSet<PathBuf>) -> bool {
        if reported.contains(root) {
            // Reports were lost or have ended: start over, but not at every look. A drive that
            // cannot report changes says so after each start.
            self.watch = None;
            self.walk_gap_ms /= 10;
        }
        let unknown: Vec<&PathBuf> = reported.iter().filter(|path| !self.knows(path)).collect();
        let Some(watch) = &mut self.watch else {
            return false;
        };
        if watch.others.len() > 4096 {
            watch.others.clear();
        }
        // No short circuit: every one of them has to be remembered.
        unknown.into_iter().filter(|path| watch.others.insert(PathBuf::clone(path))).count() > 0
    }
}

/// The files in one folder tree that Windows reports as changed. Costs nothing while none does.
struct FolderWatch {
    _watcher: Watcher,
    /// Since the last look. The watched folder itself stands for lost reports.
    changed: Arc<Mutex<HashSet<PathBuf>>>,
    /// Files that a walk did not take for a chat: more changes to them say nothing new.
    others: HashSet<PathBuf>,
}

impl FolderWatch {
    fn start(root: &Path) -> Option<Self> {
        let changed = Arc::<Mutex<HashSet<PathBuf>>>::default();
        let sink = Arc::clone(&changed);
        let mut watcher = Watcher::new(move |event: Result<WatchEvent, WatchError>| {
            let Ok(event) = event else { return };
            let lost = event.kind == EventKind::Rescan;
            let may_be_chat = |path: &PathBuf| path.extension().is_some_and(|ext| ext == "jsonl" || ext == "json");
            if event.kind != EventKind::Remove {
                sink.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(event.paths.into_iter().filter(|path| lost || may_be_chat(path)));
            }
        })
        .ok()?;
        watcher.watch(root, RecursiveMode::Recursive).ok()?;
        Some(Self { _watcher: watcher, changed, others: HashSet::new() })
    }
}

/// Where Windows shows the files of its Linux (WSL) systems.
const LINUX_SHARE: &str = r"\\wsl.localhost\";

/// The Linux systems whose chats may be read, from the output of `wsl.exe --list --running`.
///
/// Only running ones: opening a folder of a stopped system starts it, and no chat in it can wait
/// for an answer. Only `installed` ones, because `wsl.exe` prints a sentence when none runs.
#[cfg(any(windows, test))]
fn readable_linux_systems(running: &[u8], installed: &[String]) -> Vec<String> {
    // `wsl.exe` writes UTF-16 unless `WSL_UTF8` is set.
    let text = if running.contains(&0) {
        let units: Vec<u16> = running.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(running).into_owned()
    };
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            // Like chat discovery, leave Docker's own and disposable Automater QA systems alone.
            installed.iter().any(|known| known == name)
                && !lower.starts_with("docker-desktop")
                && !lower.starts_with("automater-qa-")
        })
        .take(6)
        .map(str::to_owned)
        .collect()
}

/// Home folders of the Linux systems that run right now, `None` when Windows did not say.
///
/// Ask right before each look. Nothing cheaper tells safely that a system has stopped: even a
/// question about a file that is still open starts it again.
/// ponytail: a system that stops in the fraction of a second between this answer and the look is
/// still started again. Only a reader inside the system could avoid that.
#[cfg(windows)]
pub(crate) fn running_linux_homes() -> Option<Vec<PathBuf>> {
    use automater_std::winreg::{enums::HKEY_CURRENT_USER, RegKey};
    use std::{collections::BTreeMap, time::Duration};

    /// Home folder per running system, and when it was asked for.
    static HOMES: Mutex<BTreeMap<String, (Option<PathBuf>, Instant)>> = Mutex::new(BTreeMap::new());
    /// A system that is just starting may not answer in time. An unused one stops 15 s after its
    /// last use at the earliest, so asking more often than that would keep it running.
    const ASK_AGAIN: Duration = Duration::from_secs(20);

    let mut installed: Vec<String> = Vec::new();
    if let Ok(systems) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Lxss") {
        let names = systems.enum_keys().flatten().map(|id| systems.open_subkey(id)?.get_value("DistributionName"));
        installed.extend(names.flatten());
    }
    if installed.is_empty() {
        // Nothing to ask, and `wsl.exe` may offer to install one.
        return Some(Vec::new());
    }
    let running = readable_linux_systems(&run_wsl(&["--list", "--running", "--quiet"])?, &installed);
    let mut homes = HOMES.lock().unwrap_or_else(|e| e.into_inner());
    homes.retain(|system, (home, asked)| running.contains(system) && (home.is_some() || asked.elapsed() < ASK_AGAIN));
    let mut found = Vec::new();
    for system in running {
        let (home, _) = homes.entry(system).or_insert_with_key(|system| {
            let home = run_wsl(&["-d", system, "-e", "sh", "-c", "printf %s \"$HOME\""])
                .map(|out| String::from_utf8_lossy(&out).trim().replace('/', "\\"))
                .filter(|home| home.len() > 1 && home.starts_with('\\'))
                .map(|home| PathBuf::from(format!("{LINUX_SHARE}{system}{home}")));
            (home, Instant::now())
        });
        found.extend(home.clone());
    }
    Some(found)
}

#[cfg(not(windows))]
pub(crate) fn running_linux_homes() -> Option<Vec<PathBuf>> {
    Some(Vec::new())
}

/// Output of a short `wsl.exe` call, `None` when it failed or took too long.
#[cfg(windows)]
fn run_wsl(args: &[&str]) -> Option<Vec<u8>> {
    use automater_std::process::ChildExt;
    use std::{
        io::Read,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::Duration,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new("wsl.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let Ok(Some(status)) = child.wait_timeout(Duration::from_secs(4)) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let mut out = Vec::new();
    child.stdout.take()?.read_to_end(&mut out).ok()?;
    status.success().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_walked_once_and_then_only_now_and_then() {
        let dir = std::env::temp_dir().join(format!("wingsuit-chat-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        // How far back each walk went: 0 for a full one.
        let walks = std::cell::RefCell::new(Vec::new());
        let find = |root: &Path, dates: Dates, found: &mut Vec<(u64, PathBuf)>| {
            walks.borrow_mut().push(dates.groups_since_ms);
            found.extend(list_dir(root).map(|file| (file.mtime_ms, file.path)));
        };
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        // Sizes of the chats that a look found, and how many full walks it took.
        let look = |files: &mut ChatFiles, after_ms: u64| {
            let chats = files.active(&dir, now + after_ms, find);
            let full = walks.borrow_mut().drain(..).filter(|since| *since == 0).count();
            (chats.iter().map(|chat| chat.1).collect::<Vec<_>>(), full)
        };

        let mut files = ChatFiles::default();
        write("a.jsonl", "1");
        assert_eq!(look(&mut files, 0), (vec![1], 1));
        write("a.jsonl", "123");
        assert_eq!(look(&mut files, 2_000), (vec![3], 0), "sees the change without a walk");
        assert_eq!(look(&mut files, MIN_WALK_GAP_MS - 1), (vec![3], 0));
        assert_eq!(look(&mut files, MAX_WALK_GAP_MS), (vec![3], 1));
        files.walk_all = true;
        assert_eq!(look(&mut files, MAX_WALK_GAP_MS + 2_000), (vec![3], 1), "a person asked");
        files.walk_all = false;
        assert_eq!(look(&mut files, 0), (vec![3], 1), "the clock was set back");
        assert_eq!(look(&mut files, ACTIVE_WINDOW_MS + 60_000), (vec![], 1), "a day later");

        let mut files = ChatFiles::default();
        assert_eq!(look(&mut files, 0), (vec![3], 1));
        files.folders.get_mut(&dir).unwrap().walk_gap_ms = MAX_WALK_GAP_MS;
        fs::remove_file(dir.join("a.jsonl")).unwrap();
        assert_eq!(look(&mut files, 2_000), (vec![3], 0), "a chat that cannot be read right now stays");
        assert_eq!(look(&mut files, MIN_WALK_GAP_MS), (vec![], 1), "but soon a walk tells that it is gone");

        // What a drive that cannot report changes says each time the watch starts.
        files.folders.get_mut(&dir).unwrap().watch = Some(FolderWatch {
            _watcher: Watcher::new(|_: Result<WatchEvent, WatchError>| {}).unwrap(),
            changed: Arc::new(Mutex::new(HashSet::from([dir.clone()]))),
            others: HashSet::new(),
        });
        assert_eq!(look(&mut files, MIN_WALK_GAP_MS + 2_000), (vec![], 0), "no walk at every look");
        assert_eq!(look(&mut files, MIN_WALK_GAP_MS + 6_000), (vec![], 1), "but one soon");

        let _ = fs::remove_dir_all(&dir);
    }

    /// A chat file that was last changed `hours` ago.
    fn write_old(path: &Path, text: &str, hours: u64) {
        fs::write(path, text).unwrap();
        let date = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
        fs::File::options().append(true).open(path).unwrap().set_modified(date).unwrap();
    }

    fn sizes(files: &mut ChatFiles, dir: &Path, now_ms: u64) -> Vec<u64> {
        let find = |root: &Path, _: Dates, found: &mut Vec<(u64, PathBuf)>| {
            found.extend(list_dir(root).map(|file| (file.mtime_ms, file.path)));
        };
        files.active(dir, now_ms, find).iter().map(|chat| chat.1).collect()
    }

    #[test]
    fn a_quiet_chat_is_looked_at_less_often() {
        let dir = std::env::temp_dir().join(format!("wingsuit-quiet-chat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let chat = dir.join("a.jsonl");
        let mut files = ChatFiles::default();
        write_old(&chat, "1", 1);
        assert_eq!(sizes(&mut files, &dir, now), [1]);
        write_old(&chat, "123", 1);
        assert_eq!(sizes(&mut files, &dir, now + 1_000), [1]);
        assert_eq!(sizes(&mut files, &dir, now + 2_000), [3]);

        let mut files = ChatFiles::default();
        write_old(&chat, "1", 72);
        assert!(sizes(&mut files, &dir, now).is_empty(), "too old to show");
        write_old(&chat, "123", 0);
        assert!(sizes(&mut files, &dir, now + 10_000).is_empty());
        assert_eq!(sizes(&mut files, &dir, now + 20_000), [3], "someone went on with it, seen without a walk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_new_and_changed_chats() {
        let dir = std::env::temp_dir().join(format!("wingsuit-watched-chats-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let mut files = ChatFiles { watch: true, ..ChatFiles::default() };
        write_old(&dir.join("a.jsonl"), "1", 1);
        assert_eq!(sizes(&mut files, &dir, now), [1]);
        // Always at the same time, so that neither a walk nor the old chat ever gets its turn.
        let mut wait_for = |name: &str, text: &str, want: &[u64]| {
            let started = Instant::now();
            while sizes(&mut files, &dir, now) != want {
                assert!(started.elapsed().as_secs() < 5, "Windows did not report {name}");
                // More than once: the watch misses what happens while it starts.
                write_old(&dir.join(name), text, 1);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait_for("a.jsonl", "123", &[3]);
        wait_for("b.jsonl", "12345", &[5, 3]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_question_that_failed_is_no_answer() {
        assert!(run_wsl(&["--no-such-option"]).is_none());
    }

    #[test]
    fn only_running_linux_systems_are_read_and_never_docker_or_qa_ones() {
        let utf16 = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let names = ["Stopped", "Debian", "docker-desktop", "Automater-QA-Demo", "Ubuntu-24.04"];
        let installed = names.map(str::to_owned);
        let running = names[1..].join("\r\n") + "\r\n\r\n";
        assert_eq!(readable_linux_systems(&utf16(&running), &installed), ["Debian", "Ubuntu-24.04"]);
        assert_eq!(readable_linux_systems(running.as_bytes(), &installed), ["Debian", "Ubuntu-24.04"]);
        assert!(readable_linux_systems(&utf16("There are no running distributions.\r\n"), &installed).is_empty());
    }
}
