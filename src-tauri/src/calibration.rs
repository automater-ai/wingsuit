// SPDX-License-Identifier: MPL-2.0
//! How `auto` picks the speech engine's provider, and remembers it.
//!
//! The first `auto` warm that loads a model benchmarks every provider on a
//! second of synthetic audio (`engines`: milliseconds per second of audio)
//! and Mini picks from those scores ([`choose`]). Later warm and transcribe
//! requests name the choice, so a worker loads one copy of the model instead
//! of one per provider. The choice and its scores are saved beside
//! `settings.json` ([`CHOICE_FILE`]) for the models folder and the worker
//! binary they were measured with, so a start within 30 days loads the chosen
//! copy only and skips the calibration. Real takes can move a GPU choice to
//! CPU ([`Calibration::settle`]), never the other way: only a new calibration
//! picks a GPU. Changing the engine setting forgets the choice, and so does
//! the worker refusing it for anything but memory.

use crate::{engine::EngineError, settings::EngineProvider};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// In Mini's app data dir; the shared `voice-models.json` is never written.
pub const CHOICE_FILE: &str = "engine-choice.json";
/// How long a saved choice holds before a start calibrates again.
pub const CHOICE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A GPU provider is chosen only when it takes at most three quarters of
/// CPU's time (25 % faster): on an integrated GPU its copy of the model costs
/// ordinary memory, so a near tie is not worth it.
const GPU_SHARE: (u64, u64) = (3, 4);
/// How many real takes on a chosen GPU are judged against CPU's score...
const TAKES_JUDGED: usize = 5;
/// ...counting only takes this long (a short one is mostly fixed cost).
const MIN_TAKE_AUDIO_MS: u64 = 2_000;

/// What a choice was measured with: the models folder, and the worker
/// binary's size and modified time (an updated worker calibrates again).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChoiceKey {
    pub models_dir: String,
    pub worker: Option<WorkerStamp>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerStamp {
    pub size: u64,
    pub modified_ms: u64,
}

impl ChoiceKey {
    /// `worker`: the binary the engine starts, `None` when there is none.
    pub fn new(models_dir: &Path, worker: Option<&Path>) -> Self {
        let worker = worker.and_then(|path| fs::metadata(path).ok()).map(|meta| WorkerStamp {
            size: meta.len(),
            modified_ms: meta.modified().map_or(0, unix_ms),
        });
        Self { models_dir: models_dir.to_string_lossy().into_owned(), worker }
    }
}

/// The saved choice: [`CHOICE_FILE`]'s contents.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Choice {
    key: ChoiceKey,
    provider: EngineProvider,
    /// The calibration's scores by provider: milliseconds per second of audio.
    scores: BTreeMap<String, u64>,
    /// When the calibration ran (Unix milliseconds).
    calibrated_at_ms: u64,
    /// The last real takes on the chosen GPU, oldest first: decode
    /// milliseconds per second of audio.
    #[serde(default)]
    takes: Vec<u64>,
}

pub struct Calibration {
    file: PathBuf,
    choice: Mutex<Option<Choice>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

impl Calibration {
    /// The choice saved in `app_data_dir`, unless it is 30 days old (or
    /// dated later than now), unreadable, or names `auto`.
    pub fn load(app_data_dir: &Path) -> Self {
        let file = app_data_dir.join(CHOICE_FILE);
        let now = unix_ms(SystemTime::now());
        let fresh = |choice: &Choice| {
            now.checked_sub(choice.calibrated_at_ms).is_some_and(|age| u128::from(age) < CHOICE_MAX_AGE.as_millis())
        };
        let choice = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Choice>(&bytes).ok())
            .filter(|choice| choice.provider != EngineProvider::Auto && fresh(choice));
        Self { file, choice: Mutex::new(choice) }
    }

    /// The provider to ask the worker for under `setting`: under `auto`, the
    /// choice measured with `key`, else `auto` (calibrate).
    pub fn provider(&self, setting: EngineProvider, key: &ChoiceKey) -> EngineProvider {
        match setting {
            EngineProvider::Auto => {
                lock(&self.choice).as_ref().filter(|choice| choice.key == *key).map_or(setting, |choice| choice.provider)
            }
            _ => setting,
        }
    }

