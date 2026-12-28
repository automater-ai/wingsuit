// SPDX-License-Identifier: Apache-2.0
//! Model downloader shared by Automater apps: per-file and archive installs
//! into the shared models dir, with `.partial` resume, SHA-256 checks,
//! mirror-then-upstream fallback, atomic archive extraction and the per-model
//! `<model id>.download.lock` that Automater Desktop, Core and Lite all honour.
//!
//! The host passes its identity (who the lock names), a cancel flag and a
//! progress callback; HTTP runs on the caller's async runtime.

use crate::{VoiceModelCatalogArchive, VoiceModelCatalogEntry, VoiceModelCatalogFile};
use automater_std::err::{self as anyhow, Context, Result};
use automater_json::{JsonDeserialize, JsonSerialize};
use automater_std::sha256::Sha256;
use std::{
    collections::HashMap,
    fs,
    fs::{File, OpenOptions},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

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

#[derive(Clone, Debug, JsonDeserialize, JsonSerialize)]
#[json(rename_all = "camelCase")]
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

#[derive(Clone, Debug, JsonSerialize)]
#[json(rename_all = "camelCase")]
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
        let decoder = automater_compress::bzip2::BzDecoder::new(BufReader::new(file));
        unpack_tar(decoder, &staging)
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

/// Minimal zero-dependency POSIX ustar / GNU-LongName / PAX tar unpacker.
///
/// Extracts regular files and directories under `dest`, rejecting path traversal
/// (`..`, absolute paths, or Windows prefixes).
fn unpack_tar<R: Read>(mut reader: R, dest: &Path) -> io::Result<()> {
    let mut header = [0u8; 512];
    let mut pending_gnu_long_name: Option<String> = None;
    let mut pending_pax_path: Option<String> = None;

    loop {
        if !read_tar_block(&mut reader, &mut header)? {
            break;
        }
        // Two consecutive zero blocks mark end-of-archive; a single zero block
        // is also treated as EOF once we see all zeros.
        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_size(&header[124..136])?;
        let typeflag = header[156];
        let padded_size = (size + 511) & !511;
        let pad_len = padded_size - size;

        match typeflag {
            b'L' => {
                // GNU LongName: payload is the NUL-terminated path for the next entry.
                let mut buf = vec![0u8; size as usize];
                reader.read_exact(&mut buf)?;
                skip_tar_bytes(&mut reader, pad_len)?;
                let trimmed = buf
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or(&buf);
                pending_gnu_long_name = Some(String::from_utf8_lossy(trimmed).into_owned());
                continue;
            }
            b'x' => {
                // PAX extended header for the next entry: `<len> <key>=<value>\n`.
                let mut buf = vec![0u8; size as usize];
                reader.read_exact(&mut buf)?;
                skip_tar_bytes(&mut reader, pad_len)?;
                if let Some(path) = parse_pax_path(&buf) {
                    pending_pax_path = Some(path);
                }
                continue;
            }
            b'g' => {
                // Global PAX header: skip payload.
                skip_tar_bytes(&mut reader, padded_size)?;
                continue;
            }
            _ => {}
        }

        let raw_path = pending_pax_path
            .take()
            .or_else(|| pending_gnu_long_name.take())
            .unwrap_or_else(|| parse_ustar_path(&header));

        let rel_path = sanitize_tar_rel_path(&raw_path)?;

        match typeflag {
            b'5' => {
                if !rel_path.as_os_str().is_empty() {
                    fs::create_dir_all(dest.join(&rel_path))?;
                }
                skip_tar_bytes(&mut reader, padded_size)?;
            }
            b'0' | 0 => {
                if rel_path.as_os_str().is_empty() {
                    skip_tar_bytes(&mut reader, padded_size)?;
                    continue;
                }
                let target = dest.join(&rel_path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&target)?;
                let mut limited = reader.by_ref().take(size);
                io::copy(&mut limited, &mut out)?;
                skip_tar_bytes(&mut reader, pad_len)?;
            }
            _ => {
                // Skip non-file/non-dir entries (symlinks, fifos, etc.).
                skip_tar_bytes(&mut reader, padded_size)?;
            }
        }
    }

    Ok(())
}

fn read_tar_block<R: Read>(reader: &mut R, buf: &mut [u8; 512]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..])? {
            0 if filled == 0 => return Ok(false),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated tar header block",
                ))
            }
            n => filled += n,
        }
    }
    Ok(true)
}

fn skip_tar_bytes<R: Read>(reader: &mut R, count: u64) -> io::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let mut limited = reader.take(count);
    let skipped = io::copy(&mut limited, &mut io::sink())?;
    if skipped != count {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated tar entry payload",
        ));
    }
    Ok(())
}

fn parse_tar_size(field: &[u8]) -> io::Result<u64> {
    // GNU base-256 binary size (high bit set).
    if field.first().is_some_and(|&b| b & 0x80 != 0) {
        let mut val: u64 = 0;
        for &b in &field[1..] {
            val = val
                .checked_shl(8)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "tar size overflow"))?
                | (b as u64);
        }
        return Ok(val);
    }
    let s = std::str::from_utf8(field)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid tar size"))?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid octal tar size"))
}

