// SPDX-License-Identifier: Apache-2.0
//! Voice model data shared by Automater apps: the shared `voice-models.json`
//! pointer, the default models directory and the model catalog (pure data),
//! plus the [`download`] installer every host drives with its own identity.

pub mod download;

use automater_json::{JsonDeserialize, JsonSerialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Shared-state file that redirects every app's models directory.
pub const VOICE_MODELS_POINTER_FILE: &str = "voice-models.json";
pub const DEFAULT_STT_MODEL_ID: &str = "parakeet-tdt-0.6b-v3";
/// TTS model id AND on-disk directory name — the sherpa-onnx Kokoro release
/// bundle. `voice_tts_endpoint::resolve_kokoro_model_dir` probes the same
/// `<models dir>/<this>` directory, so the two must never drift.
pub const KOKORO_TTS_MODEL_ID: &str = "kokoro-multi-lang-v1_0";
/// Streaming live-partial display model (WS-E / native live-transcription
/// widget). Tentative text only — Parakeet stays the engine for the final
/// pasted text. HF repo `csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17`.
pub const STREAMING_STT_MODEL_ID: &str = "streaming-zipformer-en-20m";

#[derive(Debug, JsonDeserialize, JsonSerialize)]
#[json(rename_all = "camelCase")]
struct VoiceModelsPointerFile {
    version: u8,
    models_dir: String,
}

/// Models dir AFTER the `voice-models.json` pointer redirect: a version 1
/// pointer with a non-blank `modelsDir` wins over `default_models_dir`.
pub fn resolve_models_dir(pointer_path: &Path, default_models_dir: &Path) -> PathBuf {
    if let Some(pointer) = read_pointer(pointer_path) {
        if pointer.version == 1 && !pointer.models_dir.trim().is_empty() {
            return PathBuf::from(pointer.models_dir);
        }
    }
    default_models_dir.to_path_buf()
}

fn read_pointer(path: &Path) -> Option<VoiceModelsPointerFile> {
    automater_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// Point every app at `models_dir`: writes the version 1 pointer
/// `resolve_models_dir` reads, through a sibling temp file and a rename so a
/// reader never sees half a file. A blank or non-UTF-8 dir is refused.
pub fn write_pointer(pointer_path: &Path, models_dir: &Path) -> std::io::Result<()> {
    let invalid = |message: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_string());
    let models_dir = models_dir
        .to_str()
        .ok_or_else(|| invalid("voice models dir is not valid UTF-8"))?;
    if models_dir.trim().is_empty() {
        return Err(invalid("voice models dir is blank"));
    }
    let pointer = VoiceModelsPointerFile {
        version: 1,
        models_dir: models_dir.to_string(),
    };
    let bytes = automater_json::to_vec_pretty(&pointer)?;
    if let Some(parent) = pointer_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = pointer_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(VOICE_MODELS_POINTER_FILE);
    let temp_path = pointer_path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut temp = fs::File::create(&temp_path)?;
        std::io::Write::write_all(&mut temp, &bytes)?;
        temp.sync_all()?;
        fs::rename(&temp_path, pointer_path)
    })();
    if written.is_err() {
        fs::remove_file(&temp_path).ok();
    }
    written
}

pub fn resolve_default_voice_models_dir(app_data_dir: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data)
                .join("Automater")
                .join("voice-models");
        }
    }

    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Automater")
                .join("voice-models");
        }
    }

    if let Some(xdg_data_home) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg_data_home)
            .join("Automater")
            .join("voice-models");
    }

    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("Automater")
            .join("voice-models");
    }

    app_data_dir.join("voice-models")
}

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
pub struct VoiceModelCatalogCapabilities {
    pub streaming: bool,
    pub partial_transcripts: Option<bool>,
    pub final_transcript_events: Option<bool>,
    pub cloud_streaming: Option<bool>,
    pub vad: Option<bool>,
    pub timestamps: Option<bool>,
}

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
pub struct VoiceModelCatalogFile {
    pub name: String,
    pub url: String,
    /// Upstream object. Used only after `url` fails. The pin still has to match.
    #[json(skip_serializing_if = "Option::is_none")]
    pub fallback_url: Option<String>,
    pub sha256: String,
    pub size_bytes: u64,
    pub quant: Option<String>,
    pub relative_path: Option<String>,
}