    /// Learns from the reply to a warm or transcribe sent as `sent` under
    /// `setting`, for the models folder and worker in `key`.
    pub fn settle(&self, setting: EngineProvider, key: &ChoiceKey, sent: EngineProvider, reply: Result<&Value, &EngineError>) {
        if setting != EngineProvider::Auto {
            return;
        }
        match reply {
            Ok(result) if sent == EngineProvider::Auto && result["warmed"] == true => {
                let scores = scores(&result["engines"]);
                let Some(provider) = choose(&scores) else { return };
                eprintln!("[mini] engine: auto measured {} ms per second of audio; using {}", result["engines"], provider.as_str());
                let calibrated_at_ms = unix_ms(SystemTime::now());
                self.keep(Some(Choice { key: key.clone(), provider, scores, calibrated_at_ms, takes: Vec::new() }));
            }
            Err(error @ EngineError::Refused(_)) if sent != EngineProvider::Auto && error.code() != "memory_low" => {
                eprintln!("[mini] engine: {} was refused; auto measures again", sent.as_str());
                self.forget();
            }
            Ok(result) => self.learn(key, sent, result),
            _ => {}
        }
    }

    /// A final pass on the GPU `auto` chose keeps its speed, for takes of
    /// at least two seconds. Once five are in, a median that is not clearly
    /// faster than the calibration's CPU score moves `auto` to CPU for good
    /// (the next pre-warm's warm unloads the GPU copy): a GPU that does not
    /// pay for its memory goes. Calibration time stays, so 30 days after it
    /// a start measures again.
    fn learn(&self, key: &ChoiceKey, sent: EngineProvider, result: &Value) {
        let (Some(decode_ms), Some(audio_ms)) = (result["decodeMs"].as_u64(), result["audioMs"].as_u64()) else { return };
        if audio_ms < MIN_TAKE_AUDIO_MS || matches!(sent, EngineProvider::Auto | EngineProvider::Cpu) {
            return;
        }
        let mut held = lock(&self.choice);
        let Some(choice) = held.as_mut().filter(|choice| choice.key == *key && choice.provider == sent) else { return };
        let Some(&cpu) = choice.scores.get(EngineProvider::Cpu.as_str()) else { return };
        choice.takes.push(decode_ms * 1000 / audio_ms);
        if choice.takes.len() > TAKES_JUDGED {
            choice.takes.remove(0);
        }
        let mut sorted = choice.takes.clone();
        sorted.sort_unstable();
        let median = sorted[sorted.len() / 2];
        if sorted.len() == TAKES_JUDGED && !clearly_faster(median, cpu) {
            eprintln!(
                "[mini] engine: real takes on {} took {:?} ms per second of audio, median {median}, not 25 % under cpu's {cpu}; auto uses cpu from now on",
                sent.as_str(),
                choice.takes
            );
            choice.provider = EngineProvider::Cpu;
            choice.takes.clear();
        }
        self.save(Some(choice));
    }

    /// Forgotten here and on disk: the next `auto` warm calibrates.
    pub fn forget(&self) {
        self.keep(None);
    }

    fn keep(&self, choice: Option<Choice>) {
        let mut held = lock(&self.choice);
        self.save(choice.as_ref());
        *held = choice;
    }

    /// Writes `choice` (none removes the file). A choice that cannot be
    /// saved still holds for this run.
    fn save(&self, choice: Option<&Choice>) {
        let saved = match choice {
            Some(choice) => crate::settings::write_json(&self.file, choice),
            None => fs::remove_file(&self.file).or_else(|error| match error.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(error),
            }),
        };
        if let Err(error) = saved {
            eprintln!("[mini] engine: the engine choice was not saved: {error}");
        }
    }
}

/// A calibration's `engines`, by the provider names Mini knows.
fn scores(engines: &Value) -> BTreeMap<String, u64> {
    [EngineProvider::Cpu, EngineProvider::Directml, EngineProvider::Cuda]
        .into_iter()
        .filter_map(|provider| engines[provider.as_str()].as_u64().map(|ms| (provider.as_str().to_string(), ms)))
        .collect()
}

/// `ms` per second of audio takes at most three quarters of `cpu`'s.
fn clearly_faster(ms: u64, cpu: u64) -> bool {
    ms * GPU_SHARE.1 <= cpu * GPU_SHARE.0
}

