//! Model downloader shared by Automater apps: per-file and archive installs
//! into the shared models dir, with `.partial` resume, SHA-256 checks,
//! mirror-then-upstream fallback, atomic archive extraction and the per-model
//! `<model id>.download.lock` that Automater Desktop, Core and Lite all honour.
//!
//! The host passes its identity (who the lock names), a cancel flag and a
//! progress callback; HTTP runs on the caller's async runtime.

use crate::{VoiceModelCatalogArchive, VoiceModelCatalogEntry, VoiceModelCatalogFile};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    fs::{File, OpenOptions},
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub const VOICE_MODEL_DOWNLOAD_LOCK_SUFFIX: &str = ".download.lock";
pub const MODEL_DOWNLOAD_STALE_TIMEOUT_MS: u64 = 120_000;
const DOWNLOAD_PARTIAL_SUFFIX: &str = ".partial";
const DOWNLOAD_HASH_SUFFIX: &str = ".sha256";
/// Staging prefix for archive extraction (`<models dir>/<prefix><model id>…`).
/// Leading dot keeps it out of the way of the readiness probe, which only ever
/// looks at `<models dir>/<model id>`.
pub const ARCHIVE_STAGING_PREFIX: &str = ".staging-";
pub const ARCHIVE_REPLACED_PREFIX: &str = ".replaced-";

/// Who a download lock names: the app id other apps compare and the label
/// they show ("Automater Lite is downloading …").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadIdentity {
    pub app_id: &'static str,
    pub owner_label: &'static str,
}

/// Where one download writes: the resolved models dir and the lock file in the
/// shared-state write dir.
#[derive(Clone)]
pub struct DownloadPaths {
    pub models_dir: PathBuf,
    pub lock_path: PathBuf,
}