/// ARCHIVE flavor of a catalog entry: ONE downloaded artifact that expands into
/// a directory tree. Per-file entries are impractical for bundles like Kokoro,
/// whose `espeak-ng-data/` alone is hundreds of files with no published
/// per-file hashes — the tarball's single sha256 covers the whole tree.
#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
pub struct VoiceModelCatalogArchive {
    /// File name the artifact is staged under inside the models dir.
    pub name: String,
    pub url: String,
    /// Upstream object. Used only after `url` fails. The pin still has to match.
    #[json(skip_serializing_if = "Option::is_none")]
    pub fallback_url: Option<String>,
    pub sha256: String,
    pub size_bytes: u64,
    /// Only `tar.bz2` today; carried so a future flavor is a data change.
    pub format: String,
    /// Top-level directory inside the archive, when it wraps its contents.
    pub root_dir: Option<String>,
    /// Every one of these must exist under the installed model dir.
    pub required_files: Vec<String>,
    /// At least one must exist (Kokoro ships fp32 `model.onnx` OR `model.int8.onnx`).
    pub required_any_of: Vec<String>,
    /// Directories that must exist (sherpa needs `espeak-ng-data/` to speak).
    pub required_dirs: Vec<String>,
}

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
pub struct VoiceModelCatalogEntry {
    pub id: String,
    pub label: String,
    pub engine: String,
    pub format: String,
    pub architecture: String,
    pub languages: Vec<String>,
    pub capabilities: VoiceModelCatalogCapabilities,
    pub files: Vec<VoiceModelCatalogFile>,
    /// `Some` for archive-flavored entries; then `files` is empty. The two are
    /// mutually exclusive — `entry_download_managed` treats either as managed.
    pub archive: Option<VoiceModelCatalogArchive>,
    pub recommended: Option<bool>,
    pub size_bytes: Option<u64>,
}

/// First-party copies live on the media host (same store as `content/AGENTS.md`).
/// The sha256 is the path so a replaced upstream file cannot occupy this URL.
pub const VOICE_MODEL_MIRROR_PREFIX: &str = "https://media.automater.ai/files/media/voice-models/";

pub fn voice_model_mirror_url(sha256: &str, name: &str) -> String {
    format!("{VOICE_MODEL_MIRROR_PREFIX}{sha256}/{name}")
}