fn parse_ustar_path(header: &[u8; 512]) -> String {
    let name = c_str_bytes(&header[0..100]);
    let prefix = c_str_bytes(&header[345..500]);
    if prefix.is_empty() {
        String::from_utf8_lossy(name).into_owned()
    } else {
        format!(
            "{}/{}",
            String::from_utf8_lossy(prefix),
            String::from_utf8_lossy(name)
        )
    }
}

fn c_str_bytes(slice: &[u8]) -> &[u8] {
    slice.split(|&b| b == 0).next().unwrap_or(slice)
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);
    for line in text.lines() {
        if let Some((_, kv)) = line.split_once(' ') {
            if let Some(path) = kv.strip_prefix("path=") {
                return Some(path.to_string());
            }
        }
    }
    None
}

fn sanitize_tar_rel_path(raw: &str) -> io::Result<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let mut rel = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            std::path::Component::Normal(part) => rel.push(part),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsafe tar entry path: {raw}"),
                ));
            }
        }
    }
    Ok(rel)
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
    let client = automater_std::http::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(60))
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
    client: &automater_std::http::Client,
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
            automater_std::http::header::RANGE,
            format!("bytes={resume_from_bytes}-"),
        );
    }
    let response = automater_std::http::race_cancel(cancel_flag, request.send())
        .await
        .ok_or_else(|| anyhow::anyhow!("Download cancelled."))?
        .with_context(|| format!("download voice model {} from {url}", file.name))?;
    if !response.status().is_success() {
        return Err(anyhow::anyhow!(
            "Download failed for {}: HTTP {}",
            file.name,
            response.status().as_u16()
        ));
    }
    let range_resumed =
        resume_from_bytes > 0 && response.status() == automater_std::http::StatusCode::PARTIAL_CONTENT;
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
    while let Some(chunk) = automater_std::http::race_cancel(cancel_flag, response.chunk())
        .await
        .ok_or_else(|| anyhow::anyhow!("Download cancelled."))?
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
    Ok(hash.finalize_hex())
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
    Ok(hash.finalize_hex())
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
    fs::write(&temp_path, automater_json::to_vec_pretty(&lock)?)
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
    automater_json::from_str(&fs::read_to_string(path).ok()?).ok()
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
    let Ok(age_ms) = automater_std::time::age_millis_since_rfc3339(&lock.heartbeat_at) else {
        return true;
    };
    age_ms
        > i128::from(
            lock.stale_timeout_ms
                .unwrap_or(MODEL_DOWNLOAD_STALE_TIMEOUT_MS),
        )
}

fn now_rfc3339() -> Result<String> {
    Ok(automater_std::time::now_rfc3339())
}

fn display_path(path: &Path) -> String {
    // automater_std::path::simplified strips Windows \\?\ verbatim prefixes (Tauri path APIs can return
    // them canonicalized), so shown and engine-bound paths stay plain.
    automater_std::path::simplified(path).to_string_lossy().to_string()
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

    fn push_tar_entry(out: &mut Vec<u8>, name: &str, typeflag: u8, payload: &[u8]) {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len().min(100)].copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        let size_octal = format!("{:011o}\0", payload.len());
        header[124..136].copy_from_slice(size_octal.as_bytes());
        header[156] = typeflag;
        header[257..263].copy_from_slice(b"ustar\0");
        out.extend_from_slice(&header);
        out.extend_from_slice(payload);
        let rem = payload.len() % 512;
        if rem != 0 {
            out.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }

    #[test]
    fn unpack_tar_extracts_ustar_gnu_longname_and_rejects_traversal() {
        let dir = temp_dir();
        let mut archive = Vec::new();
        push_tar_entry(&mut archive, "model/", b'5', b"");
        push_tar_entry(&mut archive, "model/tokens.txt", b'0', b"a 0\nb 1\n");
        let long_name = format!("model/{}/weights.bin", "nested_dir_segment".repeat(6));
        push_tar_entry(&mut archive, "././@LongLink", b'L', long_name.as_bytes());
        push_tar_entry(&mut archive, "truncated", b'0', b"bin-data");
        archive.extend_from_slice(&[0u8; 1024]);

        unpack_tar(archive.as_slice(), &dir).expect("unpack valid tar");
        assert_eq!(
            fs::read_to_string(dir.join("model/tokens.txt")).unwrap(),
            "a 0\nb 1\n"
        );
        assert_eq!(fs::read(dir.join(&long_name)).unwrap(), b"bin-data");

        let mut evil = Vec::new();
        push_tar_entry(&mut evil, "../escape.txt", b'0', b"nope");
        evil.extend_from_slice(&[0u8; 1024]);
        assert!(unpack_tar(evil.as_slice(), &dir).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