/// What a running download reports to its host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DownloadProgress<'a> {
    /// Bytes of the model on disk so far; `partial_path` is the file being written.
    Downloading {
        received_bytes: u64,
        total_bytes: u64,
        partial_path: Option<&'a Path>,
    },
    /// The archive is verified and being extracted (the one non-cancellable stretch).
    Installing,
    /// Every file is installed and verified; the lock is removed right after.
    Ready,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelDownloadLock {
    pub version: u8,
    pub model_id: String,
    pub app_id: String,
    pub owner_label: Option<String>,
    pub pid: u32,
    pub heartbeat_at: String,
    pub stale_timeout_ms: Option<u64>,
    pub partial_path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceModelDownloadLockStatus {
    pub lock_path: String,
    pub lock: VoiceModelDownloadLock,
    pub owned_by_this_app: bool,
    pub stale: bool,
    pub can_takeover: bool,
    pub message: Option<String>,
}

/// A model an app can install itself: per-file OR archive flavored. Cloud/fallback
/// entries have neither and stay unmanaged.
pub fn entry_download_managed(entry: &VoiceModelCatalogEntry) -> bool {
    !entry.files.is_empty() || entry.archive.is_some()
}

/// Bytes the install has to move: the declared total, else the per-file sum,
/// else the archive artifact size.
pub fn entry_total_bytes(entry: &VoiceModelCatalogEntry) -> u64 {
    entry.size_bytes.unwrap_or_else(|| {
        if let Some(archive) = &entry.archive {
            return archive.size_bytes;
        }
        entry.files.iter().map(|file| file.size_bytes).sum()
    })
}

/// Readiness for an archive-flavored model: probe the INSTALLED tree, not a
/// hash sidecar. The archive is deleted after extraction, and the files on disk
/// are what synthesis actually needs — the same probe `resolve_kokoro_model_dir`
/// runs per call, so a finished install is live with no restart.
pub fn archive_model_missing_requirement(
    model_dir: &Path,
    archive: &VoiceModelCatalogArchive,
) -> Option<String> {
    for required in &archive.required_files {
        if !model_dir.join(required).is_file() {
            return Some(required.clone());
        }
    }
    for required in &archive.required_dirs {
        if !model_dir.join(required).is_dir() {
            return Some(format!("{required}/"));
        }
    }
    if !archive.required_any_of.is_empty()
        && !archive
            .required_any_of
            .iter()
            .any(|candidate| model_dir.join(candidate).is_file())
    {
        return Some(archive.required_any_of.join(" or "));
    }
    None
}

pub fn resolve_voice_model_ready(entry: &VoiceModelCatalogEntry, models_dir: &Path) -> Result<bool> {
    if let Some(archive) = &entry.archive {
        let model_dir = model_root_path(models_dir, &entry.id);
        return Ok(archive_model_missing_requirement(&model_dir, archive).is_none());
    }
    for file in &entry.files {
        let target_path = model_file_target_path(models_dir, &entry.id, file);
        let hash_path = hash_sidecar_path(&target_path);
        if !target_path.exists() || !hash_path.exists() {
            return Ok(false);
        }
        let marker = fs::read_to_string(&hash_path)
            .with_context(|| format!("read voice model hash {}", hash_path.display()))?;
        if marker.trim() != file.sha256 {
            return Ok(false);
        }
    }
    Ok(!entry.files.is_empty())
}

/// Install `entry` into `paths.models_dir`: resumes `.partial` files, verifies
/// every SHA-256, keeps the download lock's heartbeat fresh, and reports
/// progress through `on_progress`. Errors leave the lock in place for the host
/// to remove.
pub async fn download_model(
    entry: &VoiceModelCatalogEntry,
    paths: &DownloadPaths,
    identity: DownloadIdentity,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DownloadProgress<'_>) -> Result<()>,
) -> Result<()> {
    download_voice_model_files(entry, paths, identity, cancel_flag, on_progress).await
}

async fn download_voice_model_files(
    entry: &VoiceModelCatalogEntry,
    paths: &DownloadPaths,
    identity: DownloadIdentity,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DownloadProgress<'_>) -> Result<()>,
) -> Result<()> {
    if let Some(archive) = &entry.archive {
        return download_voice_model_archive(entry, archive, paths, identity, cancel_flag, on_progress)
            .await;
    }
    fs::create_dir_all(paths.models_dir.join(&entry.id)).with_context(|| {
        format!(
            "create voice model dir {}",
            paths.models_dir.join(&entry.id).display()
        )
    })?;
    let total_bytes = entry_total_bytes(entry);
    let mut received_bytes = 0_u64;
    write_download_lock(&paths.lock_path, &entry.id, None, identity)?;

    for file in &entry.files {
        ensure_download_not_cancelled(cancel_flag)?;
        let target_path = model_file_target_path(&paths.models_dir, &entry.id, file);
        let hash_path = hash_sidecar_path(&target_path);
        if target_path.exists() && hash_path.exists() {
            let marker = fs::read_to_string(&hash_path)
                .with_context(|| format!("read voice model hash {}", hash_path.display()))?;
            if marker.trim() == file.sha256 {
                received_bytes += file.size_bytes;
                on_progress(DownloadProgress::Downloading {
                    received_bytes,
                    total_bytes,
                    partial_path: None,
                })?;
                continue;
            }
            fs::remove_file(&target_path).ok();
            fs::remove_file(&hash_path).ok();
        }

        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create voice model file dir {}", parent.display()))?;
        }
        let partial_path = PathBuf::from(format!(
            "{}{}",
            target_path.display(),
            DOWNLOAD_PARTIAL_SUFFIX
        ));
        if promote_complete_partial_if_valid(file, &partial_path, &target_path, &hash_path)? {
            received_bytes += file.size_bytes;
            on_progress(DownloadProgress::Downloading {
                received_bytes,
                total_bytes,
                partial_path: None,
            })?;
            continue;
        }
        let completed_before_file = received_bytes;
        let existing_partial_bytes = resumable_partial_len(&partial_path, file.size_bytes)?;
        write_download_lock(&paths.lock_path, &entry.id, Some(&partial_path), identity)?;
        on_progress(DownloadProgress::Downloading {
            received_bytes: completed_before_file + existing_partial_bytes,
            total_bytes,
            partial_path: Some(&partial_path),
        })?;

        let actual_sha256 = download_model_file(
            file,
            &partial_path,
            cancel_flag,
            existing_partial_bytes,
            |file_received_bytes| {
                let _ = write_download_lock(&paths.lock_path, &entry.id, Some(&partial_path), identity);
                let _ = on_progress(DownloadProgress::Downloading {
                    received_bytes: completed_before_file + file_received_bytes,
                    total_bytes,
                    partial_path: Some(&partial_path),
                });
            },
        )
        .await?;

        ensure_download_not_cancelled(cancel_flag)?;
        if actual_sha256 != file.sha256 {
            return Err(anyhow::anyhow!("SHA-256 mismatch for {}", file.name));
        }
        fs::rename(&partial_path, &target_path).with_context(|| {
            format!(
                "rename model partial {} -> {}",
                partial_path.display(),
                target_path.display()
            )
        })?;
        fs::write(&hash_path, actual_sha256)
            .with_context(|| format!("write voice model hash {}", hash_path.display()))?;
        received_bytes = completed_before_file + file.size_bytes;
    }

    on_progress(DownloadProgress::Ready)?;
    fs::remove_file(&paths.lock_path).ok();
    Ok(())
}

