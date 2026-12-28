// SPDX-License-Identifier: MPL-2.0
//! Model downloads from inside Mini: the first-run models, and talk back's
//! voice (one [`Downloads`] each). Start downloads the missing models of its
//! list one after another on one dedicated thread; Pause sets the cancel
//! flag and leaves the partial file, so the next Start resumes it. Every
//! model honours the shared `<model id>.download.lock` the way Lite does: a
//! live lock of another app means that model is not started
//! (`download_busy`); a stale one, or Mini's own, is broken first. On a
//! failure Mini removes its own lock, marks the file `error` and stops
//! (`download_failed`).
//!
//! The window sees progress as `models.files[]`, at most four `mini://state`
//! a second. Readiness always comes from disk, so the second speech model
//! landing turns `models.ready` on and dictation works without a restart.

use crate::{
    dictation::Notify,
    state::{FileState, ModelsState, MINI_APP},
};
use automater_dictation::owner_lock::SharedPaths;
use automater_voice_models::{
    download::{
        self, break_stale_download_lock, is_download_lock_owned_by, is_download_lock_stale,
        model_download_lock_path, read_download_lock, resolve_voice_model_ready, DownloadIdentity,
        DownloadPaths, DownloadProgress,
    },
    VoiceModelCatalogEntry,
};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// Who Mini's download locks name.
pub const MINI_DOWNLOAD: DownloadIdentity = DownloadIdentity {
    app_id: MINI_APP.app_id,
    owner_label: MINI_APP.owner_label,
};
/// Four `mini://state` a second at most.
const EMIT_GAP: Duration = Duration::from_millis(250);

/// Installs one model into `paths.models_dir`, telling `progress` the
/// model's bytes on disk so far. A cancel flag set mid-way ends it with an
/// error and leaves the partial file. The real one is [`Downloader`]; tests
/// bring a fake, so no test touches the network.
pub trait Fetch: Send + Sync {
    fn fetch(
        &self,
        entry: &VoiceModelCatalogEntry,
        paths: &DownloadPaths,
        cancel: &Arc<AtomicBool>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), String>;
}

/// The shared downloader, driven to completion on the calling thread as Lite
/// does (it is async and does blocking file work).
pub struct Downloader;

impl Fetch for Downloader {
    fn fetch(
        &self,
        entry: &VoiceModelCatalogEntry,
        paths: &DownloadPaths,
        cancel: &Arc<AtomicBool>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), String> {
        let mut on_progress = |event: DownloadProgress<'_>| {
            if let DownloadProgress::Downloading { received_bytes, .. } = event {
                progress(received_bytes);
            }
            Ok(())
        };
        tauri::async_runtime::block_on(download::download_model(entry, paths, MINI_DOWNLOAD, cancel, &mut on_progress))
            .map_err(|error| format!("{error:#}"))
    }
}

/// No downloader (a host built for tests).
pub struct NoFetch;

impl Fetch for NoFetch {
    fn fetch(&self, _: &VoiceModelCatalogEntry, _: &DownloadPaths, _: &Arc<AtomicBool>, _: &mut dyn FnMut(u64)) -> Result<(), String> {
        Err("no downloader".into())
    }
}

/// What a run needs, gathered by the host when Start is pressed.
pub struct DownloadSetup {
    /// In order; the installed ones are skipped.
    pub models: Vec<VoiceModelCatalogEntry>,
    pub fetch: Arc<dyn Fetch>,
    pub models_dir: PathBuf,
    pub shared: SharedPaths,
    pub notify: Notify,
}