/// `auto`'s pick from a calibration's scores (lower is faster): the fastest
/// GPU provider when it is clearly faster than CPU, else CPU. Without a CPU
/// score, the fastest one scored.
fn choose(scores: &BTreeMap<String, u64>) -> Option<EngineProvider> {
    let score = |provider: EngineProvider| scores.get(provider.as_str()).map(|ms| (provider, *ms));
    let gpu = [EngineProvider::Directml, EngineProvider::Cuda].into_iter().filter_map(score).min_by_key(|(_, ms)| *ms);
    match (score(EngineProvider::Cpu), gpu) {
        (Some((_, cpu)), Some((gpu, ms))) if clearly_faster(ms, cpu) => Some(gpu),
        (Some(_), _) => Some(EngineProvider::Cpu),
        (None, gpu) => gpu.map(|(gpu, _)| gpu),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use serde_json::json;

    #[test]
    fn the_gpu_margin_is_a_quarter_of_cpus_time() {
        let pick = |engines: Value| choose(&scores(&engines)).map(EngineProvider::as_str);
        assert_eq!(pick(json!({ "cpu": 100, "directml": 75 })), Some("directml"));
        assert_eq!(pick(json!({ "cpu": 100, "directml": 76 })), Some("cpu"));
        assert_eq!(pick(json!({ "cpu": 100, "directml": 90, "cuda": 70 })), Some("cuda"));
        assert_eq!(pick(json!({ "cpu": 100 })), Some("cpu"));
        assert_eq!(pick(json!({ "directml": 90 })), Some("directml"), "without a CPU score, the one scored");
        assert_eq!(pick(json!({ "npu": 10 })), None);
        assert_eq!(pick(Value::Null), None);
    }

    fn calibrated(calibration: &Calibration, key: &ChoiceKey, engines: Value) {
        let reply = json!({ "warmed": true, "routedProvider": "directml", "engines": engines });
        calibration.settle(EngineProvider::Auto, key, EngineProvider::Auto, Ok(&reply));
    }

    #[test]
    fn a_saved_choice_holds_for_its_models_folder_and_worker_for_thirty_days() {
        let scratch = Scratch::new("calibration-saved");
        let (models, worker) = (scratch.0.join("models"), scratch.0.join("automater-voice"));
        fs::write(&worker, b"one").expect("worker");
        let key = ChoiceKey::new(&models, Some(&worker));
        let calibration = Calibration::load(&scratch.0);
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Auto, "nothing saved yet");
        calibrated(&calibration, &key, json!({ "cpu": 141, "directml": 60 }));
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Directml);
        assert_eq!(calibration.provider(EngineProvider::Cpu, &key), EngineProvider::Cpu, "an explicit setting wins");

        let file = scratch.0.join(CHOICE_FILE);
        let saved: Value = serde_json::from_slice(&fs::read(&file).expect("saved")).expect("json");
        assert_eq!(saved["provider"], "directml");
        assert_eq!(saved["scores"], json!({ "cpu": 141, "directml": 60 }));
        assert_eq!(saved["key"]["modelsDir"], models.to_str().expect("utf-8"));
        assert_eq!(saved["key"]["worker"]["size"], 3);
        assert!(!file.with_extension("json.tmp").exists());

        // A start reads it back for the same folder and worker only.
        let restarted = Calibration::load(&scratch.0);
        assert_eq!(restarted.provider(EngineProvider::Auto, &key), EngineProvider::Directml);
        let elsewhere = ChoiceKey::new(&scratch.0.join("other-models"), Some(&worker));
        assert_eq!(restarted.provider(EngineProvider::Auto, &elsewhere), EngineProvider::Auto);
        fs::write(&worker, b"updated").expect("update the worker");
        let updated = ChoiceKey::new(&models, Some(&worker));
        assert_ne!(updated, key);
        assert_eq!(restarted.provider(EngineProvider::Auto, &updated), EngineProvider::Auto, "a new worker measures again");

        // 30 days on, or dated in the future, or unreadable: measured again.
        let day = 24 * 60 * 60 * 1000;
        let now = unix_ms(SystemTime::now());
        for (at, holds) in [(now - 29 * day, true), (now - 30 * day, false), (now + day, false)] {
            let mut aged = saved.clone();
            aged["calibratedAtMs"] = at.into();
            fs::write(&file, aged.to_string()).expect("write");
            let expected = if holds { EngineProvider::Directml } else { EngineProvider::Auto };
            assert_eq!(Calibration::load(&scratch.0).provider(EngineProvider::Auto, &key), expected, "{at}");
        }
        let mut auto = saved.clone();
        auto["provider"] = "auto".into();
        for broken in [auto.to_string(), "{\"provider\":".into()] {
            fs::write(&file, broken).expect("write");
            assert_eq!(Calibration::load(&scratch.0).provider(EngineProvider::Auto, &key), EngineProvider::Auto);
        }
    }

    /// A final pass's reply: `decode_ms` for `audio_ms` of audio.
    fn decoded(calibration: &Calibration, key: &ChoiceKey, sent: EngineProvider, decode_ms: u64, audio_ms: u64) {
        let reply = json!({ "text": "hello", "decodeMs": decode_ms, "audioMs": audio_ms, "ortProvider": sent.as_str() });
        calibration.settle(EngineProvider::Auto, key, sent, Ok(&reply));
    }

    fn takes(scratch: &Scratch) -> Value {
        let saved: Value = serde_json::from_slice(&fs::read(scratch.0.join(CHOICE_FILE)).expect("saved")).expect("json");
        saved["takes"].clone()
    }

    #[test]
    fn real_takes_keep_a_gpu_that_is_clearly_faster_and_drop_one_that_is_not() {
        let scratch = Scratch::new("calibration-takes");
        let key = ChoiceKey::new(&scratch.0.join("models"), None);
        let calibration = Calibration::load(&scratch.0);
        calibrated(&calibration, &key, json!({ "cpu": 141, "directml": 60 }));
        // Short takes, other providers and other folders do not count.
        decoded(&calibration, &key, EngineProvider::Directml, 900, 1_999);
        decoded(&calibration, &key, EngineProvider::Auto, 900, 10_000);
        decoded(&calibration, &key, EngineProvider::Cpu, 900, 10_000);
        decoded(&calibration, &ChoiceKey::new(&scratch.0.join("other"), None), EngineProvider::Directml, 900, 10_000);
        assert_eq!(takes(&scratch), json!([]));
        // Clearly faster than CPU's 141 (at most 105): it stays, the last five kept.
        for decode_ms in [700, 1_500, 800, 1_000, 600, 900] {
            decoded(&calibration, &key, EngineProvider::Directml, decode_ms, 10_000);
        }
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Directml);
        assert_eq!(takes(&scratch), json!([150, 80, 100, 60, 90]));
        // Measured again, then slower takes: judged once there are five, and
        // their median (110) is not clearly faster, so CPU from now on.
        calibrated(&calibration, &key, json!({ "cpu": 141, "directml": 60 }));
        assert_eq!(takes(&scratch), json!([]));
        for decode_ms in [1_100, 1_200, 1_000, 1_300] {
            decoded(&calibration, &key, EngineProvider::Directml, decode_ms, 10_000);
            assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Directml);
        }
        decoded(&calibration, &key, EngineProvider::Directml, 1_100, 10_000);
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Cpu);
        let restarted = Calibration::load(&scratch.0);
        assert_eq!(restarted.provider(EngineProvider::Auto, &key), EngineProvider::Cpu, "saved");
        assert_eq!(takes(&scratch), json!([]));
        // CPU never moves back to a GPU on real takes, however slow they are.
        for _ in 0..TAKES_JUDGED {
            decoded(&restarted, &key, EngineProvider::Cpu, 9_000, 10_000);
        }
        assert_eq!(restarted.provider(EngineProvider::Auto, &key), EngineProvider::Cpu);
    }

    #[test]
    fn a_gpu_chosen_without_a_cpu_score_is_never_judged() {
        let scratch = Scratch::new("calibration-no-cpu");
        let key = ChoiceKey::new(&scratch.0.join("models"), None);
        let calibration = Calibration::load(&scratch.0);
        calibrated(&calibration, &key, json!({ "directml": 60 }));
        for _ in 0..TAKES_JUDGED {
            decoded(&calibration, &key, EngineProvider::Directml, 5_000, 10_000);
        }
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Directml);
    }

    #[test]
    fn forgetting_removes_the_file_and_a_refusal_forgets_but_low_memory_does_not() {
        let scratch = Scratch::new("calibration-forget");
        let key = ChoiceKey::new(&scratch.0.join("models"), None);
        let calibration = Calibration::load(&scratch.0);
        calibration.forget();
        calibrated(&calibration, &key, json!({ "cpu": 100, "cuda": 20 }));
        let file = scratch.0.join(CHOICE_FILE);
        assert!(file.exists());

        let memory = EngineError::Refused("voice-engine: insufficient-memory: 900 MiB available".into());
        calibration.settle(EngineProvider::Auto, &key, EngineProvider::Cuda, Err(&memory));
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Cuda);
        let refused = EngineError::Refused("Could not start the cuda provider".into());
        calibration.settle(EngineProvider::Auto, &key, EngineProvider::Cuda, Err(&refused));
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Auto);
        assert!(!file.exists());

        calibrated(&calibration, &key, json!({ "cpu": 100 }));
        assert_eq!(calibration.provider(EngineProvider::Auto, &key), EngineProvider::Cpu);
        calibration.forget();
        assert!(!file.exists());
        assert_eq!(Calibration::load(&scratch.0).provider(EngineProvider::Auto, &key), EngineProvider::Auto);
    }
}
