// SPDX-License-Identifier: MPL-2.0
//! Mini's independent on-disk dictation and spoken-agent ledgers.

use crate::state::Take;
use automater_dictation::history;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering}, Mutex, MutexGuard, PoisonError},
};

pub const HISTORY_KEEP: usize = 200;
const AGENT_KEEP: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLine {
    pub id: String,
    pub text: String,
    pub at: String,
    pub voice: String,
    pub duration_ms: u64,
    pub volume: f32,
}

#[derive(Serialize)]
pub struct RecentActivity {
    pub takes: Vec<Take>,
    pub agents: Vec<AgentLine>,
}

#[derive(Default)]
struct Ledger {
    io: Mutex<()>,
    generation: AtomicU64,
}

impl Ledger {
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.io.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn clear(&self, path: &Path) -> io::Result<()> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        // Try all copies, including a temporary file interrupted by a shutdown.
        let rotated = remove_if_present(&path.with_extension("jsonl.1"));
        let temp = remove_if_present(&path.with_extension("jsonl.tmp"));
        let live = remove_if_present(path);
        rotated.and(temp).and(live)
    }
}

pub struct ActivityStore {
    app_data_dir: PathBuf,
    takes: Ledger,
    agents: Ledger,
    revision: AtomicU64,
}

impl ActivityStore {
    pub fn new(app_data_dir: PathBuf) -> Self {
        Self { app_data_dir, takes: Ledger::default(), agents: Ledger::default(), revision: AtomicU64::new(0) }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn take_generation(&self) -> u64 {
        self.takes.generation()
    }

    pub fn agent_generation(&self) -> u64 {
        self.agents.generation()
    }

    pub fn recent_takes(&self, limit: usize) -> Vec<Take> {
        let _lock = self.takes.lock();
        history::read_recent(&self.app_data_dir, limit)
            .into_iter()
            .filter_map(|entry| crate::ipc_json::from_automater_value(&entry).ok())
            .collect()
    }

    pub fn recent_agents(&self, limit: usize) -> Vec<AgentLine> {
        let _lock = self.agents.lock();
        let path = self.agent_path();
        let read = |path| fs::read_to_string(path).unwrap_or_default();
        let live = read(&path);
        let rotated = read(&path.with_extension("jsonl.1"));
        live.lines().rev().chain(rotated.lines().rev())
            .filter_map(|line| serde_json::from_str(line).ok())
            .take(limit.clamp(1, AGENT_KEEP))
            .collect()
    }

    pub fn append_take(&self, generation: u64, take: &Take) -> Result<(), ()> {
        let _lock = self.takes.lock();
        if generation != self.take_generation() {
            return Ok(());
        }
        let entry = crate::ipc_json::to_automater_value(take).map_err(|_| ())?;
        history::append_entry(&self.app_data_dir, &entry).map_err(|_| ())?;
        self.changed();
        if trim(&history::history_path(&self.app_data_dir), HISTORY_KEEP).is_err() {
            eprintln!("[mini] activity: could not trim dictation history");
        }
        Ok(())
    }

    /// Replaces the most recent take with matching `id` in the local history ledger
    /// (used when retroactively reformatting or undoing a spoken snippet).
    pub fn update_take(&self, updated: &Take) -> io::Result<()> {
        let _lock = self.takes.lock();
        let path = history::history_path(&self.app_data_dir);
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut lines: Vec<String> = raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let Some(pos) = lines.iter().rposition(|line| {
            serde_json::from_str::<Take>(line).is_ok_and(|existing| existing.id == updated.id)
        }) else {
            return Ok(());
        };
        lines[pos] = serde_json::to_string(updated)?;
        let mut out = lines.join("\n");
        out.push('\n');
        let temp = path.with_extension("jsonl.tmp");
        private_file(&temp, false)?.write_all(out.as_bytes())?;
        fs::rename(&temp, &path).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        self.changed();
        Ok(())
    }

    pub fn append_agent(&self, generation: u64, line: &AgentLine) -> io::Result<()> {
        let _lock = self.agents.lock();
        if generation != self.agent_generation() {
            return Ok(());
        }
        fs::create_dir_all(&self.app_data_dir)?;
        let path = self.agent_path();
        let mut json = serde_json::to_vec(line)?;
        json.push(b'\n');
        private_file(&path, true)?.write_all(&json)?;
        self.changed();
        trim(&path, AGENT_KEEP)
    }

    pub fn clear_takes(&self) -> io::Result<()> {
        let _lock = self.takes.lock();
        let result = self.takes.clear(&history::history_path(&self.app_data_dir));
        self.changed();
        result
    }

    pub fn clear(&self) -> io::Result<()> {
        let _agents = self.agents.lock();
        let _takes = self.takes.lock();
        let takes = self.takes.clear(&history::history_path(&self.app_data_dir));
        let agents = self.agents.clear(&self.agent_path());
        self.changed();
        takes.and(agents)
    }

    fn agent_path(&self) -> PathBuf {
        self.app_data_dir.join("agent-activity.jsonl")
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
    })
}