#[derive(Default)]
struct Progress {
    /// What the window shows for a model Mini is (or was) downloading.
    files: HashMap<String, (FileState, u64)>,
    paused: bool,
    /// The running run's cancel flag.
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
pub struct Downloads {
    progress: Arc<Mutex<Progress>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Downloads {
    /// Starts the missing models of the list in order. The receiver answers
    /// when the run ends: `Ok` (done or paused), `download_failed`,
    /// `download_busy`. `None`: a run is already going.
    pub fn start(&self, setup: DownloadSetup) -> Option<Receiver<Result<(), String>>> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut progress = lock(&self.progress);
            if progress.cancel.is_some() {
                return None;
            }
            progress.cancel = Some(Arc::clone(&cancel));
            progress.paused = false;
        }
        let (done, answer) = mpsc::channel();
        let shared = Arc::clone(&self.progress);
        let spawned = thread::Builder::new()
            .name("mini-models-download".into())
            .spawn(move || {
                let outcome = run(&setup, &shared, &cancel);
                lock(&shared).cancel = None;
                (setup.notify)();
                let _ = done.send(outcome);
            });
        if spawned.is_err() {
            lock(&self.progress).cancel = None;
            let (done, answer) = mpsc::channel();
            let _ = done.send(Err("download_failed".to_string()));
            return Some(answer);
        }
        Some(answer)
    }

    /// Pause: the running model stops at its next chunk, its partial stays.
    pub fn pause(&self) {
        if let Some(cancel) = lock(&self.progress).cancel.as_ref() {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    /// What Mini last did with one model: its state and bytes so far.
    pub fn progress_of(&self, id: &str) -> Option<(FileState, u64)> {
        lock(&self.progress).files.get(id).copied()
    }

    /// `models` (read from disk) with the progress of Mini's own downloads.
    pub fn overlay(&self, mut models: ModelsState) -> ModelsState {
        let progress = lock(&self.progress);
        for file in models.files.iter_mut().filter(|file| file.state != FileState::Ready) {
            if let Some((state, done)) = progress.files.get(&file.id) {
                file.state = *state;
                file.done_bytes = (*done).min(file.total_bytes);
            }
        }
        models.done_bytes = models.files.iter().map(|file| file.done_bytes).sum();
        models.paused = progress.paused && !models.ready;
        models
    }
}

/// Emits at most once per [`EMIT_GAP`]; the end of the run always emits.
struct Throttle<'a> {
    notify: &'a Notify,
    last: Option<Instant>,
}

impl Throttle<'_> {
    fn tick(&mut self) {
        if self.last.is_none_or(|last| last.elapsed() >= EMIT_GAP) {
            (self.notify)();
            self.last = Some(Instant::now());
        }
    }
}