/// ARCHIVE flavor of the installer: download ONE artifact with the same
/// `.partial` resume + heartbeat-lock + cancel machinery the per-file path uses,
/// verify its sha256, then expand it into the models dir ATOMICALLY.
///
/// Atomicity matters more than usual here: the readiness probe checks
/// `model.onnx` first, and tar writes members in archive order, so a crash
/// mid-unpack straight into `<models dir>/<id>` could leave a directory that
/// passes the probe but cannot synthesize. Everything unpacks into a staging
/// sibling and is renamed into place only after the required files are present.
async fn download_voice_model_archive(
    entry: &VoiceModelCatalogEntry,
    archive: &VoiceModelCatalogArchive,
    paths: &DownloadPaths,
    identity: DownloadIdentity,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DownloadProgress<'_>) -> Result<()>,
) -> Result<()> {
    fs::create_dir_all(&paths.models_dir)
        .with_context(|| format!("create voice models dir {}", paths.models_dir.display()))?;
    let total_bytes = entry_total_bytes(entry);
    write_download_lock(&paths.lock_path, &entry.id, None, identity)?;

    let artifact_path = paths.models_dir.join(&archive.name);
    let partial_path = PathBuf::from(format!(
        "{}{}",
        artifact_path.display(),
        DOWNLOAD_PARTIAL_SUFFIX
    ));
    // The archive is one catalog file as far as the transfer layer cares.
    let artifact_file = VoiceModelCatalogFile {
        name: archive.name.clone(),
        url: archive.url.clone(),
        fallback_url: archive.fallback_url.clone(),
        sha256: archive.sha256.clone(),
        size_bytes: archive.size_bytes,
        quant: None,
        relative_path: None,
    };

    let mut artifact_ready = artifact_matches_hash(&artifact_path, &artifact_file)?;
    if !artifact_ready && artifact_matches_hash(&partial_path, &artifact_file)? {
        fs::rename(&partial_path, &artifact_path).with_context(|| {
            format!(
                "promote completed model archive {} -> {}",
                partial_path.display(),
                artifact_path.display()
            )
        })?;
        artifact_ready = true;
    }

    if !artifact_ready {
        let resume_from_bytes = resumable_partial_len(&partial_path, archive.size_bytes)?;
        write_download_lock(&paths.lock_path, &entry.id, Some(&partial_path), identity)?;
        on_progress(DownloadProgress::Downloading {
            received_bytes: resume_from_bytes,
            total_bytes,
            partial_path: Some(&partial_path),
        })?;
        let actual_sha256 = download_model_file(
            &artifact_file,
            &partial_path,
            cancel_flag,
            resume_from_bytes,
            |received_bytes| {
                let _ = write_download_lock(&paths.lock_path, &entry.id, Some(&partial_path), identity);
                let _ = on_progress(DownloadProgress::Downloading {
                    received_bytes,
                    total_bytes,
                    partial_path: Some(&partial_path),
                });
            },
        )
        .await?;
        ensure_download_not_cancelled(cancel_flag)?;
        if actual_sha256 != archive.sha256 {
            // A corrupt partial can never resume into a valid archive, so drop it.
            fs::remove_file(&partial_path).ok();
            return Err(anyhow::anyhow!("SHA-256 mismatch for {}", archive.name));
        }
        fs::rename(&partial_path, &artifact_path).with_context(|| {
            format!(
                "rename model archive {} -> {}",
                partial_path.display(),
                artifact_path.display()
            )
        })?;
    }

    // Extraction is the one non-cancellable stretch (bounded, local, and a
    // half-applied cancel would be worse than finishing).
    ensure_download_not_cancelled(cancel_flag)?;
    on_progress(DownloadProgress::Installing)?;
    extract_model_archive(&artifact_path, &paths.models_dir, &entry.id, archive)?;
    // The tarball is pure transfer packaging; keep the 333 MB only as the tree.
    fs::remove_file(&artifact_path).ok();

    on_progress(DownloadProgress::Ready)?;
    fs::remove_file(&paths.lock_path).ok();
    Ok(())
}