pub fn default_voice_model_catalog() -> Vec<VoiceModelCatalogEntry> {
    vec![
        VoiceModelCatalogEntry {
            id: DEFAULT_STT_MODEL_ID.to_string(),
            label: "Parakeet TDT 0.6B v3 (INT8)".to_string(),
            engine: "sherpa-onnx".to_string(),
            format: "onnx".to_string(),
            architecture: "nemo-parakeet-tdt-0.6b-v3-int8".to_string(),
            languages: vec!["en".to_string()],
            capabilities: VoiceModelCatalogCapabilities {
                streaming: false,
                partial_transcripts: Some(false),
                final_transcript_events: Some(true),
                cloud_streaming: None,
                vad: None,
                timestamps: Some(true),
            },
            recommended: Some(true),
            size_bytes: Some(670_478_772),
            files: vec![
                VoiceModelCatalogFile {
                    name: "encoder.int8.onnx".to_string(),
                    relative_path: Some("encoder.int8.onnx".to_string()),
                    url: voice_model_mirror_url("acfc2b4456377e15d04f0243af540b7fe7c992f8d898d751cf134c3a55fd2247", "encoder.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/encoder.int8.onnx".to_string()),
                    sha256: "acfc2b4456377e15d04f0243af540b7fe7c992f8d898d751cf134c3a55fd2247".to_string(),
                    size_bytes: 652_184_281,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "decoder.int8.onnx".to_string(),
                    relative_path: Some("decoder.int8.onnx".to_string()),
                    url: voice_model_mirror_url("179e50c43d1a9de79c8a24149a2f9bac6eb5981823f2a2ed88d655b24248db4e", "decoder.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/decoder.int8.onnx".to_string()),
                    sha256: "179e50c43d1a9de79c8a24149a2f9bac6eb5981823f2a2ed88d655b24248db4e".to_string(),
                    size_bytes: 11_845_275,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "joiner.int8.onnx".to_string(),
                    relative_path: Some("joiner.int8.onnx".to_string()),
                    url: voice_model_mirror_url("3164c13fc2821009440d20fcb5fdc78bff28b4db2f8d0f0b329101719c0948b3", "joiner.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/joiner.int8.onnx".to_string()),
                    sha256: "3164c13fc2821009440d20fcb5fdc78bff28b4db2f8d0f0b329101719c0948b3".to_string(),
                    size_bytes: 6_355_277,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "tokens.txt".to_string(),
                    relative_path: Some("tokens.txt".to_string()),
                    url: voice_model_mirror_url("d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d", "tokens.txt"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8/resolve/main/tokens.txt".to_string()),
                    sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d".to_string(),
                    size_bytes: 93_939,
                    quant: None,
                },
            ],
            archive: None,
        },
        // Live-partial display model (WS-E / native live-transcription widget):
        // a small streaming zipformer that renders TENTATIVE text while
        // dictating. Parakeet stays the engine for the final pasted text —
        // tentative text never feeds paste. Hashes from the HF tree API
        // (`?blobs=true`, LFS oid = blob sha256); tokens.txt hashed from the
        // downloaded file.
        VoiceModelCatalogEntry {
            id: STREAMING_STT_MODEL_ID.to_string(),
            label: "Streaming Zipformer EN 20M (INT8)".to_string(),
            engine: "sherpa-onnx".to_string(),
            format: "onnx".to_string(),
            architecture: "sherpa-onnx-streaming-zipformer-en-20M-2023-02-17".to_string(),
            languages: vec!["en".to_string()],
            capabilities: VoiceModelCatalogCapabilities {
                streaming: true,
                partial_transcripts: Some(true),
                final_transcript_events: None,
                cloud_streaming: None,
                vad: None,
                timestamps: None,
            },
            // NOT `recommended`: that flag drives the STT picker, and Parakeet
            // remains the dictation engine — this model only displays partials.
            recommended: None,
            size_bytes: Some(43_649_301),
            files: vec![
                VoiceModelCatalogFile {
                    name: "encoder-epoch-99-avg-1.int8.onnx".to_string(),
                    relative_path: Some("encoder-epoch-99-avg-1.int8.onnx".to_string()),
                    url: voice_model_mirror_url("3810755ce7c3ab26b42a8bcf39d191308fa27fb0f53358823ba46141d03b7eb3", "encoder-epoch-99-avg-1.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/resolve/main/encoder-epoch-99-avg-1.int8.onnx".to_string()),
                    sha256: "3810755ce7c3ab26b42a8bcf39d191308fa27fb0f53358823ba46141d03b7eb3".to_string(),
                    size_bytes: 42_845_182,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "decoder-epoch-99-avg-1.int8.onnx".to_string(),
                    relative_path: Some("decoder-epoch-99-avg-1.int8.onnx".to_string()),
                    url: voice_model_mirror_url("21e2a2acd961b3ac72f55be2f10f1a285e1b0b0ba010d7c0b6eab141411b163c", "decoder-epoch-99-avg-1.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/resolve/main/decoder-epoch-99-avg-1.int8.onnx".to_string()),
                    sha256: "21e2a2acd961b3ac72f55be2f10f1a285e1b0b0ba010d7c0b6eab141411b163c".to_string(),
                    size_bytes: 539_499,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "joiner-epoch-99-avg-1.int8.onnx".to_string(),
                    relative_path: Some("joiner-epoch-99-avg-1.int8.onnx".to_string()),
                    url: voice_model_mirror_url("e085d73b593cf9b0707f370dbd656d58327d3fe36d80d849202ef81df02cb01e", "joiner-epoch-99-avg-1.int8.onnx"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/resolve/main/joiner-epoch-99-avg-1.int8.onnx".to_string()),
                    sha256: "e085d73b593cf9b0707f370dbd656d58327d3fe36d80d849202ef81df02cb01e".to_string(),
                    size_bytes: 259_572,
                    quant: Some("int8".to_string()),
                },
                VoiceModelCatalogFile {
                    name: "tokens.txt".to_string(),
                    relative_path: Some("tokens.txt".to_string()),
                    url: voice_model_mirror_url("49e3c2646595fd907228b3c6787069658f67b17377c60aeb8619c4551b2316fb", "tokens.txt"),
                    fallback_url: Some("https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/resolve/main/tokens.txt".to_string()),
                    sha256: "49e3c2646595fd907228b3c6787069658f67b17377c60aeb8619c4551b2316fb".to_string(),
                    size_bytes: 5_048,
                    quant: None,
                },
            ],
            archive: None,
        },
        // TTS. Archive flavor: sherpa-onnx publishes Kokoro as ONE tarball whose
        // tree (espeak-ng-data/, dict/, lexicons) has no per-file hashes, so the
        // bundle sha256 is the integrity unit. Without this entry Lite had NO
        // install path for its own TTS model — `/speak` and the Voice card just
        // failed with "Kokoro model not installed".
        //
        // Upstream replaced this asset in place on 2026-10-26, so the old pin
        // (`c133d263…`, 349,418,188 bytes) refused every download. Compared with
        // an install of the old bundle: all 443 weight tensors, `tokens.txt`,
        // both English lexicons and `espeak-ng-data` are byte-identical; the graph
        // is a re-export of those weights with `n_speakers` 54; `voices.bin` keeps
        // sids 0-52 and appends `em_santa` at 53; `lexicon-zh.txt` changed (never
        // read: `lang` is `en`). Installed copies of the old bundle stay valid:
        // readiness checks files, not this hash.
        VoiceModelCatalogEntry {
            id: KOKORO_TTS_MODEL_ID.to_string(),
            label: "Kokoro Multi-lang v1.0 (TTS)".to_string(),
            engine: "kokoro-82m".to_string(),
            format: "onnx".to_string(),
            architecture: "kokoro-multi-lang-v1_0".to_string(),
            languages: vec!["multilingual".to_string()],
            capabilities: VoiceModelCatalogCapabilities {
                streaming: false,
                partial_transcripts: None,
                final_transcript_events: None,
                cloud_streaming: None,
                vad: None,
                timestamps: None,
            },
            files: Vec::new(),
            archive: Some(VoiceModelCatalogArchive {
                name: "kokoro-multi-lang-v1_0.tar.bz2".to_string(),
                url: voice_model_mirror_url(
                    "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4",
                    "kokoro-multi-lang-v1_0.tar.bz2",
                ),
                fallback_url: Some(
                    "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-multi-lang-v1_0.tar.bz2"
                        .to_string(),
                ),
                sha256: "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4"
                    .to_string(),
                size_bytes: 349_886_476,
                format: "tar.bz2".to_string(),
                root_dir: Some(KOKORO_TTS_MODEL_ID.to_string()),
                required_files: vec!["voices.bin".to_string(), "tokens.txt".to_string()],
                required_any_of: vec!["model.onnx".to_string(), "model.int8.onnx".to_string()],
                required_dirs: vec!["espeak-ng-data".to_string()],
            }),
            // NOT `recommended`: that flag drives the STT picker, and this is the
            // synthesis model.
            recommended: None,
            size_bytes: Some(349_886_476),
        },
        VoiceModelCatalogEntry {
            id: "cloud-stt".to_string(),
            label: "Cloud STT".to_string(),
            engine: "cloud".to_string(),
            format: "remote".to_string(),
            architecture: "backend-stt".to_string(),
            languages: vec!["multilingual".to_string()],
            // Honest capabilities (plan P5): cloud STT is a single batch WAV
            // upload today — no streaming client or backend proxy exists yet.
            // streaming / partial_transcripts / cloud_streaming become true
            // only when the streaming proxy and client land.
            capabilities: VoiceModelCatalogCapabilities {
                streaming: false,
                partial_transcripts: Some(false),
                final_transcript_events: Some(true),
                cloud_streaming: Some(false),
                vad: None,
                timestamps: Some(true),
            },
            files: Vec::new(),
            archive: None,
            recommended: None,
            size_bytes: Some(0),
        },
    ]
}

pub fn voice_model_catalog_entry(model_id: &str) -> Option<VoiceModelCatalogEntry> {
    default_voice_model_catalog()
        .into_iter()
        .find(|entry| entry.id == model_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEMP_DIR_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "automater-voice-models-{}-{}",
            std::process::id(),
            TEMP_DIR_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn voice_models_pointer_redirect_wins_over_the_default_dir() {
        let dir = temp_dir();
        let pointer = dir.join(VOICE_MODELS_POINTER_FILE);
        let redirected = dir.join("redirected-models");
        fs::write(
            &pointer,
            automater_json::json!({"version": 1, "modelsDir": redirected.to_string_lossy()})
                .to_string(),
        )
        .expect("write pointer");
        assert_eq!(resolve_models_dir(&pointer, &dir.join("default-models")), redirected);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_models_pointer_missing_blank_or_unknown_keeps_the_default_dir() {
        let dir = temp_dir();
        let pointer = dir.join(VOICE_MODELS_POINTER_FILE);
        let default_dir = dir.join("default-models");
        assert_eq!(resolve_models_dir(&pointer, &default_dir), default_dir);
        for raw in [
            r#"{"version":1,"modelsDir":"  "}"#,
            r#"{"version":2,"modelsDir":"elsewhere"}"#,
            "not json",
        ] {
            fs::write(&pointer, raw).expect("write pointer");
            assert_eq!(resolve_models_dir(&pointer, &default_dir), default_dir, "{raw}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_models_pointer_written_is_the_pointer_read() {
        let dir = temp_dir();
        let pointer = dir.join("shared").join(VOICE_MODELS_POINTER_FILE);
        let first = dir.join("first-models");
        let chosen = dir.join("chosen models");
        write_pointer(&pointer, &first).expect("write pointer");
        write_pointer(&pointer, &chosen).expect("rewrite pointer");
        assert_eq!(resolve_models_dir(&pointer, &dir.join("default-models")), chosen);
        let raw: automater_json::Value =
            automater_json::from_str(&fs::read_to_string(&pointer).expect("read pointer")).expect("pointer json");
        assert_eq!(raw, automater_json::json!({"version": 1, "modelsDir": chosen.to_string_lossy()}));
        let leftovers: Vec<_> = fs::read_dir(pointer.parent().unwrap())
            .expect("list shared dir")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(leftovers, [std::ffi::OsString::from(VOICE_MODELS_POINTER_FILE)], "no temp file left");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_models_pointer_refuses_a_blank_dir_and_keeps_the_old_one() {
        let dir = temp_dir();
        let pointer = dir.join(VOICE_MODELS_POINTER_FILE);
        let kept = dir.join("kept-models");
        write_pointer(&pointer, &kept).expect("write pointer");
        for blank in ["", "   "] {
            let error = write_pointer(&pointer, Path::new(blank)).expect_err("blank dir");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{blank:?}");
        }
        assert_eq!(resolve_models_dir(&pointer, &dir.join("default-models")), kept);
        let _ = fs::remove_dir_all(&dir);
    }
}