fn run(setup: &DownloadSetup, shared: &Mutex<Progress>, cancel: &Arc<AtomicBool>) -> Result<(), String> {
    let set = |id: &str, state: FileState, done: Option<u64>| {
        let mut progress = lock(shared);
        let entry = progress.files.entry(id.to_string()).or_insert((state, 0));
        entry.0 = state;
        if let Some(done) = done {
            entry.1 = done;
        }
    };
    let mut throttle = Throttle { notify: &setup.notify, last: None };
    let mut outcome = Ok(());
    for entry in &setup.models {
        let id = entry.id.as_str();
        if resolve_voice_model_ready(entry, &setup.models_dir).unwrap_or(false) {
            continue;
        }
        if cancel.load(Ordering::SeqCst) {
            set(id, FileState::Paused, None);
            lock(shared).paused = true;
            break;
        }
        // Lite's rule: a live lock of another app keeps its model; a stale
        // one, or this process's, is broken where Mini writes.
        let file_name = format!("{id}{}", download::VOICE_MODEL_DOWNLOAD_LOCK_SUFFIX);
        let lock_path = model_download_lock_path(&setup.shared.write_dir, id);
        let read_path = setup.shared.read_path(&file_name);
        if let Some(existing) = read_download_lock(&read_path) {
            if !is_download_lock_stale(&existing) && !is_download_lock_owned_by(&existing, MINI_DOWNLOAD) {
                eprintln!("[mini] models: another app is downloading {id}; not started");
                outcome = Err("download_busy".to_string());
                continue;
            }
            if read_path == lock_path {
                break_stale_download_lock(&lock_path, &existing);
            }
        }
        set(id, FileState::Downloading, None);
        throttle.tick();
        let paths = DownloadPaths { models_dir: setup.models_dir.clone(), lock_path: lock_path.clone() };
        let fetched = setup.fetch.fetch(entry, &paths, cancel, &mut |bytes| {
            set(id, FileState::Downloading, Some(bytes));
            throttle.tick();
        });
        if let Err(error) = fetched {
            // The downloader leaves its lock on an error; only Mini's own goes.
            if read_download_lock(&lock_path).is_some_and(|lock| is_download_lock_owned_by(&lock, MINI_DOWNLOAD)) {
                let _ = fs::remove_file(&lock_path);
            }
            if cancel.load(Ordering::SeqCst) {
                set(id, FileState::Paused, None);
                lock(shared).paused = true;
                return outcome;
            }
            eprintln!("[mini] models: {id} did not download: {error}");
            set(id, FileState::Error, None);
            return Err("download_failed".to_string());
        }
        set(id, FileState::Ready, None);
        throttle.tick();
    }
    outcome
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        paths::tests::Scratch,
        state::{first_run_entry, models_state, tests::install, voice_entry, voice_ready, FIRST_RUN_MODELS},
    };
    use automater_voice_models::download::{entry_total_bytes, VoiceModelDownloadLock};
    use std::sync::atomic::AtomicUsize;

    /// A downloader without the network: `steps` progress reports of equal
    /// size, `step` apart, resuming from its own partial marker, then the
    /// model's files and hash sidecars. It writes Mini's lock while it runs.
    pub(crate) struct FakeFetch {
        steps: u64,
        step: Duration,
        fail: Vec<&'static str>,
        calls: Mutex<Vec<(String, u64)>>,
    }

    impl FakeFetch {
        pub(crate) fn new(steps: u64, step: Duration) -> Self {
            Self { steps, step, fail: Vec::new(), calls: Mutex::new(Vec::new()) }
        }

        pub(crate) fn calls(&self) -> Vec<(String, u64)> {
            lock(&self.calls).clone()
        }
    }

    fn partial_marker(paths: &DownloadPaths, id: &str) -> PathBuf {
        paths.models_dir.join(format!("{id}.fake-partial"))
    }

    fn write_lock(path: &std::path::Path, id: &str, app_id: &str, pid: u32, heartbeat_at: &str) -> Vec<u8> {
        let lock = VoiceModelDownloadLock {
            version: 1,
            model_id: id.to_string(),
            app_id: app_id.to_string(),
            owner_label: Some("Automater Lite".to_string()),
            pid,
            heartbeat_at: heartbeat_at.to_string(),
            stale_timeout_ms: Some(download::MODEL_DOWNLOAD_STALE_TIMEOUT_MS),
            partial_path: None,
        };
        let raw = automater_json::to_vec(&lock).expect("lock");
        fs::create_dir_all(path.parent().expect("parent")).expect("lock dir");
        fs::write(path, &raw).expect("lock");
        raw
    }

    fn now() -> String {
        automater_std::time::OffsetDateTime::now_utc()
            .format(&automater_std::time::format_description::well_known::Rfc3339)
            .expect("now")
    }

    impl Fetch for FakeFetch {
        fn fetch(
            &self,
            entry: &VoiceModelCatalogEntry,
            paths: &DownloadPaths,
            cancel: &Arc<AtomicBool>,
            progress: &mut dyn FnMut(u64),
        ) -> Result<(), String> {
            let marker = partial_marker(paths, &entry.id);
            let mut done: u64 = fs::read_to_string(&marker).ok().and_then(|raw| raw.parse().ok()).unwrap_or(0);
            lock(&self.calls).push((entry.id.clone(), done));
            write_lock(&paths.lock_path, &entry.id, MINI_DOWNLOAD.app_id, std::process::id(), &now());
            let total = entry_total_bytes(entry);
            while done < total {
                if cancel.load(Ordering::SeqCst) {
                    fs::create_dir_all(&paths.models_dir).expect("models dir");
                    fs::write(&marker, done.to_string()).expect("partial");
                    return Err("Download cancelled.".into());
                }
                done = (done + total.div_ceil(self.steps)).min(total);
                progress(done);
                thread::sleep(self.step);
            }
            if self.fail.contains(&entry.id.as_str()) {
                return Err("Download failed for model: HTTP 500".into());
            }
            if entry.archive.is_some() {
                crate::state::tests::install_voice(&paths.models_dir);
            } else {
                install(&paths.models_dir, &entry.id);
            }
            let _ = fs::remove_file(&marker);
            let _ = fs::remove_file(&paths.lock_path);
            Ok(())
        }
    }

    struct Rig {
        scratch: Scratch,
        downloads: Downloads,
        fetch: Arc<FakeFetch>,
        notified: Arc<AtomicUsize>,
    }

    impl Rig {
        fn new(label: &str, fetch: FakeFetch) -> Self {
            Self {
                scratch: Scratch::new(label),
                downloads: Downloads::default(),
                fetch: Arc::new(fetch),
                notified: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn shared(&self) -> PathBuf {
            self.scratch.0.join("shared")
        }

        fn models_dir(&self) -> PathBuf {
            self.scratch.0.join("models")
        }

        fn start(&self) -> Option<Receiver<Result<(), String>>> {
            self.start_with(FIRST_RUN_MODELS.iter().filter_map(|(id, _, _)| first_run_entry(id)).collect())
        }

        fn start_with(&self, models: Vec<VoiceModelCatalogEntry>) -> Option<Receiver<Result<(), String>>> {
            let notified = Arc::clone(&self.notified);
            self.downloads.start(DownloadSetup {
                models,
                fetch: Arc::clone(&self.fetch) as Arc<dyn Fetch>,
                models_dir: self.models_dir(),
                shared: SharedPaths { write_dir: self.shared(), read_dirs: vec![self.shared()] },
                notify: Arc::new(move || {
                    notified.fetch_add(1, Ordering::SeqCst);
                }),
            })
        }

        fn models(&self) -> ModelsState {
            self.downloads.overlay(models_state(&self.models_dir()))
        }

        fn wait_for(&self, what: &str, done: impl Fn(&ModelsState) -> bool) -> ModelsState {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let models = self.models();
                if done(&models) {
                    return models;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {models:?}");
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn lock_path(&self, id: &str) -> PathBuf {
            model_download_lock_path(&self.shared(), id)
        }
    }

    fn answer(receiver: Receiver<Result<(), String>>) -> Result<(), String> {
        receiver.recv_timeout(Duration::from_secs(10)).expect("the run answers")
    }

    const IDS: [&str; 3] = ["parakeet-tdt-0.6b-v3", "streaming-zipformer-en-20m", "silero-vad-v5"];

    #[test]
    fn missing_models_download_one_after_another_and_turn_dictation_on() {
        let rig = Rig::new("downloads-sequence", FakeFetch::new(40, Duration::from_millis(5)));
        install(&rig.models_dir(), IDS[1]);
        assert!(!rig.models().ready);
        let started = Instant::now();
        let run = rig.start().expect("a run");
        assert!(rig.start().is_none(), "one run at a time");
        let downloading = rig.wait_for("progress", |models| models.files[0].state == FileState::Downloading && models.done_bytes > models.files[1].total_bytes);
        assert!(downloading.files[0].done_bytes > 0 && !downloading.ready);
        assert_eq!(answer(run), Ok(()));
        let seconds = started.elapsed().as_secs_f64();

        let models = rig.models();
        assert!(models.ready, "the last model flips models.ready");
        assert!(models.files.iter().all(|file| file.state == FileState::Ready && file.done_bytes == file.total_bytes));
        assert_eq!(models.done_bytes, models.total_bytes);
        assert!(models_state(&rig.models_dir()).ready, "readiness is on disk, so a take can start");
        assert_eq!(
            rig.fetch.calls().iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            [IDS[0], IDS[2]],
            "in order, skipping what is installed"
        );
        let emits = rig.notified.load(Ordering::SeqCst);
        assert!((emits as f64) <= 4.0 * seconds + 2.0, "{emits} emits in {seconds:.2} s");
        assert!(IDS.iter().all(|id| !rig.lock_path(id).exists()));
    }

    #[test]
    fn pause_keeps_the_partial_and_start_resumes_it() {
        let rig = Rig::new("downloads-pause", FakeFetch::new(200, Duration::from_millis(5)));
        let run = rig.start().expect("a run");
        rig.wait_for("some bytes", |models| models.files[0].done_bytes > 0);
        rig.downloads.pause();
        assert_eq!(answer(run), Ok(()));
        let paused = rig.models();
        assert!(paused.paused && !paused.ready);
        assert_eq!(paused.files[0].state, FileState::Paused);
        let kept = paused.files[0].done_bytes;
        assert!(kept > 0 && kept < paused.files[0].total_bytes, "{kept}");
        assert_eq!(paused.files[1].state, FileState::Missing, "the next model never started");
        assert!(!rig.lock_path(IDS[0]).exists(), "a pause removes Mini's lock");

        let run = rig.start().expect("resume");
        assert!(!rig.models().paused);
        rig.wait_for("downloading again", |models| models.files[0].state == FileState::Downloading || models.files[0].state == FileState::Ready);
        assert_eq!(answer(run), Ok(()));
        let calls = rig.fetch.calls();
        assert_eq!(calls[0], (IDS[0].to_string(), 0));
        assert_eq!(calls[1], (IDS[0].to_string(), kept), "the second start resumes the partial");
        assert!(rig.models().ready);
    }

    #[test]
    fn a_failure_marks_the_file_removes_minis_lock_and_stops() {
        let mut fetch = FakeFetch::new(4, Duration::from_millis(1));
        fetch.fail.push(IDS[1]);
        let rig = Rig::new("downloads-fail", fetch);
        assert_eq!(answer(rig.start().expect("a run")), Err("download_failed".into()));
        let models = rig.models();
        assert_eq!(
            models.files.iter().map(|file| file.state).collect::<Vec<_>>(),
            [FileState::Ready, FileState::Error, FileState::Missing]
        );
        assert!(!models.ready && !models.paused);
        assert!(!rig.lock_path(IDS[1]).exists(), "Mini's own lock is gone");
        assert_eq!(rig.fetch.calls().len(), 2, "nothing after the failure");
    }

    #[test]
    fn another_apps_live_download_lock_keeps_its_model_and_a_stale_one_does_not() {
        let rig = Rig::new("downloads-busy", FakeFetch::new(4, Duration::from_millis(1)));
        let busy = write_lock(&rig.lock_path(IDS[0]), IDS[0], "example.other-app", std::process::id(), &now());
        assert_eq!(answer(rig.start().expect("a run")), Err("download_busy".into()));
        assert_eq!(fs::read(rig.lock_path(IDS[0])).expect("lock"), busy, "the other app's lock is untouched");
        let models = rig.models();
        assert_eq!(models.files[0].state, FileState::Missing);
        assert_eq!((models.files[1].state, models.files[2].state), (FileState::Ready, FileState::Ready));
        assert!(rig.fetch.calls().iter().all(|(id, _)| id != IDS[0]));

        write_lock(&rig.lock_path(IDS[0]), IDS[0], "example.other-app", std::process::id(), "2000-01-01T00:00:00Z");
        assert_eq!(answer(rig.start().expect("a run")), Ok(()));
        assert!(rig.models().ready, "a stale lock is broken and the model downloads");
    }

    #[test]
    fn a_list_of_one_downloads_the_voice_and_an_installed_voice_downloads_nothing() {
        let rig = Rig::new("downloads-voice", FakeFetch::new(20, Duration::from_millis(2)));
        let voice = voice_entry().expect("kokoro");
        let run = rig.start_with(vec![voice.clone()]).expect("a run");
        let deadline = Instant::now() + Duration::from_secs(10);
        while rig.downloads.progress_of(&voice.id).is_none_or(|(_, done)| done == 0) {
            assert!(Instant::now() < deadline, "no progress");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(answer(run), Ok(()));
        assert!(voice_ready(&rig.models_dir()));
        assert_eq!(rig.downloads.progress_of(&voice.id), Some((FileState::Ready, 349_886_476)));
        assert_eq!(rig.fetch.calls(), [(voice.id.clone(), 0)]);
        assert!(!rig.models().files.iter().any(|file| file.state != FileState::Missing), "the first-run list is untouched");

        // Lite already put Kokoro in the shared folder: nothing downloads.
        let shared = Rig::new("downloads-voice-shared", FakeFetch::new(20, Duration::from_millis(2)));
        crate::state::tests::install_voice(&shared.models_dir());
        assert_eq!(answer(shared.start_with(vec![voice.clone()]).expect("a run")), Ok(()));
        assert!(shared.fetch.calls().is_empty());
        assert_eq!(shared.downloads.progress_of(&voice.id), None);
    }
}