/// Size-then-hash check, so a stale/short file costs one `metadata` call.
pub fn artifact_matches_hash(path: &Path, file: &VoiceModelCatalogFile) -> Result<bool> {
    let Ok(metadata) = fs::metadata(path) else {
        return Ok(false);
    };
    if metadata.len() != file.size_bytes {
        return Ok(false);
    }
    Ok(hash_file(path)? == file.sha256)
}

/// Unpack `artifact_path` into `<models_dir>/<model_id>` atomically:
/// staging dir -> verify requirements -> swap in (previous install moved aside
/// and only deleted once the swap succeeded). Any failure leaves the previous
/// install exactly as it was.
pub fn extract_model_archive(
    artifact_path: &Path,
    models_dir: &Path,
    model_id: &str,
    archive: &VoiceModelCatalogArchive,
) -> Result<()> {
    if archive.format != "tar.bz2" {
        return Err(anyhow::anyhow!(
            "Unsupported voice model archive format: {}",
            archive.format
        ));
    }
    let staging = unique_sibling_dir(models_dir, ARCHIVE_STAGING_PREFIX, model_id);
    fs::remove_dir_all(&staging).ok();
    fs::create_dir_all(&staging)
        .with_context(|| format!("create model staging dir {}", staging.display()))?;

    let unpacked = (|| -> Result<PathBuf> {
        let file = File::open(artifact_path)
            .with_context(|| format!("open model archive {}", artifact_path.display()))?;
        let decoder = bzip2::read::BzDecoder::new(BufReader::new(file));
        let mut tarball = tar::Archive::new(decoder);
        tarball
            .unpack(&staging)
            .with_context(|| format!("unpack model archive {}", artifact_path.display()))?;
        let root = resolve_extracted_model_root(&staging, archive);
        if let Some(missing) = archive_model_missing_requirement(&root, archive) {
            return Err(anyhow::anyhow!(
                "model archive {} is missing {missing}",
                artifact_path.display()
            ));
        }
        Ok(root)
    })();
    let unpacked = match unpacked {
        Ok(root) => root,
        Err(error) => {
            fs::remove_dir_all(&staging).ok();
            return Err(error);
        }
    };

    let installed = model_root_path(models_dir, model_id);
    let replaced = unique_sibling_dir(models_dir, ARCHIVE_REPLACED_PREFIX, model_id);
    let had_previous = installed.exists();
    if had_previous {
        if let Err(error) = fs::rename(&installed, &replaced) {
            fs::remove_dir_all(&staging).ok();
            return Err(anyhow::Error::new(error)
                .context(format!("move previous model {} aside", installed.display())));
        }
    }
    if let Err(error) = fs::rename(&unpacked, &installed) {
        if had_previous {
            // Put the working install back before surfacing the failure.
            fs::rename(&replaced, &installed).ok();
        }
        fs::remove_dir_all(&staging).ok();
        return Err(anyhow::Error::new(error)
            .context(format!("install model tree at {}", installed.display())));
    }
    // No-op when staging WAS the unpacked root (it just moved).
    fs::remove_dir_all(&staging).ok();
    if had_previous {
        fs::remove_dir_all(&replaced).ok();
    }
    Ok(())
}

/// The directory inside the staging dir that actually holds the model: the
/// staging root itself, the declared `rootDir`, or a lone wrapper directory.
fn resolve_extracted_model_root(staging: &Path, archive: &VoiceModelCatalogArchive) -> PathBuf {
    if archive_model_missing_requirement(staging, archive).is_none() {
        return staging.to_path_buf();
    }
    if let Some(root_dir) = archive.root_dir.as_deref() {
        let candidate = staging.join(root_dir);
        if candidate.is_dir() {
            return candidate;
        }
    }
    if let Ok(entries) = fs::read_dir(staging) {
        let mut dirs = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>();
        if dirs.len() == 1 {
            return dirs.remove(0);
        }
    }
    staging.to_path_buf()
}