fn private_file(path: &Path, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).append(append).truncate(!append);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Keeps the newest `keep` lines (temp file, then rename) and drops the
/// crate's size-rotated `.1` slot, which would hold older takes.
fn trim(path: &Path, keep: usize) -> io::Result<()> {
    remove_if_present(&path.with_extension("jsonl.1"))?;
    let raw = fs::read_to_string(&path)?;
    let lines: Vec<&str> = raw.lines().filter(|line| !line.trim().is_empty()).collect();
    if lines.len() <= keep {
        return Ok(());
    }
    let mut kept = lines[lines.len() - keep..].join("\n");
    kept.push('\n');
    let temp = path.with_extension("jsonl.tmp");
    private_file(&temp, false)?.write_all(kept.as_bytes())?;
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;

    fn agent(n: usize) -> AgentLine {
        AgentLine {
            id: n.to_string(), text: "played line".into(), at: "2026-11-22T12:00:00Z".into(),
            voice: "af_heart".into(), duration_ms: 1000, volume: 1.0,
        }
    }

    #[test]
    fn agent_retention_is_separate_and_clear_invalidates_in_flight_writes() {
        let dir = Scratch::new("voice-activity");
        let store = ActivityStore::new(dir.0.clone());
        let take = Take {
            id: "take-1".into(), text: "dictated words".into(), at: "2026-11-22T12:00:00Z".into(),
            ts: None, engine: "local".into(), model: "parakeet".into(), inserted: false,
            duration_ms: Some(3000), kept: Some(true),
            raw_text: None, dictionary_text: None, snippet_triggered: None, snippet_warning: None, lens: None, routed_to_pad: None,
        };
        let take_generation = store.take_generation();
        let agent_generation = store.agent_generation();
        store.append_take(take_generation, &take).expect("take");
        for n in 0..205 {
            store.append_agent(agent_generation, &agent(n)).expect("agent");
        }
        let agents = store.recent_agents(300);
        assert_eq!(agents.len(), AGENT_KEEP);
        assert_eq!(agents[0].id, "204");
        assert_eq!(agents[AGENT_KEEP - 1].id, "5");
        assert_eq!(store.recent_takes(200), [take.clone()]);

        let take_path = history::history_path(&dir.0);
        let agent_path = store.agent_path();
        for path in [&agent_path, &take_path] {
            fs::copy(path, path.with_extension("jsonl.1")).expect("rotation");
            fs::copy(path, path.with_extension("jsonl.tmp")).expect("temp");
        }
        std::thread::scope(|threads| {
            threads.spawn(|| {
                store.append_take(take_generation, &take).expect("old take");
                store.append_agent(agent_generation, &agent(1)).expect("old agent");
            });
            store.clear().expect("clear");
        });
        for path in [&agent_path, &take_path] {
            assert!(!path.exists());
            assert!(!path.with_extension("jsonl.1").exists());
            assert!(!path.with_extension("jsonl.tmp").exists());
        }
        assert!(store.recent_agents(200).is_empty());
        assert!(store.recent_takes(200).is_empty());
        store.append_agent(store.agent_generation(), &agent(206)).expect("post-clear agent");
        assert_eq!(store.recent_agents(200)[0].id, "206");
    }
}