fn unique_sibling_dir(models_dir: &Path, prefix: &str, model_id: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    models_dir.join(format!("{prefix}{model_id}-{}-{nonce}", std::process::id()))
}

async fn download_model_file<F>(
    file: &VoiceModelCatalogFile,
    partial_path: &Path,
    cancel_flag: &Arc<AtomicBool>,
    resume_from_bytes: u64,
    mut on_chunk: F,
) -> Result<String>
where
    F: FnMut(u64),
{
    ensure_download_not_cancelled(cancel_flag)?;
    let client = reqwest::Client::builder()
        .build()
        .context("build voice model download HTTP client")?;
    let fallback = file
        .fallback_url
        .as_deref()
        .filter(|url| !url.is_empty() && *url != file.url);
    let primary = download_model_file_once(
        &client,
        file,
        &file.url,
        partial_path,
        cancel_flag,
        resume_from_bytes,
        &mut on_chunk,
    )
    .await;
    ensure_download_not_cancelled(cancel_flag)?;
    match (primary, fallback) {
        (Ok(actual), _) if actual == file.sha256 => Ok(actual),
        (Err(error), None) => Err(error),
        (Ok(_), None) => {
            fs::remove_file(partial_path).ok();
            Err(anyhow::anyhow!("SHA-256 mismatch for {}", file.name))
        }
        (_, Some(url)) => {
            // A failed response may have replaced or corrupted an existing prefix.
            // Always start the fallback from byte zero.
            match fs::remove_file(partial_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).context("clear partial before voice mirror fallback")
                }
            }
            on_chunk(0);
            let actual = download_model_file_once(
                &client,
                file,
                url,
                partial_path,
                cancel_flag,
                0,
                &mut on_chunk,
            )
            .await?;
            if actual != file.sha256 {
                fs::remove_file(partial_path).ok();
                return Err(anyhow::anyhow!("SHA-256 mismatch for {}", file.name));
            }
            Ok(actual)
        }
    }
}

async fn download_model_file_once<F>(
    client: &reqwest::Client,
    file: &VoiceModelCatalogFile,
    url: &str,
    partial_path: &Path,
    cancel_flag: &Arc<AtomicBool>,
    resume_from_bytes: u64,
    on_chunk: &mut F,
) -> Result<String>
where
    F: FnMut(u64),
{
    let mut request = client.get(url);
    if resume_from_bytes > 0 {
        request = request.header(
            reqwest::header::RANGE,
            format!("bytes={resume_from_bytes}-"),
        );
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("download voice model {} from {url}", file.name))?;
    if !response.status().is_success() {
        return Err(anyhow::anyhow!(
            "Download failed for {}: HTTP {}",
            file.name,
            response.status().as_u16()
        ));
    }
    let range_resumed =
        resume_from_bytes > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let mut hash = Sha256::new();
    if range_resumed {
        hash_existing_partial(&mut hash, partial_path)?;
    }
    let mut file_received_bytes = if range_resumed { resume_from_bytes } else { 0 };
    let mut output = if range_resumed {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(partial_path)
            .with_context(|| format!("open model partial {}", partial_path.display()))?
    } else {
        File::create(partial_path)
            .with_context(|| format!("create model partial {}", partial_path.display()))?
    };
    if range_resumed {
        on_chunk(file_received_bytes);
    } else if resume_from_bytes > 0 {
        on_chunk(0);
    }
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("read voice model chunk {}", file.name))?
    {
        ensure_download_not_cancelled(cancel_flag)?;
        output
            .write_all(&chunk)
            .with_context(|| format!("write model partial {}", partial_path.display()))?;
        hash.update(&chunk);
        file_received_bytes += chunk.len() as u64;
        on_chunk(file_received_bytes);
        ensure_download_not_cancelled(cancel_flag)?;
    }
    output
        .flush()
        .with_context(|| format!("flush model partial {}", partial_path.display()))?;
    Ok(format!("{:x}", hash.finalize()))
}

fn resumable_partial_len(partial_path: &Path, expected_size: u64) -> Result<u64> {
    let Ok(metadata) = fs::metadata(partial_path) else {
        return Ok(0);
    };
    let partial_len = metadata.len();
    if partial_len == 0 || partial_len >= expected_size {
        fs::remove_file(partial_path).with_context(|| {
            format!(
                "remove non-resumable model partial {}",
                partial_path.display()
            )
        })?;
        return Ok(0);
    }
    Ok(partial_len)
}

fn promote_complete_partial_if_valid(
    file: &VoiceModelCatalogFile,
    partial_path: &Path,
    target_path: &Path,
    hash_path: &Path,
) -> Result<bool> {
    let Ok(metadata) = fs::metadata(partial_path) else {
        return Ok(false);
    };
    if metadata.len() != file.size_bytes {
        return Ok(false);
    }

    let actual_sha256 = hash_file(partial_path)?;
    if actual_sha256 != file.sha256 {
        fs::remove_file(partial_path).ok();
        return Ok(false);
    }

    fs::rename(partial_path, target_path).with_context(|| {
        format!(
            "promote completed model partial {} -> {}",
            partial_path.display(),
            target_path.display()
        )
    })?;
    fs::write(hash_path, actual_sha256)
        .with_context(|| format!("write voice model hash {}", hash_path.display()))?;
    Ok(true)
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    hash_existing_partial(&mut hash, path)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_existing_partial(hash: &mut Sha256, partial_path: &Path) -> Result<()> {
    let mut input = File::open(partial_path)
        .with_context(|| format!("open existing model partial {}", partial_path.display()))?;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let bytes_read = input
            .read(&mut buffer)
            .with_context(|| format!("read existing model partial {}", partial_path.display()))?;
        if bytes_read == 0 {
            break;
        }
        hash.update(&buffer[..bytes_read]);
    }
    Ok(())
}

fn ensure_download_not_cancelled(cancel_flag: &Arc<AtomicBool>) -> Result<()> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(anyhow::anyhow!("Download cancelled."));
    }
    Ok(())
}

pub fn model_file_target_path(
    models_dir: &Path,
    model_id: &str,
    file: &VoiceModelCatalogFile,
) -> PathBuf {
    model_root_path(models_dir, model_id).join(file.relative_path.as_deref().unwrap_or(&file.name))
}

pub fn model_root_path(models_dir: &Path, model_id: &str) -> PathBuf {
    models_dir.join(model_id)
}

pub fn hash_sidecar_path(target_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}{}", target_path.display(), DOWNLOAD_HASH_SUFFIX))
}

pub fn model_download_lock_path(shared_state_dir: &Path, model_id: &str) -> PathBuf {
    shared_state_dir.join(format!("{model_id}{VOICE_MODEL_DOWNLOAD_LOCK_SUFFIX}"))
}

pub fn is_download_lock_owned_by(lock: &VoiceModelDownloadLock, identity: DownloadIdentity) -> bool {
    lock.app_id == identity.app_id && lock.pid == process::id()
}

pub fn break_stale_download_lock(lock_path: &Path, lock: &VoiceModelDownloadLock) {
    if let Some(partial_path) = lock.partial_path.as_deref() {
        fs::remove_file(partial_path).ok();
    }
    fs::remove_file(lock_path).ok();
}

fn write_download_lock(
    lock_path: &Path,
    model_id: &str,
    partial_path: Option<&Path>,
    identity: DownloadIdentity,
) -> Result<()> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create download lock dir {}", parent.display()))?;
    }
    let lock = VoiceModelDownloadLock {
        version: 1,
        model_id: model_id.to_string(),
        app_id: identity.app_id.to_string(),
        owner_label: Some(identity.owner_label.to_string()),
        pid: process::id(),
        heartbeat_at: now_rfc3339()?,
        stale_timeout_ms: Some(MODEL_DOWNLOAD_STALE_TIMEOUT_MS),
        partial_path: partial_path.map(display_path),
    };
    let temp_path = lock_path.with_file_name(format!(
        "{}.tmp",
        lock_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("voice-model.download.lock")
    ));
    fs::write(&temp_path, serde_json::to_vec_pretty(&lock)?)
        .with_context(|| format!("write temp download lock {}", temp_path.display()))?;
    fs::rename(&temp_path, lock_path).with_context(|| {
        format!(
            "rename temp download lock {} -> {}",
            temp_path.display(),
            lock_path.display()
        )
    })?;
    Ok(())
}

/// Every `*.download.lock` in the shared-state read dirs, the first dir's copy
/// winning a name clash, sorted by model id.
pub fn read_download_locks(
    read_dirs: &[PathBuf],
    identity: DownloadIdentity,
) -> Vec<VoiceModelDownloadLockStatus> {
    let mut lock_paths = HashMap::<String, PathBuf>::new();
    for shared_state_dir in read_dirs {
        let Ok(entries) = fs::read_dir(shared_state_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path
                .file_name()
                .and_then(|value| value.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if file_name.ends_with(VOICE_MODEL_DOWNLOAD_LOCK_SUFFIX) {
                lock_paths.entry(file_name).or_insert(path);
            }
        }
    }
    let mut locks = Vec::new();
    for path in lock_paths.into_values() {
        if let Some(lock) = read_download_lock(&path) {
            locks.push(download_lock_status(&path, lock, identity));
        }
    }
    locks.sort_by(|left, right| left.lock.model_id.cmp(&right.lock.model_id));
    locks
}

pub fn read_download_lock(path: &Path) -> Option<VoiceModelDownloadLock> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

pub fn download_lock_status(
    lock_path: &Path,
    lock: VoiceModelDownloadLock,
    identity: DownloadIdentity,
) -> VoiceModelDownloadLockStatus {
    let stale = is_download_lock_stale(&lock);
    let owned_by_this_app = lock.app_id == identity.app_id && lock.pid == process::id();
    let can_takeover = owned_by_this_app || stale;
    let owner = lock.owner_label.as_deref().unwrap_or(&lock.app_id);
    let message = if owned_by_this_app {
        format!("{owner} is downloading {}.", lock.model_id)
    } else if stale {
        format!("{owner} left a stale download lock for {}.", lock.model_id)
    } else {
        format!("{owner} is downloading {} on this machine.", lock.model_id)
    };
    VoiceModelDownloadLockStatus {
        lock_path: display_path(lock_path),
        lock,
        owned_by_this_app,
        stale,
        can_takeover,
        message: Some(message),
    }
}

pub fn is_download_lock_stale(lock: &VoiceModelDownloadLock) -> bool {
    let Ok(heartbeat_at) = OffsetDateTime::parse(&lock.heartbeat_at, &Rfc3339) else {
        return true;
    };
    let age_ms = (OffsetDateTime::now_utc() - heartbeat_at).whole_milliseconds();
    age_ms
        > i128::from(
            lock.stale_timeout_ms
                .unwrap_or(MODEL_DOWNLOAD_STALE_TIMEOUT_MS),
        )
}

fn now_rfc3339() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .context("format RFC3339 timestamp")
}

fn display_path(path: &Path) -> String {
    // dunce strips Windows \\?\ verbatim prefixes (Tauri path APIs can return
    // them canonicalized), so shown and engine-bound paths stay plain.
    dunce::simplified(path).to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINI: DownloadIdentity = DownloadIdentity {
        app_id: "ai.automater.mini",
        owner_label: "Automater Mini",
    };
    const OTHER: DownloadIdentity = DownloadIdentity {
        app_id: "ai.example.other",
        owner_label: "Other App",
    };

    fn temp_dir() -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "automater-voice-models-download-{}-{}",
            process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn download_lock_names_the_identity_that_wrote_it() {
        let dir = temp_dir();
        let lock_path = model_download_lock_path(&dir, "parakeet-tdt-0.6b-v3");
        assert_eq!(lock_path, dir.join("parakeet-tdt-0.6b-v3.download.lock"));
        write_download_lock(&lock_path, "parakeet-tdt-0.6b-v3", None, MINI).expect("write lock");
        let lock = read_download_lock(&lock_path).expect("read lock");
        assert_eq!((lock.version, lock.app_id.as_str()), (1, "ai.automater.mini"));
        assert_eq!(lock.owner_label.as_deref(), Some("Automater Mini"));
        assert_eq!(lock.stale_timeout_ms, Some(MODEL_DOWNLOAD_STALE_TIMEOUT_MS));
        assert!(!is_download_lock_stale(&lock));
        assert!(is_download_lock_owned_by(&lock, MINI));
        assert!(!is_download_lock_owned_by(&lock, OTHER), "another app id never owns it");
        let seen_by_other = read_download_locks(&[dir.clone()], OTHER);
        assert_eq!(seen_by_other.len(), 1);
        assert!(!seen_by_other[0].owned_by_this_app && !seen_by_other[0].can_takeover);
        assert_eq!(
            seen_by_other[0].message.as_deref(),
            Some("Automater Mini is downloading parakeet-tdt-0.6b-v3 on this machine.")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
