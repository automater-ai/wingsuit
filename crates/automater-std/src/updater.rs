//! First-party Tauri v2-compatible signed updater engine replacing
//! `reqwest-updater` and `tauri-plugin-updater`.
//!
//! Provides pure-Rust RFC 7693 BLAKE2b-512, Minisign (`"Ed"` and `"ED"`) dual
//! signature verification, SemVer 2.0 comparison, Tauri dynamic & static
//! `latest.json` manifest parsing, HTTPS-enforced streaming downloads, and
//! platform-native installation (Windows NSIS/MSI, Linux AppImage, macOS `.app`).

use std::cmp::Ordering;
#[cfg(any(windows, test))]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Maximum permitted update artifact payload size (512 MiB).
pub const MAX_UPDATE_DOWNLOAD_BYTES: usize = 512 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdaterError {
    InvalidPublicKey(String),
    InvalidSignature(String),
    KeyIdMismatch,
    UnsupportedAlgorithm,
    SignatureVerificationFailed,
    InvalidSemVer(String),
    InvalidConfig(String),
    InvalidManifest(String),
    InsecureTransport,
    PackageManagedInstall,
    Http(String),
    Io(String),
    InstallFailed(String),
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPublicKey(msg) => write!(f, "invalid minisign public key: {msg}"),
            Self::InvalidSignature(msg) => write!(f, "invalid minisign signature: {msg}"),
            Self::KeyIdMismatch => f.write_str("minisign key ID mismatch"),
            Self::UnsupportedAlgorithm => f.write_str("unsupported minisign signature algorithm"),
            Self::SignatureVerificationFailed => {
                f.write_str("minisign Ed25519 signature verification failed")
            }
            Self::InvalidSemVer(msg) => write!(f, "invalid semantic version: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid updater configuration: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid update manifest: {msg}"),
            Self::InsecureTransport => {
                f.write_str("insecure non-HTTPS updater URL rejected by transport policy")
            }
            Self::PackageManagedInstall => {
                f.write_str("Linux self-update requires an AppImage installation (APPIMAGE unset)")
            }
            Self::Http(msg) => write!(f, "updater HTTP error: {msg}"),
            Self::Io(msg) => write!(f, "updater I/O error: {msg}"),
            Self::InstallFailed(msg) => write!(f, "update installation failed: {msg}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

impl From<crate::http::Error> for UpdaterError {
    fn from(err: crate::http::Error) -> Self {
        let msg = err.to_string();
        if (err.is_redirect() || err.is_builder()) && msg.contains("HTTPS required") {
            return Self::InsecureTransport;
        }
        Self::Http(msg)
    }
}

impl From<std::io::Error> for UpdaterError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 7693 BLAKE2b-512
// ---------------------------------------------------------------------------

const BLAKE2B_IV: [u64; 8] = [
    0x6A09_E667_F3BC_C908,
    0xBB67_AE85_84CA_A73B,
    0x3C6E_F372_FE94_F82B,
    0xA54F_F53A_5F1D_36F1,
    0x510E_527F_ADE6_82D1,
    0x9B05_688C_2B3E_6C1F,
    0x1F83_D9AB_FB41_BD6B,
    0x5BE0_CD19_137E_2179,
];

const BLAKE2B_SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

#[inline]
fn blake2b_g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn blake2b_compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for (i, chunk) in block.chunks_exact(8).enumerate() {
        m[i] = u64::from_le_bytes(chunk.try_into().unwrap());
    }

    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&BLAKE2B_IV);

    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }

    for round in 0..12 {
        let s = &BLAKE2B_SIGMA[round % 10];
        blake2b_g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        blake2b_g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        blake2b_g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        blake2b_g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);

        blake2b_g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        blake2b_g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        blake2b_g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        blake2b_g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }

    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

/// Compute an unkeyed 64-byte BLAKE2b-512 digest per RFC 7693.
pub fn blake2b_512(data: &[u8]) -> [u8; 64] {
    let mut h = BLAKE2B_IV;
    // Parameter block: fanout = 1, depth = 1, key length = 0, digest length = 64 (0x40).
    h[0] ^= 0x0101_0040;

    if data.is_empty() {
        let empty_block = [0u8; 128];
        blake2b_compress(&mut h, &empty_block, 0, true);
    } else {
        let mut offset = 0usize;
        let mut total: u128 = 0;
        while data.len() - offset > 128 {
            let block: &[u8; 128] = data[offset..offset + 128].try_into().unwrap();
            total += 128;
            blake2b_compress(&mut h, block, total, false);
            offset += 128;
        }
        let rem = &data[offset..];
        total += rem.len() as u128;
        let mut final_block = [0u8; 128];
        final_block[..rem.len()].copy_from_slice(rem);
        blake2b_compress(&mut h, &final_block, total, true);
    }

    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Minisign signature verification ("Ed" legacy and "ED" BLAKE2b-512 prehashed)
// ---------------------------------------------------------------------------

fn decode_b64_strict(s: &str) -> Result<Vec<u8>, crate::base64::Base64Error> {
    let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if cleaned.contains('=') || cleaned.len().is_multiple_of(4) {
        crate::base64::decode_standard(&cleaned)
    } else {
        crate::base64::decode_standard_no_pad(&cleaned)
    }
}

fn unwrap_minisign_text(raw_or_b64: &str) -> Result<String, String> {
    let trimmed = raw_or_b64.trim();
    if trimmed.is_empty() {
        return Err("empty input".to_string());
    }
    if trimmed.starts_with("untrusted comment:") {
        return Ok(trimmed.to_string());
    }
    let decoded = decode_b64_strict(trimmed).map_err(|e| format!("base64 decode failed: {e}"))?;
    String::from_utf8(decoded).map_err(|_| "decoded minisign text is not valid UTF-8".to_string())
}

fn parse_minisign_pubkey(pubkey_b64_or_text: &str) -> Result<([u8; 8], [u8; 32]), UpdaterError> {
    let text = unwrap_minisign_text(pubkey_b64_or_text).map_err(UpdaterError::InvalidPublicKey)?;
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));

    let line1 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidPublicKey("missing comment line".into()))?;
    if !line1.starts_with("untrusted comment:") {
        return Err(UpdaterError::InvalidPublicKey(
            "line 1 must start with 'untrusted comment:'".into(),
        ));
    }

    let line2 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidPublicKey("missing public key payload line".into()))?
        .trim();
    if lines.any(|rest| !rest.trim().is_empty()) {
        return Err(UpdaterError::InvalidPublicKey(
            "unexpected trailing lines in public key".into(),
        ));
    }

    let bytes = decode_b64_strict(line2)
        .map_err(|e| UpdaterError::InvalidPublicKey(format!("invalid key base64: {e}")))?;
    if bytes.len() != 42 {
        return Err(UpdaterError::InvalidPublicKey(format!(
            "expected 42-byte minisign public key, got {}",
            bytes.len()
        )));
    }
    if &bytes[0..2] != b"Ed" {
        return Err(UpdaterError::InvalidPublicKey(
            "public key algorithm prefix must be 'Ed'".into(),
        ));
    }

    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&bytes[2..10]);
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&bytes[10..42]);
    Ok((key_id, pk))
}

/// Verify a Minisign signature (`"Ed"` raw Ed25519 or `"ED"` BLAKE2b-512 prehashed)
/// including key-ID enforcement and the global signature over `sig || trusted_comment`.
pub fn verify_minisign(
    pubkey_b64_or_text: &str,
    data: &[u8],
    sig_b64_or_text: &str,
) -> Result<(), UpdaterError> {
    let (key_id, ed25519_pk) = parse_minisign_pubkey(pubkey_b64_or_text)?;
    let sig_text =
        unwrap_minisign_text(sig_b64_or_text).map_err(UpdaterError::InvalidSignature)?;

    let mut lines = sig_text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l));

    let line1 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing untrusted comment line".into()))?;
    if !line1.starts_with("untrusted comment:") {
        return Err(UpdaterError::InvalidSignature(
            "line 1 must start with 'untrusted comment:'".into(),
        ));
    }

    let line2 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing signature line".into()))?
        .trim();
    let sig_box = decode_b64_strict(line2)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid signature base64: {e}")))?;
    if sig_box.len() != 74 {
        return Err(UpdaterError::InvalidSignature(format!(
            "expected 74-byte minisign signature payload, got {}",
            sig_box.len()
        )));
    }

    let alg = &sig_box[0..2];
    let sig_key_id = &sig_box[2..10];
    let sig = &sig_box[10..74];

    if !matches!(alg, b"Ed" | b"ED") {
        return Err(UpdaterError::UnsupportedAlgorithm);
    }
    if sig_key_id != key_id {
        return Err(UpdaterError::KeyIdMismatch);
    }

    let line3 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing trusted comment line".into()))?;
    let trusted_comment = line3.strip_prefix("trusted comment: ").ok_or_else(|| {
        UpdaterError::InvalidSignature("line 3 must start with 'trusted comment: '".into())
    })?;

    let line4 = lines
        .next()
        .ok_or_else(|| UpdaterError::InvalidSignature("missing global signature line".into()))?
        .trim();
    if lines.any(|rest| !rest.trim().is_empty()) {
        return Err(UpdaterError::InvalidSignature(
            "unexpected trailing lines in signature".into(),
        ));
    }
    let global_sig = decode_b64_strict(line4).map_err(|e| {
        UpdaterError::InvalidSignature(format!("invalid global signature base64: {e}"))
    })?;
    if global_sig.len() != 64 {
        return Err(UpdaterError::InvalidSignature(format!(
            "expected 64-byte global signature, got {}",
            global_sig.len()
        )));
    }

    let main_ok = match alg {
        b"Ed" => crate::crypto::ed25519_verify(&ed25519_pk, data, sig),
        b"ED" => {
            let digest = blake2b_512(data);
            crate::crypto::ed25519_verify(&ed25519_pk, &digest, sig)
        }
        _ => return Err(UpdaterError::UnsupportedAlgorithm),
    };
    if !main_ok {
        return Err(UpdaterError::SignatureVerificationFailed);
    }

    let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
    global_msg.extend_from_slice(sig);
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    if !crate::crypto::ed25519_verify(&ed25519_pk, &global_msg, &global_sig) {
        return Err(UpdaterError::SignatureVerificationFailed);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// SemVer 2.0 comparison
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
enum PrereleaseSeg<'a> {
    Numeric(&'a str),
    AlphaNumeric(&'a str),
}

impl Ord for PrereleaseSeg<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => {
                let a_trim = a.trim_start_matches('0');
                let b_trim = b.trim_start_matches('0');
                a_trim.len().cmp(&b_trim.len()).then_with(|| a_trim.cmp(b_trim))
            }
            // SemVer 2.0 §11.4.1: Numeric identifiers always have lower precedence than non-numeric.
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseSeg<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PrereleaseSeg<'a>>,
}

impl Ord for SemVer<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let core_cmp = (self.major, self.minor, self.patch).cmp(&(
            other.major,
            other.minor,
            other.patch,
        ));
        if core_cmp != Ordering::Equal {
            return core_cmp;
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            // SemVer 2.0 §11.3: Normal version has higher precedence than a pre-release version.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    let c = a.cmp(b);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for SemVer<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver_num(seg: &str, raw: &str) -> Result<u64, UpdaterError> {
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdaterError::InvalidSemVer(raw.to_string()));
    }
    if seg.len() > 1 && seg.starts_with('0') {
        return Err(UpdaterError::InvalidSemVer(format!(
            "leading zero in numeric component of {raw:?}"
        )));
    }
    seg.parse::<u64>()
        .map_err(|_| UpdaterError::InvalidSemVer(raw.to_string()))
}

fn is_semver_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn parse_semver(raw: &str) -> Result<SemVer<'_>, UpdaterError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        return Err(UpdaterError::InvalidSemVer(raw.to_string()));
    }

    let (before_build, build_opt) = match stripped.split_once('+') {
        Some((b, build)) => (b, Some(build)),
        None => (stripped, None),
    };
    if let Some(build) = build_opt {
        if build.is_empty()
            || build
                .split('.')
                .any(|s| s.is_empty() || !s.bytes().all(is_semver_ident_char))
        {
            return Err(UpdaterError::InvalidSemVer(raw.to_string()));
        }
    }

    let (core, pre_opt) = match before_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (before_build, None),
    };

    let mut parts = core.split('.');
    let major = parse_semver_num(
        parts
            .next()
            .ok_or_else(|| UpdaterError::InvalidSemVer(raw.to_string()))?,
        raw,
    )?;
    let minor = parse_semver_num(
        parts
            .next()
            .ok_or_else(|| UpdaterError::InvalidSemVer(raw.to_string()))?,
        raw,
    )?;
    let patch = parse_semver_num(
        parts
            .next()
            .ok_or_else(|| UpdaterError::InvalidSemVer(raw.to_string()))?,
        raw,
    )?;
    if parts.next().is_some() {
        return Err(UpdaterError::InvalidSemVer(raw.to_string()));
    }

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return Err(UpdaterError::InvalidSemVer(raw.to_string()));
        }
        for seg in pre.split('.') {
            if seg.is_empty() || !seg.bytes().all(is_semver_ident_char) {
                return Err(UpdaterError::InvalidSemVer(raw.to_string()));
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                if seg.len() > 1 && seg.starts_with('0') {
                    return Err(UpdaterError::InvalidSemVer(format!(
                        "leading zero in numeric prerelease identifier of {raw:?}"
                    )));
                }
                prerelease.push(PrereleaseSeg::Numeric(seg));
            } else {
                prerelease.push(PrereleaseSeg::AlphaNumeric(seg));
            }
        }
    }

    Ok(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Return `Ok(true)` iff `candidate` is strictly newer than `current` according to SemVer 2.0.
pub fn is_newer_version(current: &str, candidate: &str) -> Result<bool, UpdaterError> {
    let cur = parse_semver(current)?;
    let cand = parse_semver(candidate)?;
    Ok(cand > cur)
}

// ---------------------------------------------------------------------------
// Target helpers & endpoint template expansion
// ---------------------------------------------------------------------------

/// Tauri v2-compatible updater OS identifier (`"windows"`, `"darwin"`, `"linux"`, etc.).
pub fn updater_target_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "freebsd") {
        "freebsd"
    } else if cfg!(target_os = "openbsd") {
        "openbsd"
    } else if cfg!(target_os = "netbsd") {
        "netbsd"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else {
        std::env::consts::OS
    }
}

/// Tauri v2-compatible updater architecture identifier (`"x86_64"`, `"aarch64"`, `"i686"`, `"armv7"`, etc.).
pub fn updater_target_arch() -> &'static str {
    if cfg!(target_arch = "x86") {
        "i686"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "arm") {
        "armv7"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "riscv64") {
        "riscv64"
    } else {
        std::env::consts::ARCH
    }
}

fn percent_encode_unreserved(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Expand `{{target}}`, `{{arch}}`, and `{{current_version}}` placeholders in an updater endpoint URL.
pub fn expand_endpoint_template(raw: &str, current_version: &str) -> String {
    let encoded_ver = percent_encode_unreserved(current_version.trim());
    raw.replace("{{target}}", updater_target_os())
        .replace("{{arch}}", updater_target_arch())
        .replace("{{current_version}}", &encoded_ver)
}

// ---------------------------------------------------------------------------
// Manifest parsing (dynamic server JSON + static multi-platform latest.json)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedManifest {
    pub version: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub url: String,
    pub signature: String,
}

fn extract_optional_str(
    obj: &automater_json::Map<String, automater_json::Value>,
    key: &str,
) -> Result<Option<String>, UpdaterError> {
    match obj.get(key) {
        None | Some(automater_json::Value::Null) => Ok(None),
        Some(automater_json::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(UpdaterError::InvalidManifest(format!(
            "field {key:?} must be a string or null"
        ))),
    }
}

fn extract_url_and_sig(
    obj: &automater_json::Map<String, automater_json::Value>,
) -> Result<(String, String), UpdaterError> {
    let url = obj
        .get("url")
        .and_then(automater_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| UpdaterError::InvalidManifest("missing non-empty 'url'".into()))?
        .to_string();
    let signature = obj
        .get("signature")
        .and_then(automater_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| UpdaterError::InvalidManifest("missing non-empty 'signature'".into()))?
        .to_string();
    Ok((url, signature))
}

/// Parse a Tauri v2 dynamic or static `latest.json` update manifest for `(target_os, target_arch)`.
pub fn parse_manifest_for_target(
    json_str: &str,
    target_os: &str,
    target_arch: &str,
) -> Result<Option<ParsedManifest>, UpdaterError> {
    let val: automater_json::Value = automater_json::from_str(json_str)
        .map_err(|e| UpdaterError::InvalidManifest(format!("JSON parse error: {e}")))?;
    let obj = val
        .as_object()
        .ok_or_else(|| UpdaterError::InvalidManifest("manifest root must be a JSON object".into()))?;

    let version = obj
        .get("version")
        .and_then(automater_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| UpdaterError::InvalidManifest("missing non-empty 'version'".into()))?
        .to_string();
    let notes = extract_optional_str(obj, "notes")?;
    let pub_date = extract_optional_str(obj, "pub_date")?;

    // 1. Dynamic server response with top-level `url` and `signature`.
    if obj.contains_key("url") || obj.contains_key("signature") {
        let (url, signature) = extract_url_and_sig(obj)?;
        return Ok(Some(ParsedManifest {
            version,
            notes,
            pub_date,
            url,
            signature,
        }));
    }

    // 2. Static multi-platform `latest.json` with `platforms` map.
    let platforms_val = obj.get("platforms").ok_or_else(|| {
        UpdaterError::InvalidManifest(
            "manifest must contain either top-level 'url'/'signature' or 'platforms'".into(),
        )
    })?;
    let platforms = platforms_val
        .as_object()
        .ok_or_else(|| UpdaterError::InvalidManifest("'platforms' must be a JSON object".into()))?;

    let base_key = format!("{target_os}-{target_arch}");
    let preferred_suffixes: &[&str] = match target_os {
        "windows" => &["nsis", "msi"],
        // Linux self-update only supports AppImage; never select .deb/.rpm packages.
        "linux" => &["appimage"],
        "darwin" | "macos" => &["app"],
        _ => &[],
    };

    let mut selected = platforms.get(&base_key);
    if selected.is_none() {
        for suffix in preferred_suffixes {
            let candidate_key = format!("{base_key}-{suffix}");
            if let Some(entry) = platforms.get(&candidate_key) {
                selected = Some(entry);
                break;
            }
        }
    }
    if selected.is_none() {
        let prefix = format!("{base_key}-");
        selected = platforms
            .iter()
            .find(|(k, v)| {
                if !k.starts_with(&prefix) {
                    return false;
                }
                if target_os == "linux" {
                    let lower = k.to_ascii_lowercase();
                    if lower.ends_with("-deb") || lower.ends_with("-rpm") {
                        return false;
                    }
                    if let Some(url) = v
                        .as_object()
                        .and_then(|o| o.get("url"))
                        .and_then(automater_json::Value::as_str)
                    {
                        if is_unsupported_linux_package_url(url) {
                            return false;
                        }
                    }
                }
                true
            })
            .map(|(_, v)| v);
    }

    let Some(platform_entry) = selected else {
        return Ok(None);
    };
    let platform_obj = platform_entry.as_object().ok_or_else(|| {
        UpdaterError::InvalidManifest(format!("platform entry for {base_key} must be an object"))
    })?;
    let (url, signature) = extract_url_and_sig(platform_obj)?;
    if target_os == "linux" && is_unsupported_linux_package_url(&url) {
        return Ok(None);
    }

    Ok(Some(ParsedManifest {
        version,
        notes,
        pub_date,
        url,
        signature,
    }))
}

// ---------------------------------------------------------------------------
// UpdaterConfig, CheckedUpdate, check_update, download_and_verify, install
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WindowsInstallMode {
    #[default]
    Passive,
    Quiet,
    BasicUi,
}

impl WindowsInstallMode {
    pub fn from_config_str(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("quiet") {
            Self::Quiet
        } else if trimmed.eq_ignore_ascii_case("basicui") || trimmed.eq_ignore_ascii_case("basic_ui")
        {
            Self::BasicUi
        } else {
            Self::Passive
        }
    }
}

#[derive(Clone, Debug)]
pub struct UpdaterConfig {
    pub endpoints: Vec<String>,
    pub pubkey: String,
    pub current_version: String,
    pub check_timeout: Option<Duration>,
    pub download_timeout: Option<Duration>,
    pub redirect_policy: crate::http::redirect::Policy,
    pub allow_insecure_http: bool,
    pub windows_install_mode: WindowsInstallMode,
}

impl UpdaterConfig {
    pub fn from_tauri_plugin_json(
        plugin_cfg: &automater_json::Value,
        current_version: impl Into<String>,
    ) -> Result<Self, UpdaterError> {
        let obj = plugin_cfg.as_object().ok_or_else(|| {
            UpdaterError::InvalidConfig("updater plugin config must be a JSON object".into())
        })?;

        let pubkey = obj
            .get("pubkey")
            .and_then(automater_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| UpdaterError::InvalidConfig("missing non-empty 'pubkey'".into()))?
            .to_string();

        let endpoints_arr = obj
            .get("endpoints")
            .and_then(automater_json::Value::as_array)
            .ok_or_else(|| UpdaterError::InvalidConfig("missing 'endpoints' array".into()))?;
        let mut endpoints = Vec::with_capacity(endpoints_arr.len());
        for item in endpoints_arr {
            let ep = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    UpdaterError::InvalidConfig("every endpoint must be a non-empty string".into())
                })?;
            endpoints.push(ep.to_string());
        }
        if endpoints.is_empty() {
            return Err(UpdaterError::InvalidConfig(
                "'endpoints' array must not be empty".into(),
            ));
        }

        let allow_insecure_http = obj
            .get("dangerousInsecureTransportProtocol")
            .and_then(automater_json::Value::as_bool)
            .unwrap_or(false);

        let windows_install_mode = obj
            .get("windows")
            .and_then(|w| w.get("installMode"))
            .and_then(automater_json::Value::as_str)
            .map(WindowsInstallMode::from_config_str)
            .unwrap_or(WindowsInstallMode::Passive);

        Ok(Self {
            endpoints,
            pubkey,
            current_version: current_version.into(),
            check_timeout: Some(Duration::from_secs(30)),
            download_timeout: None,
            redirect_policy: crate::http::redirect::Policy::default(),
            allow_insecure_http,
            windows_install_mode,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedUpdate {
    pub current_version: String,
    pub version: String,
    pub body: Option<String>,
    pub date: Option<String>,
    pub download_url: String,
    pub signature: String,
}

fn ensure_url_transport(raw_url: &str, allow_insecure_http: bool, is_manifest: bool) -> Result<(), UpdaterError> {
    let parsed = crate::url::Url::parse(raw_url).map_err(|e| {
        if is_manifest {
            UpdaterError::InvalidManifest(format!("invalid download URL {raw_url:?}: {e}"))
        } else {
            UpdaterError::InvalidConfig(format!("invalid endpoint URL {raw_url:?}: {e}"))
        }
    })?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if allow_insecure_http => Ok(()),
        _ if !allow_insecure_http => Err(UpdaterError::InsecureTransport),
        other => Err(if is_manifest {
            UpdaterError::InvalidManifest(format!("unsupported download URL scheme {other:?}"))
        } else {
            UpdaterError::InvalidConfig(format!("unsupported endpoint URL scheme {other:?}"))
        }),
    }
}

/// User-Agent header sent by Automater's first-party updater (matched by `services/www-server` update brake & miss telemetry).
pub const UPDATER_USER_AGENT: &str = "automater-updater/0.1";

/// Check configured endpoints for a newer signed update targeting the current OS and architecture.
pub async fn check_update(config: &UpdaterConfig) -> Result<Option<CheckedUpdate>, UpdaterError> {
    if config.endpoints.is_empty() {
        return Err(UpdaterError::InvalidConfig(
            "no updater endpoints configured".into(),
        ));
    }
    // Validate pubkey upfront so misconfigured keys fail fast.
    let _ = parse_minisign_pubkey(&config.pubkey)?;

    let mut builder = crate::http::Client::builder()
        .user_agent(UPDATER_USER_AGENT)
        .redirect(config.redirect_policy)
        .https_only(!config.allow_insecure_http);
    if let Some(timeout) = config.check_timeout {
        builder = builder.timeout(timeout);
    }
    let client = builder.build()?;

    let mut last_err: Option<UpdaterError> = None;
    for raw_ep in &config.endpoints {
        let expanded = expand_endpoint_template(raw_ep, &config.current_version);
        ensure_url_transport(&expanded, config.allow_insecure_http, false)?;

        let send_res = client
            .get(&expanded)
            .header(crate::http::header::ACCEPT, "application/json")
            .send()
            .await;

        let resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                let mapped = UpdaterError::from(e);
                if mapped == UpdaterError::InsecureTransport {
                    return Err(mapped);
                }
                last_err = Some(mapped);
                continue;
            }
        };

        if resp.status() == crate::http::StatusCode::NO_CONTENT {
            return Ok(None);
        }

        let resp = match resp.error_for_status() {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(UpdaterError::from(e));
                continue;
            }
        };

        let body_text = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                last_err = Some(UpdaterError::from(e));
                continue;
            }
        };

        let Some(manifest) =
            parse_manifest_for_target(&body_text, updater_target_os(), updater_target_arch())?
        else {
            return Ok(None);
        };

        ensure_url_transport(&manifest.url, config.allow_insecure_http, true)?;

        if !is_newer_version(&config.current_version, &manifest.version)? {
            return Ok(None);
        }

        return Ok(Some(CheckedUpdate {
            current_version: config.current_version.clone(),
            version: manifest.version,
            body: manifest.notes,
            date: manifest.pub_date,
            download_url: manifest.url,
            signature: manifest.signature,
        }));
    }

    Err(last_err.unwrap_or_else(|| UpdaterError::Http("all updater endpoints failed".into())))
}

/// Stream-download an update payload (capped at 512 MiB) and verify its Minisign signature
/// before returning the verified artifact bytes.
pub async fn download_and_verify<FStart, FChunk>(
    config: &UpdaterConfig,
    update: &CheckedUpdate,
    on_started: FStart,
    mut on_chunk: FChunk,
) -> Result<Vec<u8>, UpdaterError>
where
    FStart: FnOnce(Option<u64>),
    FChunk: FnMut(usize),
{
    ensure_url_transport(&update.download_url, config.allow_insecure_http, true)?;
    let _ = parse_minisign_pubkey(&config.pubkey)?;

    let mut builder = crate::http::Client::builder()
        .user_agent(UPDATER_USER_AGENT)
        .redirect(config.redirect_policy)
        .https_only(!config.allow_insecure_http)
        .max_response_bytes(MAX_UPDATE_DOWNLOAD_BYTES);
    if let Some(timeout) = config.download_timeout {
        builder = builder.timeout(timeout);
    }
    let client = builder.build()?;

    let mut resp = client
        .get(&update.download_url)
        .send()
        .await?
        .error_for_status()?;

    let content_len = resp.content_length();
    if let Some(cl) = content_len {
        if cl > MAX_UPDATE_DOWNLOAD_BYTES as u64 {
            return Err(UpdaterError::Http(format!(
                "update payload Content-Length {cl} exceeds {MAX_UPDATE_DOWNLOAD_BYTES} byte limit"
            )));
        }
    }

    on_started(content_len);

    let initial_cap = content_len
        .and_then(|cl| usize::try_from(cl.min(8 * 1024 * 1024)).ok())
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);

    while let Some(chunk) = resp.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > MAX_UPDATE_DOWNLOAD_BYTES {
            return Err(UpdaterError::Http(format!(
                "update payload exceeded {MAX_UPDATE_DOWNLOAD_BYTES} byte limit"
            )));
        }
        on_chunk(chunk.len());
        bytes.extend_from_slice(&chunk);
    }

    verify_minisign(&config.pubkey, &bytes, &update.signature)?;
    Ok(bytes)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn random_hex_nonce() -> Result<String, UpdaterError> {
    let bytes = crate::rand::random_array::<8>()
        .map_err(|e| UpdaterError::Io(format!("CSPRNG failed: {e}")))?;
    Ok(crate::hex::encode(bytes))
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 1952 Gzip + RFC 1951 DEFLATE Inflate + Safe POSIX/GNU/PAX Tar
// ---------------------------------------------------------------------------

const MAX_TAR_METADATA_BYTES: usize = 1024 * 1024;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            j += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}

struct BitReader<'a> {
    input: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

impl<'a> BitReader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn fill(&mut self) {
        while self.bit_count <= 56 && self.pos < self.input.len() {
            self.bit_buf |= u64::from(self.input[self.pos]) << self.bit_count;
            self.bit_count += 8;
            self.pos += 1;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u32, UpdaterError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bit_count < n {
            self.fill();
        }
        if self.bit_count < n {
            return Err(UpdaterError::InstallFailed(
                "unexpected EOF in deflate bitstream".into(),
            ));
        }
        let val = (self.bit_buf & ((1u64 << n) - 1)) as u32;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(val)
    }

    fn align_and_rewind(&mut self) -> usize {
        let discard = self.bit_count & 7;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
        let whole_bytes = (self.bit_count / 8) as usize;
        self.pos -= whole_bytes;
        self.bit_buf = 0;
        self.bit_count = 0;
        self.pos
    }

    fn read_aligned_slice(&mut self, len: usize) -> Result<&'a [u8], UpdaterError> {
        let end = self.pos.checked_add(len).ok_or_else(|| {
            UpdaterError::InstallFailed("deflate stored block length overflow".into())
        })?;
        if end > self.input.len() {
            return Err(UpdaterError::InstallFailed(
                "unexpected EOF in deflate stored block".into(),
            ));
        }
        let slice = &self.input[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
}

const HUFF_MAX_BITS: usize = 15;
const HUFF_FAST_BITS: u32 = 9;
const HUFF_FAST_SIZE: usize = 1 << HUFF_FAST_BITS;
const HUFF_FAST_MASK: u64 = (HUFF_FAST_SIZE - 1) as u64;

#[inline]
fn reverse_low_bits(code: u32, len: u32) -> u32 {
    code.reverse_bits() >> (32 - len)
}

struct HuffmanTree {
    counts: [u16; HUFF_MAX_BITS + 1],
    symbols: Vec<u16>,
    /// Fast 9-bit lookup table: `((len as u16) << 10) | sym`; `0` means slow path.
    fast: [u16; HUFF_FAST_SIZE],
}

impl HuffmanTree {
    fn build(lengths: &[u8], allow_empty: bool) -> Result<Self, UpdaterError> {
        let mut counts = [0u16; HUFF_MAX_BITS + 1];
        for &len in lengths {
            let l = usize::from(len);
            if l > HUFF_MAX_BITS {
                return Err(UpdaterError::InstallFailed(
                    "Huffman code length exceeds 15 bits".into(),
                ));
            }
            if l != 0 {
                counts[l] += 1;
            }
        }

        let total: usize = counts[1..].iter().map(|&c| usize::from(c)).sum();
        if total == 0 {
            if allow_empty {
                return Ok(Self {
                    counts,
                    symbols: Vec::new(),
                    fast: [0u16; HUFF_FAST_SIZE],
                });
            }
            return Err(UpdaterError::InstallFailed(
                "empty Huffman code table in deflate stream".into(),
            ));
        }

        let mut left = 1i32;
        for &c in &counts[1..] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(UpdaterError::InstallFailed(
                    "oversubscribed Huffman tree in deflate stream".into(),
                ));
            }
        }

        let mut offsets = [0usize; HUFF_MAX_BITS + 1];
        let mut first_code = [0u32; HUFF_MAX_BITS + 1];
        let mut code = 0u32;
        let mut off = 0usize;
        for bits in 1..=HUFF_MAX_BITS {
            offsets[bits] = off;
            first_code[bits] = code;
            off += usize::from(counts[bits]);
            code = (code + u32::from(counts[bits])) << 1;
        }

        let mut symbols = vec![0u16; off];
        let mut next_off = offsets;
        let mut next_code = first_code;
        let mut fast = [0u16; HUFF_FAST_SIZE];

        for (sym, &len_u8) in lengths.iter().enumerate() {
            let len = usize::from(len_u8);
            if len == 0 {
                continue;
            }
            symbols[next_off[len]] = sym as u16;
            next_off[len] += 1;

            let c = next_code[len];
            next_code[len] += 1;
            if len <= HUFF_FAST_BITS as usize {
                let rev = reverse_low_bits(c, len as u32) as usize;
                let step = 1usize << len;
                let entry = ((len as u16) << 10) | (sym as u16);
                let mut idx = rev;
                while idx < HUFF_FAST_SIZE {
                    fast[idx] = entry;
                    idx += step;
                }
            }
        }

        Ok(Self {
            counts,
            symbols,
            fast,
        })
    }

    #[inline]
    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, UpdaterError> {
        if reader.bit_count < HUFF_FAST_BITS {
            reader.fill();
        }
        let entry = self.fast[(reader.bit_buf & HUFF_FAST_MASK) as usize];
        let fast_len = u32::from(entry >> 10);
        if fast_len != 0 && fast_len <= reader.bit_count {
            reader.bit_buf >>= fast_len;
            reader.bit_count -= fast_len;
            return Ok(entry & 0x03FF);
        }

        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0usize;
        for len in 1..=HUFF_MAX_BITS {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(UpdaterError::InstallFailed(
            "invalid Huffman code in deflate stream".into(),
        ))
    }
}

const LEN_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODELEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn build_fixed_trees() -> Result<(HuffmanTree, HuffmanTree), UpdaterError> {
    let mut litlen = [0u8; 288];
    litlen[0..=143].fill(8);
    litlen[144..=255].fill(9);
    litlen[256..=279].fill(7);
    litlen[280..=287].fill(8);
    let dist = [5u8; 32];
    Ok((
        HuffmanTree::build(&litlen, false)?,
        HuffmanTree::build(&dist, false)?,
    ))
}

fn read_dynamic_trees(
    reader: &mut BitReader<'_>,
) -> Result<(HuffmanTree, HuffmanTree), UpdaterError> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 32 {
        return Err(UpdaterError::InstallFailed(
            "invalid dynamic Huffman header counts in deflate stream".into(),
        ));
    }

    let mut cl_lengths = [0u8; 19];
    for &idx in CODELEN_ORDER.iter().take(hclen) {
        cl_lengths[idx] = reader.read_bits(3)? as u8;
    }
    let cl_tree = HuffmanTree::build(&cl_lengths, false)?;

    let total_codes = hlit + hdist;
    let mut lengths = Vec::with_capacity(total_codes);
    while lengths.len() < total_codes {
        let sym = cl_tree.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let Some(&prev) = lengths.last() else {
                    return Err(UpdaterError::InstallFailed(
                        "dynamic Huffman repeat symbol 16 with no prior length".into(),
                    ));
                };
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total_codes {
                    return Err(UpdaterError::InstallFailed(
                        "dynamic Huffman code-length table overflow".into(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total_codes {
                    return Err(UpdaterError::InstallFailed(
                        "dynamic Huffman zero-run overflow".into(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total_codes {
                    return Err(UpdaterError::InstallFailed(
                        "dynamic Huffman long zero-run overflow".into(),
                    ));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => {
                return Err(UpdaterError::InstallFailed(
                    "invalid code-length symbol in deflate stream".into(),
                ));
            }
        }
    }

    if lengths[256] == 0 {
        return Err(UpdaterError::InstallFailed(
            "dynamic Huffman table missing end-of-block symbol 256".into(),
        ));
    }

    let litlen_tree = HuffmanTree::build(&lengths[..hlit], false)?;
    let dist_tree = HuffmanTree::build(&lengths[hlit..total_codes], true)?;
    Ok((litlen_tree, dist_tree))
}

fn inflate_huffman_block(
    reader: &mut BitReader<'_>,
    litlen: &HuffmanTree,
    dist: &HuffmanTree,
    out: &mut Vec<u8>,
    member_start: usize,
    max_total_bytes: usize,
) -> Result<(), UpdaterError> {
    loop {
        let sym = litlen.decode(reader)?;
        match sym {
            0..=255 => {
                if out.len() >= max_total_bytes {
                    return Err(UpdaterError::InstallFailed(format!(
                        "decompressed archive exceeds {max_total_bytes} byte safety limit"
                    )));
                }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            257..=285 => {
                let len_idx = usize::from(sym - 257);
                let length = LEN_BASE[len_idx] + reader.read_bits(LEN_EXTRA[len_idx])? as usize;
                let dist_sym = dist.decode(reader)?;
                if dist_sym > 29 {
                    return Err(UpdaterError::InstallFailed(
                        "invalid LZ77 distance symbol in deflate stream".into(),
                    ));
                }
                let dist_idx = usize::from(dist_sym);
                let distance =
                    DIST_BASE[dist_idx] + reader.read_bits(DIST_EXTRA[dist_idx])? as usize;
                let member_len = out.len() - member_start;
                if distance == 0 || distance > member_len {
                    return Err(UpdaterError::InstallFailed(
                        "LZ77 back-reference exceeds decoded output window".into(),
                    ));
                }
                if out.len().saturating_add(length) > max_total_bytes {
                    return Err(UpdaterError::InstallFailed(format!(
                        "decompressed archive exceeds {max_total_bytes} byte safety limit"
                    )));
                }
                let src_start = out.len() - distance;
                if distance >= length {
                    out.extend_from_within(src_start..src_start + length);
                } else {
                    out.reserve(length);
                    for i in 0..length {
                        let b = out[src_start + i];
                        out.push(b);
                    }
                }
            }
            _ => {
                return Err(UpdaterError::InstallFailed(
                    "invalid literal/length symbol in deflate stream".into(),
                ));
            }
        }
    }
}

fn inflate_deflate_member(
    input: &[u8],
    out: &mut Vec<u8>,
    max_total_bytes: usize,
) -> Result<usize, UpdaterError> {
    let mut reader = BitReader::new(input);
    let member_start = out.len();
    let mut fixed_trees: Option<(HuffmanTree, HuffmanTree)> = None;

    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                reader.align_and_rewind();
                let header = reader.read_aligned_slice(4)?;
                let len = u16::from_le_bytes([header[0], header[1]]);
                let nlen = u16::from_le_bytes([header[2], header[3]]);
                if len != !nlen {
                    return Err(UpdaterError::InstallFailed(
                        "corrupt deflate stored block length complement".into(),
                    ));
                }
                let block_len = usize::from(len);
                if out.len().saturating_add(block_len) > max_total_bytes {
                    return Err(UpdaterError::InstallFailed(format!(
                        "decompressed archive exceeds {max_total_bytes} byte safety limit"
                    )));
                }
                let raw = reader.read_aligned_slice(block_len)?;
                out.extend_from_slice(raw);
            }
            1 => {
                let (ref litlen, ref dist) = match fixed_trees {
                    Some(ref trees) => trees,
                    None => fixed_trees.insert(build_fixed_trees()?),
                };
                inflate_huffman_block(
                    &mut reader,
                    litlen,
                    dist,
                    out,
                    member_start,
                    max_total_bytes,
                )?;
            }
            2 => {
                let (litlen, dist) = read_dynamic_trees(&mut reader)?;
                inflate_huffman_block(
                    &mut reader,
                    &litlen,
                    &dist,
                    out,
                    member_start,
                    max_total_bytes,
                )?;
            }
            _ => {
                return Err(UpdaterError::InstallFailed(
                    "reserved deflate block type 3 encountered".into(),
                ));
            }
        }
        if bfinal != 0 {
            break;
        }
    }

    Ok(reader.align_and_rewind())
}

/// Pure-Rust RFC 1952 gzip decompressor enforcing CRC32, ISIZE, and an output byte cap.
fn decompress_gzip(input: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, UpdaterError> {
    if input.len() < 18 {
        return Err(UpdaterError::InstallFailed(
            "gzip stream shorter than minimum 18-byte RFC 1952 frame".into(),
        ));
    }

    let mut out = Vec::new();
    let mut offset = 0usize;

    while offset < input.len() {
        if input.len() - offset < 18 {
            return Err(UpdaterError::InstallFailed(
                "truncated gzip member or unexpected trailing bytes".into(),
            ));
        }
        let member_start = offset;
        if input[offset] != 0x1f || input[offset + 1] != 0x8b {
            return Err(UpdaterError::InstallFailed(
                "invalid gzip magic header".into(),
            ));
        }
        if input[offset + 2] != 8 {
            return Err(UpdaterError::InstallFailed(format!(
                "unsupported gzip compression method {}",
                input[offset + 2]
            )));
        }
        let flg = input[offset + 3];
        if (flg & 0xE0) != 0 {
            return Err(UpdaterError::InstallFailed(
                "unsupported reserved gzip header flags".into(),
            ));
        }
        offset += 10;

        // FEXTRA
        if (flg & 0x04) != 0 {
            if offset + 2 > input.len() {
                return Err(UpdaterError::InstallFailed(
                    "truncated gzip FEXTRA length".into(),
                ));
            }
            let xlen = usize::from(u16::from_le_bytes([input[offset], input[offset + 1]]));
            offset += 2;
            if offset.checked_add(xlen).is_none_or(|end| end > input.len()) {
                return Err(UpdaterError::InstallFailed(
                    "truncated gzip FEXTRA payload".into(),
                ));
            }
            offset += xlen;
        }

        // FNAME (NUL-terminated)
        if (flg & 0x08) != 0 {
            let nul = input[offset..]
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| {
                    UpdaterError::InstallFailed("unterminated gzip FNAME field".into())
                })?;
            offset += nul + 1;
        }

        // FCOMMENT (NUL-terminated)
        if (flg & 0x10) != 0 {
            let nul = input[offset..]
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| {
                    UpdaterError::InstallFailed("unterminated gzip FCOMMENT field".into())
                })?;
            offset += nul + 1;
        }

        // FHCRC
        if (flg & 0x02) != 0 {
            if offset + 2 > input.len() {
                return Err(UpdaterError::InstallFailed(
                    "truncated gzip FHCRC field".into(),
                ));
            }
            let expected_hcrc = (crc32(&input[member_start..offset]) & 0xFFFF) as u16;
            let actual_hcrc = u16::from_le_bytes([input[offset], input[offset + 1]]);
            if actual_hcrc != expected_hcrc {
                return Err(UpdaterError::InstallFailed(
                    "gzip header CRC16 mismatch".into(),
                ));
            }
            offset += 2;
        }

        let member_out_start = out.len();
        let consumed = inflate_deflate_member(&input[offset..], &mut out, max_output_bytes)?;
        offset += consumed;

        if offset + 8 > input.len() {
            return Err(UpdaterError::InstallFailed(
                "truncated gzip CRC32/ISIZE trailer".into(),
            ));
        }
        let expected_crc = u32::from_le_bytes([
            input[offset],
            input[offset + 1],
            input[offset + 2],
            input[offset + 3],
        ]);
        let expected_isize = u32::from_le_bytes([
            input[offset + 4],
            input[offset + 5],
            input[offset + 6],
            input[offset + 7],
        ]);
        offset += 8;

        let member_bytes = &out[member_out_start..];
        let actual_crc = crc32(member_bytes);
        if actual_crc != expected_crc {
            return Err(UpdaterError::InstallFailed(format!(
                "gzip CRC32 mismatch (expected {expected_crc:#010x}, computed {actual_crc:#010x})"
            )));
        }
        let actual_isize = member_bytes.len() as u32;
        if actual_isize != expected_isize {
            return Err(UpdaterError::InstallFailed(format!(
                "gzip ISIZE mismatch (expected {expected_isize}, actual {actual_isize})"
            )));
        }
    }

    Ok(out)
}

fn parse_tar_cstr(field: &[u8]) -> Result<String, UpdaterError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end])
        .map(str::to_owned)
        .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 string in tar header".into()))
}

fn parse_tar_octal(field: &[u8]) -> Result<u64, UpdaterError> {
    let trimmed_bytes = field
        .iter()
        .copied()
        .skip_while(|&b| b == b' ' || b == 0)
        .take_while(|&b| b != 0 && b != b' ')
        .collect::<Vec<u8>>();
    if trimmed_bytes.is_empty() {
        return Ok(0);
    }
    let mut val = 0u64;
    for b in trimmed_bytes {
        if !(b'0'..=b'7').contains(&b) {
            return Err(UpdaterError::InstallFailed(
                "invalid octal digit in tar header".into(),
            ));
        }
        val = val
            .checked_mul(8)
            .and_then(|v| v.checked_add(u64::from(b - b'0')))
            .ok_or_else(|| {
                UpdaterError::InstallFailed("octal field overflow in tar header".into())
            })?;
    }
    Ok(val)
}

fn parse_tar_size(field: &[u8]) -> Result<u64, UpdaterError> {
    if field.len() == 12 && (field[0] & 0x80) != 0 {
        if (field[0] & 0x7F) != 0 || field[1..4] != [0, 0, 0] {
            return Err(UpdaterError::InstallFailed(
                "tar base-256 size exceeds u64 range".into(),
            ));
        }
        return Ok(u64::from_be_bytes(field[4..12].try_into().unwrap()));
    }
    parse_tar_octal(field)
}

fn verify_tar_checksum(block: &[u8; 512]) -> Result<(), UpdaterError> {
    let expected = parse_tar_octal(&block[148..156])?;
    let mut unsigned_sum = 0u64;
    let mut signed_sum = 0i64;
    for (idx, &b) in block.iter().enumerate() {
        let byte = if (148..156).contains(&idx) { b' ' } else { b };
        unsigned_sum += u64::from(byte);
        signed_sum += i64::from(byte as i8);
    }
    if expected == unsigned_sum || (signed_sum >= 0 && expected == signed_sum as u64) {
        Ok(())
    } else {
        Err(UpdaterError::InstallFailed(
            "tar header checksum mismatch".into(),
        ))
    }
}

#[derive(Default)]
struct PaxOverrides {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
}

fn parse_pax_records(data: &[u8], out: &mut PaxOverrides) -> Result<(), UpdaterError> {
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest.iter().position(|&b| b == b' ').ok_or_else(|| {
            UpdaterError::InstallFailed("malformed PAX extended header record".into())
        })?;
        let len_str = std::str::from_utf8(&rest[..space])
            .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 PAX record length".into()))?;
        let rec_len: usize = len_str
            .parse()
            .map_err(|_| UpdaterError::InstallFailed("invalid PAX record length".into()))?;
        if rec_len <= space + 2 || rec_len > rest.len() || rest[rec_len - 1] != b'\n' {
            return Err(UpdaterError::InstallFailed(
                "truncated or improperly terminated PAX record".into(),
            ));
        }
        let body = &rest[space + 1..rec_len - 1];
        if let Some(eq) = body.iter().position(|&b| b == b'=') {
            let key = &body[..eq];
            let val = &body[eq + 1..];
            match key {
                b"path" => {
                    if val.contains(&0) {
                        return Err(UpdaterError::InstallFailed(
                            "PAX path contains NUL byte".into(),
                        ));
                    }
                    let s = std::str::from_utf8(val)
                        .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 PAX path".into()))?;
                    out.path = Some(s.to_string());
                }
                b"linkpath" => {
                    if val.contains(&0) {
                        return Err(UpdaterError::InstallFailed(
                            "PAX linkpath contains NUL byte".into(),
                        ));
                    }
                    let s = std::str::from_utf8(val).map_err(|_| {
                        UpdaterError::InstallFailed("non-UTF-8 PAX linkpath".into())
                    })?;
                    out.linkpath = Some(s.to_string());
                }
                b"size" => {
                    let s = std::str::from_utf8(val)
                        .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 PAX size".into()))?;
                    let sz = s
                        .parse::<u64>()
                        .map_err(|_| UpdaterError::InstallFailed("invalid PAX size".into()))?;
                    out.size = Some(sz);
                }
                _ => {}
            }
        }
        rest = &rest[rec_len..];
    }
    Ok(())
}

fn validate_relative_tar_path(raw: &str) -> Result<Vec<String>, UpdaterError> {
    if raw.contains('\0') {
        return Err(UpdaterError::InstallFailed(
            "tar path contains embedded NUL byte".into(),
        ));
    }
    if raw.contains('\\') {
        return Err(UpdaterError::InstallFailed(format!(
            "tar path contains disallowed backslash: {raw:?}"
        )));
    }
    if raw.starts_with('/') {
        return Err(UpdaterError::InstallFailed(format!(
            "tar archive contains absolute path: {raw:?}"
        )));
    }

    let mut comps = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                return Err(UpdaterError::InstallFailed(format!(
                    "tar archive contains path traversal component '..': {raw:?}"
                )));
            }
            normal => {
                if comps.is_empty()
                    && normal.len() >= 2
                    && normal.as_bytes()[0].is_ascii_alphabetic()
                    && normal.as_bytes()[1] == b':'
                {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar archive contains drive-prefixed path: {raw:?}"
                    )));
                }
                comps.push(normal.to_string());
            }
        }
    }
    Ok(comps)
}

fn validate_symlink_target(parent_depth: usize, raw_target: &str) -> Result<(), UpdaterError> {
    if raw_target.is_empty() {
        return Err(UpdaterError::InstallFailed(
            "tar symlink has empty target".into(),
        ));
    }
    if raw_target.contains('\0') {
        return Err(UpdaterError::InstallFailed(
            "tar symlink target contains NUL byte".into(),
        ));
    }
    if raw_target.contains('\\') {
        return Err(UpdaterError::InstallFailed(format!(
            "tar symlink target contains disallowed backslash: {raw_target:?}"
        )));
    }
    if raw_target.starts_with('/') {
        return Err(UpdaterError::InstallFailed(format!(
            "tar symlink target is absolute and escapes extraction root: {raw_target:?}"
        )));
    }

    let mut depth = parent_depth;
    let mut seen_normal = false;
    for seg in raw_target.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                // Reject `..` after any normal segment so multi-hop symlink chains can
                // never resolve a directory symlink and then climb above `dest_root`.
                if seen_normal || depth == 0 {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar symlink target escapes extraction root: {raw_target:?}"
                    )));
                }
                depth -= 1;
            }
            normal => {
                if !seen_normal
                    && normal.len() >= 2
                    && normal.as_bytes()[0].is_ascii_alphabetic()
                    && normal.as_bytes()[1] == b':'
                {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar symlink target contains drive prefix: {raw_target:?}"
                    )));
                }
                seen_normal = true;
            }
        }
    }
    Ok(())
}

fn ensure_safe_parent_dirs(
    dest_root: &Path,
    parent_comps: &[String],
) -> Result<PathBuf, UpdaterError> {
    let mut cur = dest_root.to_path_buf();
    for comp in parent_comps {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar entry attempts to traverse through symlink {}",
                        cur.display()
                    )));
                }
                if !meta.file_type().is_dir() {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar parent path {} exists and is not a directory",
                        cur.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let canon = std::fs::canonicalize(&cur)?;
    if !canon.starts_with(dest_root) {
        return Err(UpdaterError::InstallFailed(format!(
            "tar target parent {} escaped extraction root",
            cur.display()
        )));
    }
    Ok(cur)
}

fn extract_tar_gz_safe_with_cap(
    tar_gz_bytes: &[u8],
    dest_dir: &Path,
    max_bytes: usize,
) -> Result<(), UpdaterError> {
    let tar_bytes = decompress_gzip(tar_gz_bytes, max_bytes)?;
    std::fs::create_dir_all(dest_dir)?;
    let dest_root = std::fs::canonicalize(dest_dir)?;

    let mut offset = 0usize;
    let mut total_extracted: usize = 0;
    let mut global_pax = PaxOverrides::default();
    let mut next_pax = PaxOverrides::default();
    let mut gnu_long_name: Option<String> = None;
    let mut gnu_long_link: Option<String> = None;

    while offset < tar_bytes.len() {
        if tar_bytes.len() - offset < 512 {
            return Err(UpdaterError::InstallFailed(
                "truncated 512-byte tar header block".into(),
            ));
        }
        let header: &[u8; 512] = tar_bytes[offset..offset + 512].try_into().unwrap();
        offset += 512;

        if header.iter().all(|&b| b == 0) {
            // End-of-archive marker (one or two all-zero blocks).
            break;
        }

        verify_tar_checksum(header)?;

        let typeflag = header[156];
        let mode = parse_tar_octal(&header[100..108])?;
        let header_size = parse_tar_size(&header[124..136])?;
        let effective_size_u64 = match typeflag {
            b'x' | b'g' | b'L' | b'K' => header_size,
            _ => next_pax.size.or(global_pax.size).unwrap_or(header_size),
        };
        let entry_size = usize::try_from(effective_size_u64).map_err(|_| {
            UpdaterError::InstallFailed("tar entry size exceeds platform usize".into())
        })?;
        let padded_size = entry_size
            .checked_add(511)
            .map(|n| n & !511)
            .ok_or_else(|| UpdaterError::InstallFailed("tar entry padded size overflow".into()))?;
        let data_end = offset
            .checked_add(entry_size)
            .ok_or_else(|| UpdaterError::InstallFailed("tar entry offset overflow".into()))?;
        let next_offset = offset
            .checked_add(padded_size)
            .ok_or_else(|| UpdaterError::InstallFailed("tar padded offset overflow".into()))?;
        if next_offset > tar_bytes.len() {
            return Err(UpdaterError::InstallFailed(
                "truncated tar entry payload".into(),
            ));
        }
        let entry_data = &tar_bytes[offset..data_end];
        offset = next_offset;

        match typeflag {
            b'x' => {
                if entry_size > MAX_TAR_METADATA_BYTES {
                    return Err(UpdaterError::InstallFailed(
                        "PAX extended header exceeds safety cap".into(),
                    ));
                }
                parse_pax_records(entry_data, &mut next_pax)?;
                continue;
            }
            b'g' => {
                if entry_size > MAX_TAR_METADATA_BYTES {
                    return Err(UpdaterError::InstallFailed(
                        "PAX global header exceeds safety cap".into(),
                    ));
                }
                parse_pax_records(entry_data, &mut global_pax)?;
                continue;
            }
            b'L' => {
                if entry_size > MAX_TAR_METADATA_BYTES {
                    return Err(UpdaterError::InstallFailed(
                        "GNU LongName entry exceeds safety cap".into(),
                    ));
                }
                let stripped = entry_data.strip_suffix(&[0]).unwrap_or(entry_data);
                if stripped.contains(&0) {
                    return Err(UpdaterError::InstallFailed(
                        "GNU LongName contains embedded NUL byte".into(),
                    ));
                }
                let name = std::str::from_utf8(stripped)
                    .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 GNU LongName".into()))?;
                gnu_long_name = Some(name.to_string());
                continue;
            }
            b'K' => {
                if entry_size > MAX_TAR_METADATA_BYTES {
                    return Err(UpdaterError::InstallFailed(
                        "GNU LongLink entry exceeds safety cap".into(),
                    ));
                }
                let stripped = entry_data.strip_suffix(&[0]).unwrap_or(entry_data);
                if stripped.contains(&0) {
                    return Err(UpdaterError::InstallFailed(
                        "GNU LongLink contains embedded NUL byte".into(),
                    ));
                }
                let link = std::str::from_utf8(stripped)
                    .map_err(|_| UpdaterError::InstallFailed("non-UTF-8 GNU LongLink".into()))?;
                gnu_long_link = Some(link.to_string());
                continue;
            }
            _ => {}
        }

        let pax = std::mem::take(&mut next_pax);
        let long_name = gnu_long_name.take();
        let long_link = gnu_long_link.take();

        let raw_path = if let Some(p) = pax.path.or(long_name).or_else(|| global_pax.path.clone()) {
            p
        } else {
            let name = parse_tar_cstr(&header[0..100])?;
            let is_ustar = &header[257..262] == b"ustar";
            let prefix = if is_ustar {
                parse_tar_cstr(&header[345..500])?
            } else {
                String::new()
            };
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        };

        let raw_linkname = pax
            .linkpath
            .or(long_link)
            .or_else(|| global_pax.linkpath.clone())
            .unwrap_or(parse_tar_cstr(&header[157..257])?);

        let comps = validate_relative_tar_path(&raw_path)?;

        match typeflag {
            b'3' | b'4' | b'6' => {
                return Err(UpdaterError::InstallFailed(format!(
                    "tar archive contains disallowed device or FIFO node ({raw_path:?})"
                )));
            }
            b'5' => {
                if comps.is_empty() {
                    continue;
                }
                let dir_path = ensure_safe_parent_dirs(&dest_root, &comps)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let perm_bits = ((mode & 0o777) as u32) | 0o700;
                    std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(perm_bits))?;
                }
                #[cfg(not(unix))]
                let _ = (&dir_path, mode);
            }
            b'0' | b'\0' | b'7' => {
                if comps.is_empty() {
                    return Err(UpdaterError::InstallFailed(
                        "tar regular file entry has empty path".into(),
                    ));
                }
                total_extracted = total_extracted.checked_add(entry_size).ok_or_else(|| {
                    UpdaterError::InstallFailed("tar extracted byte counter overflow".into())
                })?;
                if total_extracted > max_bytes {
                    return Err(UpdaterError::InstallFailed(format!(
                        "extracted tar archive exceeds {max_bytes} byte safety limit"
                    )));
                }
                let parent_dir = ensure_safe_parent_dirs(&dest_root, &comps[..comps.len() - 1])?;
                let target_path = parent_dir.join(comps.last().unwrap());
                if let Ok(existing) = std::fs::symlink_metadata(&target_path) {
                    if existing.file_type().is_symlink() || existing.file_type().is_dir() {
                        return Err(UpdaterError::InstallFailed(format!(
                            "refusing to overwrite symlink or directory at {}",
                            target_path.display()
                        )));
                    }
                }

                let mut opts = OpenOptions::new();
                opts.create(true).write(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                let mut file = opts.open(&target_path)?;
                file.write_all(entry_data)?;
                drop(file);

                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let perm_bits = (mode & 0o777) as u32;
                    if perm_bits != 0 {
                        std::fs::set_permissions(
                            &target_path,
                            std::fs::Permissions::from_mode(perm_bits),
                        )?;
                    }
                }
            }
            b'2' => {
                if comps.is_empty() {
                    return Err(UpdaterError::InstallFailed(
                        "tar symlink entry has empty path".into(),
                    ));
                }
                let parent_comps = &comps[..comps.len() - 1];
                validate_symlink_target(parent_comps.len(), &raw_linkname)?;
                let parent_dir = ensure_safe_parent_dirs(&dest_root, parent_comps)?;
                let target_path = parent_dir.join(comps.last().unwrap());
                if let Ok(existing) = std::fs::symlink_metadata(&target_path) {
                    if existing.file_type().is_dir() {
                        return Err(UpdaterError::InstallFailed(format!(
                            "refusing to replace directory with symlink at {}",
                            target_path.display()
                        )));
                    }
                    std::fs::remove_file(&target_path)?;
                }
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&raw_linkname, &target_path)?;
                }
                #[cfg(not(unix))]
                {
                    let _ = &target_path;
                    return Err(UpdaterError::InstallFailed(
                        "tar symlinks are unsupported on this platform".into(),
                    ));
                }
            }
            b'1' => {
                if comps.is_empty() {
                    return Err(UpdaterError::InstallFailed(
                        "tar hardlink entry has empty path".into(),
                    ));
                }
                let link_comps = validate_relative_tar_path(&raw_linkname)?;
                if link_comps.is_empty() {
                    return Err(UpdaterError::InstallFailed(
                        "tar hardlink target is empty".into(),
                    ));
                }
                let mut src_cur = dest_root.clone();
                for comp in &link_comps {
                    src_cur.push(comp);
                    let meta = std::fs::symlink_metadata(&src_cur).map_err(|e| {
                        UpdaterError::InstallFailed(format!(
                            "tar hardlink target {raw_linkname:?} invalid: {e}"
                        ))
                    })?;
                    if meta.file_type().is_symlink() {
                        return Err(UpdaterError::InstallFailed(format!(
                            "tar hardlink target traverses or points to symlink: {raw_linkname:?}"
                        )));
                    }
                }
                let canon_src = std::fs::canonicalize(&src_cur)?;
                if !canon_src.starts_with(&dest_root) || !canon_src.is_file() {
                    return Err(UpdaterError::InstallFailed(format!(
                        "tar hardlink target escapes extraction root or is not a file: {raw_linkname:?}"
                    )));
                }

                let parent_dir = ensure_safe_parent_dirs(&dest_root, &comps[..comps.len() - 1])?;
                let target_path = parent_dir.join(comps.last().unwrap());
                if let Ok(existing) = std::fs::symlink_metadata(&target_path) {
                    if existing.file_type().is_symlink() || existing.file_type().is_dir() {
                        return Err(UpdaterError::InstallFailed(format!(
                            "refusing to overwrite symlink or directory with hardlink at {}",
                            target_path.display()
                        )));
                    }
                    std::fs::remove_file(&target_path)?;
                }
                std::fs::hard_link(&canon_src, &target_path)?;
            }
            other => {
                return Err(UpdaterError::InstallFailed(format!(
                    "unsupported tar entry typeflag 0x{other:02x} for {raw_path:?}"
                )));
            }
        }
    }

    Ok(())
}

/// Safely extract a gzip-compressed POSIX ustar/GNU/PAX tar archive into `dest_dir`
/// using pure-Rust RFC 1952 gzip + RFC 1951 inflate without spawning external processes.
///
/// Rejects absolute paths, `..` traversal, embedded NULs, device/FIFO nodes,
/// symlink/hardlink escapes outside `dest_dir`, corrupted gzip CRC32/ISIZE, and
/// payloads exceeding [`MAX_UPDATE_DOWNLOAD_BYTES`].
pub fn extract_tar_gz_safe(tar_gz_bytes: &[u8], dest_dir: &Path) -> Result<(), UpdaterError> {
    extract_tar_gz_safe_with_cap(tar_gz_bytes, dest_dir, MAX_UPDATE_DOWNLOAD_BYTES)
}

fn url_path_lowercase(raw_url: &str) -> String {
    crate::url::Url::parse(raw_url)
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|_| {
            raw_url
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        })
}

fn is_unsupported_linux_package_url(raw_url: &str) -> bool {
    let path = url_path_lowercase(raw_url);
    path.ends_with(".deb") || path.ends_with(".rpm")
}

#[cfg(target_os = "linux")]
fn validate_linux_appimage_download_url(download_url: &str) -> Result<(), UpdaterError> {
    if is_unsupported_linux_package_url(download_url) {
        return Err(UpdaterError::InstallFailed(format!(
            "Linux AppImage self-update rejects .deb/.rpm package artifact URL: {download_url}"
        )));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
const ELF_MAGIC: [u8; 4] = *b"\x7fELF";

#[cfg(target_os = "linux")]
fn file_has_elf_magic(path: &Path) -> Result<bool, UpdaterError> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut magic = [0u8; 4];
    let n = f.read(&mut magic)?;
    Ok(n == 4 && magic == ELF_MAGIC)
}

#[cfg(target_os = "linux")]
fn find_extracted_linux_appimage(staging_dir: &Path) -> Result<PathBuf, UpdaterError> {
    let mut appimage_named: Vec<PathBuf> = Vec::new();
    let mut elf_candidates: Vec<PathBuf> = Vec::new();

    for entry in std::fs::read_dir(staging_dir)? {
        let entry = entry?;
        // Use lstat (`DirEntry::file_type`) so symlinks cannot spoof a regular binary.
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let file_name_lower = entry
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase();
        if file_name_lower.ends_with(".deb") || file_name_lower.ends_with(".rpm") {
            return Err(UpdaterError::InstallFailed(format!(
                "AppImage archive contains unsupported Linux package file {:?}",
                entry.file_name()
            )));
        }
        if file_name_lower.ends_with(".appimage") {
            appimage_named.push(path);
        } else if file_has_elf_magic(&path)? {
            elf_candidates.push(path);
        }
    }

    if !appimage_named.is_empty() {
        if appimage_named.len() > 1 {
            return Err(UpdaterError::InstallFailed(format!(
                "expected exactly one .AppImage binary in .tar.gz payload, found {}",
                appimage_named.len()
            )));
        }
        let candidate = appimage_named.pop().unwrap();
        if !file_has_elf_magic(&candidate)? {
            return Err(UpdaterError::InstallFailed(format!(
                "extracted AppImage {} does not have valid ELF magic header",
                candidate.display()
            )));
        }
        return Ok(candidate);
    }

    match elf_candidates.len() {
        0 => Err(UpdaterError::InstallFailed(
            "no ELF AppImage executable found inside .tar.gz payload".into(),
        )),
        1 => Ok(elf_candidates.pop().unwrap()),
        count => Err(UpdaterError::InstallFailed(format!(
            "expected exactly one ELF executable in .tar.gz payload, found {count}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn install_linux_appimage_at<FBeforeExit>(
    appimage_path: &Path,
    download_url: &str,
    bytes: &[u8],
    on_before_exit: FBeforeExit,
) -> Result<(), UpdaterError>
where
    FBeforeExit: FnOnce(),
{
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    validate_linux_appimage_download_url(download_url)?;
    if bytes.is_empty() {
        return Err(UpdaterError::InstallFailed(
            "empty AppImage update payload".into(),
        ));
    }

    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    if !is_gzip && !bytes.starts_with(&ELF_MAGIC) {
        return Err(UpdaterError::InstallFailed(
            "raw Linux AppImage update payload does not have valid ELF magic header".into(),
        ));
    }

    let parent = appimage_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = appimage_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("appimage");
    let tmp_path = parent.join(format!(
        "{base_name}.update.{}.{}.tmp",
        std::process::id(),
        random_hex_nonce()?
    ));

    let write_res = (|| -> Result<(), UpdaterError> {
        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)?;

        if is_gzip {
            let staging_dir = parent.join(format!(
                ".automater-appimage-stage-{}-{}",
                std::process::id(),
                random_hex_nonce()?
            ));
            std::fs::create_dir_all(&staging_dir)?;
            let extract_res = (|| -> Result<(), UpdaterError> {
                extract_tar_gz_safe(bytes, &staging_dir)?;
                let extracted = find_extracted_linux_appimage(&staging_dir)?;
                let mut src = std::fs::File::open(&extracted)?;
                std::io::copy(&mut src, &mut tmp_file)?;
                Ok(())
            })();
            let _ = std::fs::remove_dir_all(&staging_dir);
            extract_res?;
        } else {
            tmp_file.write_all(bytes)?;
        }

        // Apply 0o755 directly on the open descriptor (`fchmod`), immune to umask and path races.
        tmp_file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        tmp_file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    on_before_exit();
    if let Err(err) = std::fs::rename(&tmp_path, appimage_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(UpdaterError::Io(err.to_string()));
    }
    Ok(())
}

fn is_unsafe_relaunch_token(s: &str) -> bool {
    if s.contains("://") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    for marker in ["handoff=", "code=", "token=", "state="] {
        if lower.contains(marker) {
            return true;
        }
    }
    false
}

fn is_sensitive_relaunch_flag_name(flag_without_dashes: &str) -> bool {
    matches!(
        flag_without_dashes.to_ascii_lowercase().as_str(),
        "handoff"
            | "code"
            | "token"
            | "state"
            | "auth-token"
            | "auth_token"
            | "access-token"
            | "access_token"
            | "refresh-token"
            | "refresh_token"
            | "id-token"
            | "id_token"
            | "session-token"
            | "session_token"
            | "url"
            | "uri"
            | "open"
            | "open-url"
            | "open_url"
            | "deep-link"
            | "deep_link"
            | "deeplink"
            | "auth-url"
            | "auth_url"
            | "callback"
            | "callback-url"
            | "callback_url"
    )
}

fn is_known_boolean_relaunch_flag(flag_without_dashes: &str) -> bool {
    matches!(
        flag_without_dashes.to_ascii_lowercase().as_str(),
        "start-hidden"
            | "minimized"
            | "background"
            | "hidden"
            | "autostart"
            | "silent"
            | "quiet"
            | "headless"
            | "no-window"
            | "tray"
            | "no-tray"
            | "start-in-tray"
            | "detached"
            | "debug"
            | "verbose"
            | "trace"
    )
}

/// Filter original process CLI arguments before relaunching after an update.
///
/// Strips one-shot activation/authentication URLs (`*://*`), arguments carrying
/// sensitive parameters (`handoff=`, `code=`, `token=`, `state=`), sensitive auth/open
/// flags, and positional non-flag file paths that could replay one-shot open actions,
/// while preserving safe persistent flags (`--start-hidden`, `--minimized`,
/// `--background`, `--hidden`, `--autostart`, `--silent`, `--profile`, `--shell`, etc.)
/// and their non-URL flag values.
pub fn filter_relaunch_args(args: &[OsString]) -> Vec<OsString> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let s = arg.to_string_lossy();
        if s == "--" {
            // Everything after `--` is positional (non-flag) and stripped.
            break;
        }
        if !s.starts_with('-') || s == "-" {
            // Positional argument (file path, activation URL, etc.): strip.
            i += 1;
            continue;
        }

        let stripped = s.trim_start_matches('-');
        if stripped.is_empty() {
            i += 1;
            continue;
        }

        if let Some((key, _val)) = stripped.split_once('=') {
            if !is_sensitive_relaunch_flag_name(key) && !is_unsafe_relaunch_token(&s) {
                out.push(arg.clone());
            }
            i += 1;
            continue;
        }

        if is_sensitive_relaunch_flag_name(stripped) || is_unsafe_relaunch_token(&s) {
            // Skip this sensitive flag and any non-flag value paired with it.
            i += 1;
            if i < args.len() && !args[i].to_string_lossy().starts_with('-') {
                i += 1;
            }
            continue;
        }

        if is_known_boolean_relaunch_flag(stripped) {
            out.push(arg.clone());
            i += 1;
            continue;
        }

        // Value-capable flag (e.g., `--profile work`, `--shell zsh`): keep the flag
        // and, if immediately followed by a safe non-flag value, keep its value too.
        out.push(arg.clone());
        i += 1;
        if i < args.len() {
            let next_s = args[i].to_string_lossy();
            if !next_s.starts_with('-') {
                if !is_unsafe_relaunch_token(&next_s) {
                    out.push(args[i].clone());
                }
                i += 1;
            }
        }
    }
    out
}

#[cfg(any(windows, test))]
const OLE2_MSI_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

#[cfg(any(windows, test))]
fn is_msi_payload(bytes: &[u8], download_url: &str) -> bool {
    if bytes.starts_with(&OLE2_MSI_MAGIC) {
        return true;
    }
    if bytes.starts_with(b"MZ") {
        return false;
    }
    url_path_lowercase(download_url).ends_with(".msi")
}

#[cfg(any(windows, test))]
fn resolve_msiexec_path(system_root: Option<&OsStr>) -> PathBuf {
    match system_root.filter(|root| !root.is_empty()) {
        Some(root) => {
            let mut path = OsString::from(root);
            let root_str = root.to_string_lossy();
            if !root_str.ends_with('\\') && !root_str.ends_with('/') {
                path.push("\\");
            }
            path.push("System32\\msiexec.exe");
            PathBuf::from(path)
        }
        None => PathBuf::from(r"C:\Windows\System32\msiexec.exe"),
    }
}

#[cfg(any(windows, test))]
fn quote_msvcrt_arg_always(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut backslashes: usize = 0;
    for ch in s.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            // Double preceding backslashes + 1 backslash to escape the quote.
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    // Double trailing backslashes before the closing quote.
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(any(windows, test))]
fn escape_nsis_arg(arg: &OsStr) -> String {
    let arg = arg.to_string_lossy();
    // Quote empty args or args with whitespace, `/`, or quote characters so NSIS
    // `GetOptions` does not misinterpret a forwarded argument as an NSIS flag/quote.
    let quote = arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '`'));
    if quote {
        quote_msvcrt_arg_always(&arg)
    } else {
        arg.into_owned()
    }
}

/// Format the value passed after `/ARGS ` for NSIS `FileFunc.nsh`'s `${GetOptions}`.
///
/// `${GetOptions}` strips ONE outer matching pair of `"`, `'`, or `` ` `` when the
/// entire value begins AND ends with that quote character (which mangles both a single
/// quoted arg `"a b"` and two quoted args `"a 1" "a 2"`), and its scanner does not
/// understand `\"` escapes before `/`. Wrapping the formatted payload in an outer
/// `'...'` (or `` `...` `` if `'` is present, or leading `\t` if both are present)
/// makes `${GetOptions}` return the exact inner Windows command-line intact.
#[cfg(any(windows, test))]
fn format_nsis_args_payload(args: &[OsString]) -> String {
    let payload = args
        .iter()
        .map(|arg| escape_nsis_arg(arg.as_os_str()))
        .collect::<Vec<_>>()
        .join(" ");

    let starts_and_ends_with_same_quote = matches!(
        (payload.chars().next(), payload.chars().last()),
        (Some(a), Some(b)) if a == b && matches!(a, '"' | '\'' | '`')
    );
    let needs_wrapper = starts_and_ends_with_same_quote
        || (payload.contains('\\') && payload.contains('"'))
        || payload.contains('\'')
        || payload.contains('`');

    if !needs_wrapper {
        return payload;
    }
    if !payload.contains('\'') {
        format!("'{payload}'")
    } else if !payload.contains('`') {
        format!("`{payload}`")
    } else {
        // NSIS `GetOptions` trims only ASCII `' '` (0x20), never `'\t'`, so a
        // leading `'\t'` prevents outer-quote stripping while Windows
        // `CommandLineToArgvW` skips leading `'\t'` whitespace cleanly.
        format!("\t{payload}")
    }
}

#[cfg(any(windows, test))]
fn escape_msi_property_arg(arg: &OsStr) -> String {
    let arg = arg.to_string_lossy();
    let needs_quotes =
        arg.is_empty() || arg.chars().any(char::is_whitespace) || arg.contains('"');
    if !needs_quotes {
        return arg.into_owned();
    }
    // Apply MSVCRT / `CommandLineToArgvW` backslash-before-quote & trailing-backslash
    // escaping FIRST, then double every `"` for msiexec's `PROP="..."` parser.
    let msvcrt = if arg.starts_with('-') {
        if let Some((a1, a2)) = arg.split_once('=') {
            if !a1.chars().any(char::is_whitespace) && !a1.contains('"') {
                format!("{a1}={}", quote_msvcrt_arg_always(a2))
            } else {
                quote_msvcrt_arg_always(&arg)
            }
        } else {
            quote_msvcrt_arg_always(&arg)
        }
    } else {
        quote_msvcrt_arg_always(&arg)
    };
    msvcrt.replace('"', "\"\"")
}

#[cfg(any(windows, test))]
fn build_windows_installer_launch(
    is_msi: bool,
    installer_path: &Path,
    windows_mode: WindowsInstallMode,
    restart_on_windows: bool,
    extra_args: &[OsString],
    system_root: Option<&OsStr>,
) -> (PathBuf, OsString) {
    let mut parts: Vec<OsString> = Vec::new();
    let target = if is_msi {
        parts.push(OsString::from("/i"));
        let mut quoted_path = OsString::from("\"");
        quoted_path.push(installer_path.as_os_str());
        quoted_path.push("\"");
        parts.push(quoted_path);
        match windows_mode {
            WindowsInstallMode::Passive => {
                parts.push(OsString::from("/passive"));
                parts.push(OsString::from("/promptrestart"));
            }
            WindowsInstallMode::BasicUi => {
                parts.push(OsString::from("/qb+"));
                parts.push(OsString::from("/promptrestart"));
            }
            // Microsoft Installer forbids combining `/quiet` with `/promptrestart`.
            WindowsInstallMode::Quiet => {
                parts.push(OsString::from("/quiet"));
                parts.push(OsString::from("/norestart"));
            }
        }
        if restart_on_windows {
            parts.push(OsString::from("AUTOLAUNCHAPP=True"));
            if !extra_args.is_empty() {
                let escaped = extra_args
                    .iter()
                    .map(|arg| escape_msi_property_arg(arg.as_os_str()))
                    .collect::<Vec<_>>()
                    .join(" ");
                parts.push(OsString::from(format!("LAUNCHAPPARGS=\"{escaped}\"")));
            }
        }
        resolve_msiexec_path(system_root)
    } else {
        match windows_mode {
            WindowsInstallMode::Passive => parts.push(OsString::from("/P")),
            WindowsInstallMode::Quiet => parts.push(OsString::from("/S")),
            WindowsInstallMode::BasicUi => {}
        }
        parts.push(OsString::from("/UPDATE"));
        if restart_on_windows {
            parts.push(OsString::from("/R"));
            if !extra_args.is_empty() {
                parts.push(OsString::from("/ARGS"));
                parts.push(OsString::from(format_nsis_args_payload(extra_args)));
            }
        }
        installer_path.to_path_buf()
    };

    let mut params = OsString::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            params.push(" ");
        }
        params.push(part);
    }
    (target, params)
}

#[cfg(windows)]
fn encode_wide_nul(s: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_app_bundle_location(app_bundle: &Path) -> Result<(), UpdaterError> {
    let mut comps = app_bundle.components();
    if matches!(
        (comps.next(), comps.next()),
        (
            Some(std::path::Component::RootDir),
            Some(std::path::Component::Normal(first))
        ) if first == "Volumes"
    ) {
        return Err(UpdaterError::InstallFailed(format!(
            "cannot self-update from read-only disk image volume ({}); move the application to /Applications first",
            app_bundle.display()
        )));
    }
    if app_bundle.components().any(|c| {
        matches!(c, std::path::Component::Normal(seg) if seg == "AppTranslocation")
    }) {
        return Err(UpdaterError::InstallFailed(format!(
            "cannot self-update from macOS App Translocation path ({}); move the application to /Applications first",
            app_bundle.display()
        )));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn find_extracted_macos_app(staging_dir: &Path) -> Result<PathBuf, UpdaterError> {
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(staging_dir)? {
        let entry = entry?;
        // Use `DirEntry::file_type()` (lstat) instead of `Path::is_dir()` so
        // symlinks pointing to directories cannot spoof a `.app` bundle.
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("app") {
            matches.push(path);
        }
    }
    match matches.len() {
        0 => Err(UpdaterError::InstallFailed(
            "no .app bundle directory found in tar.gz update archive".into(),
        )),
        1 => Ok(matches.pop().unwrap()),
        count => Err(UpdaterError::InstallFailed(format!(
            "expected exactly one top-level .app bundle in tar.gz update archive, found {count}"
        ))),
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_designated_requirement(output: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim();
        // Skip commented lines like `# designated => cdhash H"..."` (default ad-hoc).
        if let Some(rest) = line.strip_prefix("designated =>") {
            let req = rest.trim();
            if !req.is_empty() {
                return Some(req.to_string());
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_team_identifier(output: &str) -> Option<String> {
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("TeamIdentifier=") {
            let team = rest.trim();
            if !team.is_empty() && !team.eq_ignore_ascii_case("not set") {
                return Some(team.to_string());
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_team_identifiers(
    current_team: Option<&str>,
    new_team: Option<&str>,
) -> Result<(), UpdaterError> {
    if current_team != new_team {
        return Err(UpdaterError::InstallFailed(format!(
            "extracted .app bundle TeamIdentifier mismatch (expected {current_team:?}, got {new_team:?})"
        )));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn query_macos_team_identifier(codesign: &Path, app: &Path) -> Result<Option<String>, UpdaterError> {
    let output = Command::new(codesign)
        .args(["-dvv"])
        .arg(app)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            UpdaterError::InstallFailed(format!(
                "failed running /usr/bin/codesign -dvv on {}: {e}",
                app.display()
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(UpdaterError::InstallFailed(format!(
            "codesign -dvv failed for {}{}",
            app.display(),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        )));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_macos_team_identifier(&stderr).or_else(|| parse_macos_team_identifier(&stdout)))
}

#[cfg(target_os = "macos")]
fn verify_macos_codesign_if_current_signed(
    current_app: &Path,
    new_app: &Path,
) -> Result<(), UpdaterError> {
    let codesign = Path::new("/usr/bin/codesign");
    if !codesign.is_file() {
        return Ok(());
    }
    let current_status = Command::new(codesign)
        .args(["--verify", "--deep", "--strict"])
        .arg(current_app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if !matches!(current_status, Ok(status) if status.success()) {
        return Ok(());
    }

    let designated_req = Command::new(codesign)
        .args(["-d", "-r-"])
        .arg(current_app)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let stderr = String::from_utf8_lossy(&o.stderr);
            parse_macos_designated_requirement(&stdout)
                .or_else(|| parse_macos_designated_requirement(&stderr))
        });

    let current_team = query_macos_team_identifier(codesign, current_app)?;

    let mut verify_cmd = Command::new(codesign);
    verify_cmd.args(["--verify", "--deep", "--strict"]);
    if let Some(ref req) = designated_req {
        verify_cmd.args(["-R", req]);
    }
    let output = verify_cmd
        .arg(new_app)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            UpdaterError::InstallFailed(format!(
                "failed running /usr/bin/codesign on extracted .app bundle: {e}"
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(UpdaterError::InstallFailed(format!(
            "extracted .app bundle failed macOS codesign verification{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        )));
    }

    let new_team = query_macos_team_identifier(codesign, new_app)?;
    validate_macos_team_identifiers(current_team.as_deref(), new_team.as_deref())?;
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn install_macos_app_at<FVerify, FBeforeExit>(
    app_bundle: &Path,
    bytes: &[u8],
    verify_extracted: FVerify,
    on_before_exit: FBeforeExit,
) -> Result<(), UpdaterError>
where
    FVerify: FnOnce(&Path, &Path) -> Result<(), UpdaterError>,
    FBeforeExit: FnOnce(),
{
    validate_macos_app_bundle_location(app_bundle)?;
    let parent_dir = app_bundle.parent().ok_or_else(|| {
        UpdaterError::InstallFailed("cannot resolve parent directory of .app bundle".into())
    })?;

    let nonce = random_hex_nonce()?;
    let staging_dir = parent_dir.join(format!(
        ".automater-update-stage-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&staging_dir)?;

    let swap_res = (|| -> Result<(), UpdaterError> {
        extract_tar_gz_safe(bytes, &staging_dir)?;
        let new_app = find_extracted_macos_app(&staging_dir)?;
        verify_extracted(app_bundle, &new_app)?;

        let backup_app = parent_dir.join(format!(
            ".{}.bak-{}-{nonce}",
            app_bundle
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("app"),
            std::process::id()
        ));

        // Defer `on_before_exit` until extraction and all pre-flight checks succeed.
        on_before_exit();

        std::fs::rename(app_bundle, &backup_app).map_err(|e| {
            UpdaterError::InstallFailed(format!("failed staging existing .app backup: {e}"))
        })?;
        if let Err(err) = std::fs::rename(&new_app, app_bundle) {
            let _ = std::fs::rename(&backup_app, app_bundle);
            return Err(UpdaterError::InstallFailed(format!(
                "failed swapping new .app bundle into place: {err}"
            )));
        }
        let _ = std::fs::remove_dir_all(&backup_app);
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&staging_dir);
    swap_res
}

#[cfg(target_os = "linux")]
fn strip_appimage_relaunch_env(cmd: &mut Command) {
    for var in ["APPDIR", "ARGV0", "OWD", "APPIMAGE"] {
        cmd.env_remove(var);
    }
}

/// Install a verified update payload onto the current OS.
///
/// - **Windows**: writes the installer to `%TEMP%\automater-updater-<pid>-<rand>.exe`/`.msi`,
///   closes and syncs the file handle, launches the NSIS/MSI installer via `ShellExecuteW`
///   (supporting UAC elevation and setting `lpDirectory` to `%TEMP%`), and only once
///   `ShellExecuteW` succeeds (`rc > 32`), runs `on_before_exit()` and exits (`exit(0)`).
/// - **Linux**: atomically replaces the running `APPIMAGE` with `0o755` permissions without
///   exiting so the caller can invoke [`relaunch_current_process`].
/// - **macOS**: extracts the `.app.tar.gz` bundle next to the enclosing `.app` bundle,
///   verifies its code signature & designated requirement/Team ID when signed, and swaps
///   it into place without exiting.
pub fn install_update_bytes<FBeforeExit>(
    update: &CheckedUpdate,
    bytes: &[u8],
    windows_mode: WindowsInstallMode,
    restart_on_windows: bool,
    on_before_exit: FBeforeExit,
) -> Result<(), UpdaterError>
where
    FBeforeExit: FnOnce(),
{
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;

        let is_msi = is_msi_payload(bytes, &update.download_url);
        let ext = if is_msi { "msi" } else { "exe" };

        let temp_path = std::env::temp_dir().join(format!(
            "automater-updater-{}-{}.{ext}",
            std::process::id(),
            random_hex_nonce()?
        ));

        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }

        let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
        let extra_args = filter_relaunch_args(&raw_args);
        let system_root = std::env::var_os("SYSTEMROOT");
        let (target_file, parameters) = build_windows_installer_launch(
            is_msi,
            &temp_path,
            windows_mode,
            restart_on_windows,
            &extra_args,
            system_root.as_deref(),
        );

        let verb_w = encode_wide_nul(OsStr::new("open"));
        let file_w = encode_wide_nul(target_file.as_os_str());
        let params_w = encode_wide_nul(parameters.as_os_str());
        let params_ptr = if parameters.is_empty() {
            std::ptr::null()
        } else {
            params_w.as_ptr()
        };
        let work_dir = temp_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&temp_path);
        let dir_w = encode_wide_nul(work_dir.as_os_str());

        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb_w.as_ptr(),
                file_w.as_ptr(),
                params_ptr,
                dir_w.as_ptr(),
                SW_SHOW,
            )
        } as isize;

        if rc <= 32 {
            let _ = std::fs::remove_file(&temp_path);
            return Err(UpdaterError::InstallFailed(format!(
                "ShellExecuteW failed to launch Windows installer {} (code {rc})",
                target_file.display()
            )));
        }

        on_before_exit();
        std::process::exit(0);
    }

    #[cfg(target_os = "linux")]
    {
        let _ = (windows_mode, restart_on_windows);
        let Some(appimage_os) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) else {
            return Err(UpdaterError::PackageManagedInstall);
        };
        let appimage_path = PathBuf::from(appimage_os);
        install_linux_appimage_at(&appimage_path, &update.download_url, bytes, on_before_exit)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (update, windows_mode, restart_on_windows);
        let current_exe = std::env::current_exe()?;
        let app_bundle = current_exe
            .ancestors()
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                UpdaterError::InstallFailed(format!(
                    "current executable {} is not inside a .app bundle",
                    current_exe.display()
                ))
            })?;
        install_macos_app_at(
            &app_bundle,
            bytes,
            verify_macos_codesign_if_current_signed,
            on_before_exit,
        )
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (
            update,
            bytes,
            windows_mode,
            restart_on_windows,
            on_before_exit,
        );
        Err(UpdaterError::InstallFailed(
            "self-update installation is not supported on this platform".into(),
        ))
    }
}

/// Relaunch the running application (`APPIMAGE` on Linux when set, else `current_exe()`)
/// with safe filtered persistent CLI flags and exit the current process.
pub fn relaunch_current_process() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let (exe, is_appimage) = match std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
        Some(appimage) => (PathBuf::from(appimage), true),
        None => (
            std::env::current_exe().map_err(|e| format!("failed to resolve current_exe: {e}"))?,
            false,
        ),
    };

    #[cfg(not(target_os = "linux"))]
    let exe = std::env::current_exe().map_err(|e| format!("failed to resolve current_exe: {e}"))?;

    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let safe_args = filter_relaunch_args(&raw_args);
    let mut cmd = Command::new(&exe);
    cmd.args(safe_args);

    #[cfg(target_os = "linux")]
    if is_appimage {
        // Strip stale AppImage FUSE mount variables so the relaunched AppImage
        // mounts a fresh tree instead of pointing at the exiting process's mount.
        strip_appimage_relaunch_env(&mut cmd);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn()
        .map_err(|e| format!("failed to relaunch {}: {e}", exe.display()))?;

    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn build_minisign_keypair(seed_byte: u8, key_id: [u8; 8]) -> (crate::crypto::Ed25519KeyPair, String, String) {
        let kp = crate::crypto::Ed25519KeyPair::from_seed_unchecked(&[seed_byte; 32]).unwrap();
        let mut pub_bin = Vec::with_capacity(42);
        pub_bin.extend_from_slice(b"Ed");
        pub_bin.extend_from_slice(&key_id);
        pub_bin.extend_from_slice(kp.public_key_bytes());
        let pub_b64_line = crate::base64::encode_standard(&pub_bin);
        let pub_text = format!(
            "untrusted comment: minisign public key TEST\n{pub_b64_line}\n"
        );
        let pub_wrapped_b64 = crate::base64::encode_standard(pub_text.as_bytes());
        (kp, pub_text, pub_wrapped_b64)
    }

    fn sign_minisign(
        kp: &crate::crypto::Ed25519KeyPair,
        key_id: [u8; 8],
        alg: &[u8; 2],
        data: &[u8],
        trusted_comment: &str,
    ) -> (String, String) {
        let main_sig = if alg == b"ED" {
            let digest = blake2b_512(data);
            kp.sign(&digest)
        } else {
            kp.sign(data)
        };

        let mut sig_box = Vec::with_capacity(74);
        sig_box.extend_from_slice(alg);
        sig_box.extend_from_slice(&key_id);
        sig_box.extend_from_slice(&main_sig);

        let mut global_payload = Vec::with_capacity(64 + trusted_comment.len());
        global_payload.extend_from_slice(&main_sig);
        global_payload.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = kp.sign(&global_payload);

        let sig_text = format!(
            "untrusted comment: signature from automater test\n{}\ntrusted comment: {}\n{}\n",
            crate::base64::encode_standard(&sig_box),
            trusted_comment,
            crate::base64::encode_standard(global_sig),
        );
        let sig_b64 = crate::base64::encode_standard(sig_text.as_bytes());
        (sig_text, sig_b64)
    }

    #[test]
    fn blake2b_512_matches_rfc7693_and_block_boundaries() {
        // RFC 7693 Appendix A empty "" and "abc" vectors
        assert_eq!(
            crate::hex::encode(blake2b_512(b"")),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            crate::hex::encode(blake2b_512(b"abc")),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        // Exact 128-byte, 129-byte, and 256-byte multi-block boundary vectors
        assert_eq!(
            crate::hex::encode(blake2b_512(&[b'a'; 128])),
            "fc6c71f688f43ea7d60817478808f3cac753e61571865c95adbc2d9122c943a76b92c2cb1047ef3fe7bf6e436ec1d0a99a9e5b216780bf7fed9d7ca91d3a8f3b"
        );
        assert_eq!(
            crate::hex::encode(blake2b_512(&[b'a'; 129])),
            "55e6e0eb418149a8af92fd9ddc99254781b2f522a131b4f4d984404b71a00e1167b8124d5dcddd4c6977b299392335d6edd303da6d344d74bbef2d38101b232b"
        );
        assert_eq!(
            crate::hex::encode(blake2b_512(&[b'a'; 256])),
            "0eee13d0c73a2710c5015a8b4be0a16120bb88f826b662951ffe4b3b81441cfdce1f712c58e237dba72a0dad7f9c86b9745ea0b4b3b850ff3a260fb7df9d3e81"
        );
    }

    #[test]
    fn minisign_verifies_ed_and_prehashed_ed_and_rejects_tampering() {
        // Real Tauri config pubkey format check
        let real_tauri_pubkey = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDVBQThFMzI3M0UzMTM0MkQKUldRdE5ERStKK09vV2ptcXZFby95MVpFbHNKamdNbzllRVhqdElBWnpjclgvV2ZtYTZSanpJNU0K";
        let (parsed_kid, _) = parse_minisign_pubkey(real_tauri_pubkey).unwrap();
        assert_ne!(parsed_kid, [0u8; 8]);

        let key_id = *b"12345678";
        let (kp, pub_text, pub_b64) = build_minisign_keypair(0x42, key_id);
        let payload = b"Automater signed binary payload v0.2.0";

        // 1. Standard prehashed "ED" mode (both raw text and base64-encoded .pub/.sig)
        let (sig_ed_pre_text, sig_ed_pre_b64) =
            sign_minisign(&kp, key_id, b"ED", payload, "timestamp:1767225600\tfile:app.bin");
        assert_eq!(verify_minisign(&pub_text, payload, &sig_ed_pre_text), Ok(()));
        assert_eq!(verify_minisign(&pub_b64, payload, &sig_ed_pre_b64), Ok(()));
        assert_eq!(verify_minisign(&pub_b64, payload, &sig_ed_pre_text), Ok(()));

        // CRLF line endings in .sig
        let crlf_sig = sig_ed_pre_text.replace('\n', "\r\n");
        assert_eq!(verify_minisign(&pub_b64, payload, &crlf_sig), Ok(()));

        // 2. Legacy non-prehashed "Ed" mode
        let (sig_ed_raw_text, sig_ed_raw_b64) =
            sign_minisign(&kp, key_id, b"Ed", payload, "file:legacy.bin");
        assert_eq!(verify_minisign(&pub_text, payload, &sig_ed_raw_text), Ok(()));
        assert_eq!(verify_minisign(&pub_b64, payload, &sig_ed_raw_b64), Ok(()));

        // 3. Tampered payload rejected
        assert_eq!(
            verify_minisign(&pub_b64, b"Automater TAMPERED payload", &sig_ed_pre_b64),
            Err(UpdaterError::SignatureVerificationFailed)
        );

        // 4. Tampered trusted comment rejected by global signature
        let tampered_comment =
            sig_ed_pre_text.replace("file:app.bin", "file:evil.bin");
        assert_eq!(
            verify_minisign(&pub_b64, payload, &tampered_comment),
            Err(UpdaterError::SignatureVerificationFailed)
        );

        // 5. Key ID mismatch rejected
        let (wrong_sig_text, _) =
            sign_minisign(&kp, *b"WRONGKID", b"ED", payload, "timestamp:1");
        assert_eq!(
            verify_minisign(&pub_b64, payload, &wrong_sig_text),
            Err(UpdaterError::KeyIdMismatch)
        );

        // 6. Unsupported algorithm rejected
        let (bad_alg_text, _) =
            sign_minisign(&kp, key_id, b"XX", payload, "timestamp:1");
        assert_eq!(
            verify_minisign(&pub_b64, payload, &bad_alg_text),
            Err(UpdaterError::UnsupportedAlgorithm)
        );
    }

    #[test]
    fn semver_ordering_follows_semver_2_0() {
        assert_eq!(is_newer_version("0.1.66", "0.1.67"), Ok(true));
        assert_eq!(is_newer_version("v0.1.66", "V0.1.66"), Ok(false));
        assert_eq!(is_newer_version("0.2.0", "0.1.99"), Ok(false));
        assert_eq!(is_newer_version("1.0.0-rc.1", "1.0.0"), Ok(true));
        assert_eq!(is_newer_version("1.0.0", "1.0.0-rc.1"), Ok(false));
        assert_eq!(is_newer_version("1.0.0-alpha.2", "1.0.0-alpha.10"), Ok(true));
        assert_eq!(is_newer_version("1.0.0-1", "1.0.0-alpha"), Ok(true));
        assert_eq!(is_newer_version("1.0.0-alpha", "1.0.0-alpha.1"), Ok(true));
        // Build metadata does not affect precedence
        assert_eq!(
            is_newer_version("1.2.3+20260101", "1.2.3+20261231"),
            Ok(false)
        );
        assert!(is_newer_version("1.0", "1.0.1").is_err());
        assert!(is_newer_version("01.0.0", "1.0.1").is_err());
        assert!(is_newer_version("1.0.0-01", "1.0.1").is_err());
    }

    #[test]
    fn manifest_parsing_and_endpoint_expansion() {
        let expanded = expand_endpoint_template(
            "https://updates.automater.ai/latest.json?target={{target}}&arch={{arch}}&v={{current_version}}",
            "0.1.66+git.1",
        );
        assert!(expanded.contains(&format!("target={}", updater_target_os())));
        assert!(expanded.contains(&format!("arch={}", updater_target_arch())));
        assert!(expanded.contains("v=0.1.66%2Bgit.1"));

        // Dynamic server format
        let dyn_json = r#"{
            "version": "0.1.67",
            "notes": "Bug fixes",
            "pub_date": "2026-12-31T00:00:00Z",
            "url": "https://cdn.automater.ai/Automater_0.1.67.exe",
            "signature": "dGVzdA=="
        }"#;
        let parsed = parse_manifest_for_target(dyn_json, "windows", "x86_64")
            .unwrap()
            .unwrap();
        assert_eq!(parsed.version, "0.1.67");
        assert_eq!(parsed.notes.as_deref(), Some("Bug fixes"));
        assert_eq!(parsed.url, "https://cdn.automater.ai/Automater_0.1.67.exe");

        // Static multi-platform format with exact & installer-qualified keys
        let static_json = r#"{
            "version": "0.2.0",
            "platforms": {
                "windows-x86_64-nsis": {
                    "url": "https://cdn.automater.ai/setup.exe",
                    "signature": "c2lnLW5zaXM="
                },
                "linux-x86_64-appimage": {
                    "url": "https://cdn.automater.ai/app.AppImage",
                    "signature": "c2lnLWFwcGltYWdl"
                },
                "darwin-aarch64": {
                    "url": "https://cdn.automater.ai/app.app.tar.gz",
                    "signature": "c2lnLW1hYw=="
                }
            }
        }"#;
        let win = parse_manifest_for_target(static_json, "windows", "x86_64")
            .unwrap()
            .unwrap();
        assert_eq!(win.url, "https://cdn.automater.ai/setup.exe");

        let lin = parse_manifest_for_target(static_json, "linux", "x86_64")
            .unwrap()
            .unwrap();
        assert_eq!(lin.url, "https://cdn.automater.ai/app.AppImage");

        let mac = parse_manifest_for_target(static_json, "darwin", "aarch64")
            .unwrap()
            .unwrap();
        assert_eq!(mac.url, "https://cdn.automater.ai/app.app.tar.gz");

        let missing = parse_manifest_for_target(static_json, "linux", "aarch64").unwrap();
        assert!(missing.is_none());

        // Linux manifest with only .deb/.rpm entries must NOT be selected for AppImage updates
        let deb_only_json = r#"{
            "version": "0.2.0",
            "platforms": {
                "linux-x86_64-deb": {
                    "url": "https://cdn.automater.ai/app.deb",
                    "signature": "c2lnLWRlYg=="
                },
                "linux-x86_64-rpm": {
                    "url": "https://cdn.automater.ai/app.rpm",
                    "signature": "c2lnLXJwbQ=="
                }
            }
        }"#;
        assert!(parse_manifest_for_target(deb_only_json, "linux", "x86_64")
            .unwrap()
            .is_none());
    }

    #[test]
    fn tauri_plugin_json_config_parsing() {
        let cfg_val: automater_json::Value = automater_json::from_str(
            r#"{
                "pubkey": "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDVBQThFMzI3M0UzMTM0MkQKUldRdE5ERStKK09vV2ptcXZFby95MVpFbHNKamdNbzllRVhqdElBWnpjclgvV2ZtYTZSanpJNU0K",
                "endpoints": ["https://updates.automater.ai/latest.json"],
                "windows": { "installMode": "quiet" }
            }"#,
        )
        .unwrap();
        let cfg = UpdaterConfig::from_tauri_plugin_json(&cfg_val, "0.1.66").unwrap();
        assert_eq!(cfg.current_version, "0.1.66");
        assert!(!cfg.allow_insecure_http);
        assert_eq!(cfg.windows_install_mode, WindowsInstallMode::Quiet);
        assert_eq!(WindowsInstallMode::from_config_str("basicUi"), WindowsInstallMode::BasicUi);
        assert_eq!(WindowsInstallMode::from_config_str("basic_ui"), WindowsInstallMode::BasicUi);
        assert_eq!(WindowsInstallMode::from_config_str("passive"), WindowsInstallMode::Passive);
    }

    #[tokio::test]
    async fn check_update_and_download_and_verify_end_to_end() {
        let key_id = *b"ABCDEF01";
        let (kp, _pub_text, pub_b64) = build_minisign_keypair(0x77, key_id);
        let artifact_bytes = b"verified-appimage-binary-contents-v1.1.0";
        let (_sig_text, sig_b64) =
            sign_minisign(&kp, key_id, b"ED", artifact_bytes, "version:1.1.0");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let download_url = format!("http://{addr}/artifact.bin");
        let manifest_body = automater_json::to_string(&automater_json::json!({
            "version": "1.1.0",
            "notes": "Fast first-party updater",
            "pub_date": "2026-12-31T03:00:00Z",
            "url": download_url,
            "signature": sig_b64,
        }))
        .unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                if first_line.contains("/204") {
                    let resp = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if first_line.contains("/latest.json") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        manifest_body.len(),
                        manifest_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if first_line.contains("/artifact.bin") {
                    let resp_head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        artifact_bytes.len()
                    );
                    let _ = sock.write_all(resp_head.as_bytes()).await;
                    let _ = sock.write_all(artifact_bytes).await;
                } else if first_line.contains("/tampered.bin") {
                    let bad = b"corrupted-binary-payload";
                    let resp_head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bad.len()
                    );
                    let _ = sock.write_all(resp_head.as_bytes()).await;
                    let _ = sock.write_all(bad).await;
                }
            }
        });

        let mut cfg = UpdaterConfig {
            endpoints: vec![format!("http://{addr}/latest.json")],
            pubkey: pub_b64,
            current_version: "1.0.0".into(),
            check_timeout: Some(Duration::from_secs(5)),
            download_timeout: Some(Duration::from_secs(5)),
            redirect_policy: crate::http::redirect::Policy::default(),
            allow_insecure_http: false,
            windows_install_mode: WindowsInstallMode::Passive,
        };

        // Must reject plain HTTP when allow_insecure_http == false!
        assert_eq!(
            check_update(&cfg).await,
            Err(UpdaterError::InsecureTransport)
        );

        // Enable allow_insecure_http for local loopback tests.
        cfg.allow_insecure_http = true;

        // 204 No Content -> Ok(None)
        let mut cfg_204 = cfg.clone();
        cfg_204.endpoints = vec![format!("http://{addr}/204")];
        assert_eq!(check_update(&cfg_204).await.unwrap(), None);

        // Newer version found
        let update = check_update(&cfg).await.unwrap().expect("expected update");
        assert_eq!(update.version, "1.1.0");
        assert_eq!(update.body.as_deref(), Some("Fast first-party updater"));

        // Download and verify valid payload
        let mut started_len = None;
        let mut chunk_total = 0usize;
        let downloaded = download_and_verify(
            &cfg,
            &update,
            |len| started_len = len,
            |n| chunk_total += n,
        )
        .await
        .unwrap();
        assert_eq!(started_len, Some(artifact_bytes.len() as u64));
        assert_eq!(chunk_total, artifact_bytes.len());
        assert_eq!(downloaded, artifact_bytes);

        // Tampered download must fail signature verification before returning bytes!
        let mut tampered_update = update.clone();
        tampered_update.download_url = format!("http://{addr}/tampered.bin");
        assert_eq!(
            download_and_verify(&cfg, &tampered_update, |_| {}, |_| {}).await,
            Err(UpdaterError::SignatureVerificationFailed)
        );

        server.abort();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_appimage_atomic_swap_sets_executable_mode_and_validates_artifacts() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "automater-updater-appimage-test-{}-{}",
            std::process::id(),
            random_hex_nonce().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let appimage_path = dir.join("AutomaterLite.AppImage");
        std::fs::write(&appimage_path, b"old-binary").unwrap();

        // Reject .deb and .rpm download URLs before modifying disk or calling on_before_exit
        let mut called = false;
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.deb",
                b"\x7fELF-fake",
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.rpm?v=1",
                b"\x7fELF-fake",
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);

        // Reject non-ELF raw payload
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.AppImage",
                b"not-an-elf-binary",
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);
        assert_eq!(std::fs::read(&appimage_path).unwrap(), b"old-binary");

        // Reject .tar.gz with 0 ELF binaries
        let mut tb_zero = TarBuilder::new();
        tb_zero.add_file("README.txt", 0o644, b"no binary here");
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.AppImage.tar.gz",
                &gzip_stored_blocks(&tb_zero.finish()),
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);

        // Reject .tar.gz with >1 AppImage binaries
        let mut tb_two = TarBuilder::new();
        tb_two.add_file("One.AppImage", 0o755, b"\x7fELF-1");
        tb_two.add_file("Two.AppImage", 0o755, b"\x7fELF-2");
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.AppImage.tar.gz",
                &gzip_stored_blocks(&tb_two.finish()),
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);

        // Reject .tar.gz with >1 unnamed ELF binaries
        let mut tb_two_elf = TarBuilder::new();
        tb_two_elf.add_file("bin1", 0o755, b"\x7fELF-1");
        tb_two_elf.add_file("bin2", 0o755, b"\x7fELF-2");
        assert!(matches!(
            install_linux_appimage_at(
                &appimage_path,
                "https://updates.example.com/app.tar.gz",
                &gzip_stored_blocks(&tb_two_elf.finish()),
                || called = true,
            ),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!called);

        // Accept valid .tar.gz with single *.AppImage ELF + non-ELF metadata file
        let mut tb_ok = TarBuilder::new();
        tb_ok.add_file("README.txt", 0o644, b"release notes");
        tb_ok.add_file("Example.AppImage", 0o644, b"\x7fELF-tar-appimage");
        let mut tar_before_exit = false;
        install_linux_appimage_at(
            &appimage_path,
            "https://updates.example.com/Example.AppImage.tar.gz",
            &gzip_stored_blocks(&tb_ok.finish()),
            || tar_before_exit = true,
        )
        .unwrap();
        assert!(tar_before_exit);
        assert_eq!(std::fs::read(&appimage_path).unwrap(), b"\x7fELF-tar-appimage");
        assert_eq!(
            std::fs::metadata(&appimage_path).unwrap().permissions().mode() & 0o777,
            0o755
        );

        // Accept valid raw ELF payload
        let mut before_exit_called = false;
        install_linux_appimage_at(
            &appimage_path,
            "https://updates.example.com/Example.AppImage",
            b"\x7fELF-new-appimage",
            || {
                before_exit_called = true;
            },
        )
        .unwrap();

        assert!(before_exit_called);
        assert_eq!(
            std::fs::read(&appimage_path).unwrap(),
            b"\x7fELF-new-appimage"
        );
        let mode = std::fs::metadata(&appimage_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755);

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // Pure-Rust RFC 1952 gzip + RFC 1951 inflate + safe tar extractor tests
    // -----------------------------------------------------------------------

    fn gzip_stored_blocks(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        // RFC 1952 header: ID1, ID2, CM=8 (DEFLATE), FLG=0, MTIME=0, XFL=0, OS=255
        out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255]);
        if data.is_empty() {
            // Single final empty stored block
            out.push(0x01); // BFINAL=1, BTYPE=00
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(!0u16).to_le_bytes());
        } else {
            let chunks: Vec<&[u8]> = data.chunks(65_535).collect();
            for (idx, chunk) in chunks.iter().enumerate() {
                let is_last = idx + 1 == chunks.len();
                out.push(u8::from(is_last)); // BFINAL=is_last, BTYPE=00
                let len = chunk.len() as u16;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(!len).to_le_bytes());
                out.extend_from_slice(chunk);
            }
        }
        out.extend_from_slice(&crc32(data).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out
    }

    struct TarBuilder {
        buf: Vec<u8>,
    }

    impl TarBuilder {
        fn new() -> Self {
            Self { buf: Vec::new() }
        }

        fn push_raw_entry(
            &mut self,
            name: &str,
            mode: u32,
            typeflag: u8,
            linkname: &str,
            data: &[u8],
        ) {
            let mut header = [0u8; 512];
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len().min(100);
            header[..name_len].copy_from_slice(&name_bytes[..name_len]);

            let mode_str = format!("{mode:07o}\0");
            header[100..108].copy_from_slice(mode_str.as_bytes());
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");

            let size_str = format!("{:011o}\0", data.len());
            header[124..136].copy_from_slice(size_str.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].fill(b' ');
            header[156] = typeflag;

            let link_bytes = linkname.as_bytes();
            let link_len = link_bytes.len().min(100);
            header[157..157 + link_len].copy_from_slice(&link_bytes[..link_len]);

            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");

            let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
            let cksum_str = format!("{checksum:06o}\0 ");
            header[148..156].copy_from_slice(cksum_str.as_bytes());

            self.buf.extend_from_slice(&header);
            self.buf.extend_from_slice(data);
            let rem = data.len() % 512;
            if rem != 0 {
                self.buf.resize(self.buf.len() + (512 - rem), 0);
            }
        }

        fn add_file(&mut self, name: &str, mode: u32, data: &[u8]) {
            self.push_raw_entry(name, mode, b'0', "", data);
        }

        fn add_dir(&mut self, name: &str, mode: u32) {
            self.push_raw_entry(name, mode, b'5', "", b"");
        }

        fn add_symlink(&mut self, name: &str, target: &str) {
            self.push_raw_entry(name, 0o777, b'2', target, b"");
        }

        fn add_hardlink(&mut self, name: &str, target: &str) {
            self.push_raw_entry(name, 0o644, b'1', target, b"");
        }

        fn add_pax_path_file(&mut self, long_path: &str, mode: u32, data: &[u8]) {
            // PAX record: "<len> path=<long_path>\n"
            let body = format!(" path={long_path}\n");
            let mut total_len = body.len() + 1;
            loop {
                let s = format!("{total_len}{body}");
                if s.len() == total_len {
                    self.push_raw_entry("PaxHeader/long", 0o644, b'x', "", s.as_bytes());
                    break;
                }
                total_len = s.len();
            }
            self.push_raw_entry("truncated-name", mode, b'0', "", data);
        }

        fn add_gnu_long_name_file(&mut self, long_path: &str, mode: u32, data: &[u8]) {
            let mut name_payload = long_path.as_bytes().to_vec();
            name_payload.push(0);
            self.push_raw_entry("././@LongLink", 0o644, b'L', "", &name_payload);
            self.push_raw_entry("truncated-gnu", mode, b'0', "", data);
        }

        fn finish(mut self) -> Vec<u8> {
            self.buf.resize(self.buf.len() + 1024, 0);
            self.buf
        }
    }

    fn temp_extract_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "automater-updater-tar-{label}-{}-{}",
            std::process::id(),
            random_hex_nonce().unwrap()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gzip_inflater_handles_stored_fixed_dynamic_headers_and_rejects_corruption() {
        // IEEE 802.3 CRC32 standard check value
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        // 1. Stored block (BTYPE = 00) including multi-chunk payload > 65535 bytes
        let big = vec![0xA5u8; 70_000];
        let gz_big = gzip_stored_blocks(&big);
        assert_eq!(decompress_gzip(&gz_big, 128 * 1024).unwrap(), big);

        // 2. Fixed Huffman block (BTYPE = 01) with overlapping LZ77 RLE copy ("ABABABABABAB")
        // Encode: BFINAL=1 (1b), BTYPE=01 (2b), lit 'A'(65), lit 'B'(66),
        // len=10 -> sym 264 (code 0001000, 7b MSB-first), dist=2 -> code 00001 (5b MSB-first),
        // EOB=256 -> code 0000000 (7b MSB-first).
        struct TestBitWriter {
            bits: u64,
            nbits: u32,
        }
        impl TestBitWriter {
            fn push_lsb(&mut self, val: u32, width: u32) {
                self.bits |= u64::from(val) << self.nbits;
                self.nbits += width;
            }
            fn push_msb(&mut self, val: u32, width: u32) {
                for i in (0..width).rev() {
                    self.bits |= u64::from((val >> i) & 1) << self.nbits;
                    self.nbits += 1;
                }
            }
        }
        let mut bw = TestBitWriter { bits: 0, nbits: 0 };
        bw.push_lsb(1, 1); // BFINAL = 1
        bw.push_lsb(1, 2); // BTYPE = 01 (fixed Huffman)
        bw.push_msb(0x30 + u32::from(b'A'), 8); // literal 'A' (0..=143 -> 00110000 + sym)
        bw.push_msb(0x30 + u32::from(b'B'), 8); // literal 'B'
        bw.push_msb(264 - 256, 7); // length 10 (sym 264, 0 extra bits)
        bw.push_msb(1, 5); // distance 2 (dist sym 1, 0 extra bits)
        bw.push_msb(0, 7); // EOB (sym 256)
        let deflate_fixed: Vec<u8> = (0..bw.nbits.div_ceil(8))
            .map(|i| ((bw.bits >> (i * 8)) & 0xFF) as u8)
            .collect();
        let expected_fixed = b"ABABABABABAB";
        let mut gz_fixed = Vec::new();
        // Include FEXTRA + FNAME + FCOMMENT + FHCRC to verify full RFC 1952 header parsing!
        gz_fixed.extend_from_slice(&[0x1f, 0x8b, 8, 0x02 | 0x04 | 0x08 | 0x10, 0, 0, 0, 0, 0, 3]);
        gz_fixed.extend_from_slice(&2u16.to_le_bytes()); // XLEN = 2
        gz_fixed.extend_from_slice(b"OK"); // FEXTRA
        gz_fixed.extend_from_slice(b"fixed.bin\0"); // FNAME
        gz_fixed.extend_from_slice(b"comment\0"); // FCOMMENT
        let hcrc = (crc32(&gz_fixed) & 0xFFFF) as u16;
        gz_fixed.extend_from_slice(&hcrc.to_le_bytes()); // FHCRC
        gz_fixed.extend_from_slice(&deflate_fixed);
        gz_fixed.extend_from_slice(&crc32(expected_fixed).to_le_bytes());
        gz_fixed.extend_from_slice(&(expected_fixed.len() as u32).to_le_bytes());
        assert_eq!(
            decompress_gzip(&gz_fixed, 1024).unwrap(),
            expected_fixed
        );

        // 3. Zip-bomb cap enforced during inflation
        let bomb_err = decompress_gzip(&gz_fixed, 5).unwrap_err();
        assert!(matches!(bomb_err, UpdaterError::InstallFailed(_)));

        // 4. Corrupted CRC32 rejected
        let mut bad_crc = gz_fixed.clone();
        let len = bad_crc.len();
        bad_crc[len - 8] ^= 0x01;
        assert!(matches!(
            decompress_gzip(&bad_crc, 1024),
            Err(UpdaterError::InstallFailed(msg)) if msg.contains("CRC32")
        ));

        // 5. Corrupted ISIZE rejected
        let mut bad_isize = gz_fixed.clone();
        bad_isize[len - 4] ^= 0x01;
        assert!(matches!(
            decompress_gzip(&bad_isize, 1024),
            Err(UpdaterError::InstallFailed(msg)) if msg.contains("ISIZE")
        ));
    }

    #[test]
    fn extract_tar_gz_safe_handles_dynamic_huffman_and_preserves_hierarchy_and_exec_bits() {
        // Real RFC 1952 + RFC 1951 dynamic-Huffman (BTYPE = 2) .tar.gz archive
        let dyn_gz = crate::hex::decode(
            "1f8b08000000000002ffedd5bb52c2401406e0d4798ac35050381002099112b988174483f76e091b8826d9b8d920f0f4669ca181a15219c5ff6bf6549b33fbcf39e9f048545892186d112b1eabd418306f3832b46f54cd39b6fd79e636cfeddaac9996a391aded41962a26f3cf6bff536747fe328bf795bf693b5bf93b554ba32af2ff71c582310e62239de9456a654a444c7149492679d9cd9f8626cb98458147fdccf7231653fe5895e98ae65c067ee03115889812b60c059be8dc9b092ab54eda9d6eefb47f767e7139b81a5edfb8a3dbbbfb87c7a767ca83ad5b76c3396e121b7b13ee4f67c1cb6b18c5227993a9cae6ef8be5aaa4a327f474e83dfddefdeff25464d2e379d56d7506dd8a5aa8afefff8665edfcff5bf5cdfd6f35ec1af6ff3ef479180af2a5888891e42c5c4f43793d0d6eaf4d66d3aed1d1ba34d713c2a4370be6bca01fde2d1a00000000000000000000000000c01ff301c83bc9b000280000",
        )
        .unwrap();
        // Assert the fixture genuinely uses dynamic Huffman (BTYPE == 2)
        assert_eq!((dyn_gz[10] >> 1) & 3, 2);

        let dest = temp_extract_dir("dynamic");
        extract_tar_gz_safe(&dyn_gz, &dest).unwrap();

        let run_path = dest.join("Demo.app/Contents/MacOS/run");
        let readme_path = dest.join("Demo.app/Contents/Resources/README.txt");
        let run_bytes = std::fs::read(&run_path).unwrap();
        assert!(run_bytes.starts_with(b"#!/bin/sh\n"));
        assert_eq!(run_bytes.len(), 888);
        assert!(std::fs::read_to_string(&readme_path)
            .unwrap()
            .contains("dynamic-Huffman"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run_mode = std::fs::metadata(&run_path).unwrap().permissions().mode() & 0o777;
            let readme_mode = std::fs::metadata(&readme_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(run_mode, 0o755);
            assert_eq!(readme_mode, 0o644);
        }

        let _ = std::fs::remove_dir_all(&dest);

        // Also test PAX 'x' long path (>100 chars), GNU 'L' long path (>100 chars),
        // SUID stripping (0o4755 -> 0o755), valid relative symlinks, hardlinks, and "./" root.
        let pax_long_path = format!(
            "App.app/Contents/Resources/{}/pax-payload.txt",
            "deep-segment".repeat(9)
        );
        assert!(pax_long_path.len() > 100);
        let gnu_long_path = format!(
            "App.app/Contents/Resources/{}/gnu-payload.txt",
            "long-segment".repeat(9)
        );
        assert!(gnu_long_path.len() > 100);

        let mut tb = TarBuilder::new();
        tb.add_dir("./", 0o755);
        tb.add_dir("./App.app/Contents/MacOS", 0o755);
        tb.add_file("App.app/Contents/MacOS/tool", 0o4755, b"#!/bin/sh\necho ok\n");
        tb.add_hardlink("App.app/Contents/MacOS/tool-hardlink", "App.app/Contents/MacOS/tool");
        tb.add_pax_path_file(&pax_long_path, 0o644, b"pax-long-ok");
        tb.add_gnu_long_name_file(&gnu_long_path, 0o644, b"gnu-long-ok");
        #[cfg(unix)]
        {
            tb.add_dir("App.app/Contents/Frameworks/Foo.framework/Versions/A", 0o755);
            tb.add_file("App.app/Contents/Frameworks/Foo.framework/Versions/A/Foo", 0o755, b"lib");
            tb.add_symlink(
                "App.app/Contents/Frameworks/Foo.framework/Versions/Current",
                "A",
            );
            tb.add_symlink(
                "App.app/Contents/MacOS/tool-rel",
                "../Frameworks/Foo.framework/Versions/Current/Foo",
            );
        }

        let gz = gzip_stored_blocks(&tb.finish());
        let dest2 = temp_extract_dir("extended");
        extract_tar_gz_safe(&gz, &dest2).unwrap();

        assert_eq!(
            std::fs::read(dest2.join(&pax_long_path)).unwrap(),
            b"pax-long-ok"
        );
        assert_eq!(
            std::fs::read(dest2.join(&gnu_long_path)).unwrap(),
            b"gnu-long-ok"
        );
        assert_eq!(
            std::fs::read(dest2.join("App.app/Contents/MacOS/tool-hardlink")).unwrap(),
            b"#!/bin/sh\necho ok\n"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // SUID bit (0o4000) must be stripped while preserving 0o755!
            let full_mode = std::fs::metadata(dest2.join("App.app/Contents/MacOS/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(full_mode & 0o7777, 0o755);
            assert_eq!(
                std::fs::read(dest2.join("App.app/Contents/MacOS/tool-rel")).unwrap(),
                b"lib"
            );
        }

        let _ = std::fs::remove_dir_all(&dest2);
    }

    #[test]
    fn extract_tar_gz_safe_rejects_zip_slip_absolute_symlink_escape_devices_and_bad_crc() {
        // 1. Zip-Slip ("../escape.txt")
        let mut tb = TarBuilder::new();
        tb.add_file("../escape.txt", 0o644, b"pwned");
        let dest = temp_extract_dir("zipslip");
        let err = extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest).unwrap_err();
        assert!(matches!(err, UpdaterError::InstallFailed(_)));
        assert!(!dest.parent().unwrap().join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&dest);

        // 2. Absolute path ("/etc/passwd")
        let mut tb = TarBuilder::new();
        tb.add_file("/etc/passwd", 0o644, b"nope");
        let dest = temp_extract_dir("abs");
        assert!(matches!(
            extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest),
            Err(UpdaterError::InstallFailed(_))
        ));
        let _ = std::fs::remove_dir_all(&dest);

        // 3. Symlink escape ("link -> ../../outside")
        let mut tb = TarBuilder::new();
        tb.add_symlink("link", "../../outside");
        let dest = temp_extract_dir("sym-escape");
        assert!(matches!(
            extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest),
            Err(UpdaterError::InstallFailed(_))
        ));
        let _ = std::fs::remove_dir_all(&dest);

        // 4. Nested symlink escape ("sub/link -> ../../outside") and multi-hop ("link -> sub/../../outside")
        for (name, target) in [
            ("sub/link", "../../outside"),
            ("link", "sub/../../outside"),
            ("link", "/etc/passwd"),
        ] {
            let mut tb = TarBuilder::new();
            tb.add_symlink(name, target);
            let dest = temp_extract_dir("sym-escape2");
            assert!(
                matches!(
                    extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest),
                    Err(UpdaterError::InstallFailed(_))
                ),
                "expected symlink {name:?} -> {target:?} to be rejected"
            );
            let _ = std::fs::remove_dir_all(&dest);
        }

        // 5. Hardlink escape ("hl -> ../outside")
        let mut tb = TarBuilder::new();
        tb.add_hardlink("hl", "../outside");
        let dest = temp_extract_dir("hardlink-escape");
        assert!(matches!(
            extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest),
            Err(UpdaterError::InstallFailed(_))
        ));
        let _ = std::fs::remove_dir_all(&dest);

        // 6. Disallowed special files (char device '3', block device '4', FIFO '6')
        for tf in [b'3', b'4', b'6'] {
            let mut tb = TarBuilder::new();
            tb.push_raw_entry("special-node", 0o600, tf, "", b"");
            let dest = temp_extract_dir("special");
            assert!(matches!(
                extract_tar_gz_safe(&gzip_stored_blocks(&tb.finish()), &dest),
                Err(UpdaterError::InstallFailed(_))
            ));
            let _ = std::fs::remove_dir_all(&dest);
        }

        // 7. Corrupted gzip CRC32 rejected before any extraction
        let mut tb = TarBuilder::new();
        tb.add_file("good.txt", 0o644, b"hello");
        let mut bad_gz = gzip_stored_blocks(&tb.finish());
        let len = bad_gz.len();
        bad_gz[len - 7] ^= 0xFF;
        let dest = temp_extract_dir("badcrc");
        assert!(matches!(
            extract_tar_gz_safe(&bad_gz, &dest),
            Err(UpdaterError::InstallFailed(_))
        ));
        assert!(!dest.join("good.txt").exists());
        let _ = std::fs::remove_dir_all(&dest);
    }

    /// Faithful simulator of NSIS `FileFunc.nsh`'s `${GetOptions}` macro.
    fn simulate_nsis_get_options(cmdline: &str, option: &str) -> Option<String> {
        let mut chars = option.chars();
        let delim = chars.next()?;
        let opt_rest: String = chars.collect();
        let opt_rest_lower = opt_rest.to_ascii_lowercase();

        let mut s: Vec<char> = cmdline.chars().collect();
        let mut found = false;

        loop {
            let mut idx = 0usize;
            let mut quote: Option<char> = None;
            let mut matched_at: Option<usize> = None;
            let mut just_found = false;

            while idx < s.len() {
                let c = s[idx];
                if matches!(c, '"' | '\'' | '`') {
                    if quote.is_none() {
                        quote = Some(c);
                    } else if quote == Some(c) {
                        quote = None;
                    }
                    idx += 1;
                    continue;
                }
                if quote.is_none() && c == delim {
                    if !found {
                        let start = idx + 1;
                        let end = start + opt_rest.chars().count();
                        if end <= s.len() {
                            let slice: String = s[start..end].iter().collect();
                            if slice.to_ascii_lowercase() == opt_rest_lower {
                                // trimleft: drop up to end of option + leading ASCII spaces
                                let mut rest = &s[end..];
                                while rest.first() == Some(&' ') {
                                    rest = &rest[1..];
                                }
                                s = rest.to_vec();
                                found = true;
                                just_found = true;
                                break;
                            }
                        }
                    } else {
                        matched_at = Some(idx);
                        break;
                    }
                }
                idx += 1;
            }

            if !found {
                return None;
            }
            if just_found {
                // Just transitioned to `found = true`; restart scan from index 0.
                continue;
            }

            let cut = matched_at.unwrap_or(s.len());
            let mut out: Vec<char> = s[..cut].to_vec();
            while out.last() == Some(&' ') {
                out.pop();
            }
            if out.len() >= 2 {
                let first = out[0];
                let last = *out.last().unwrap();
                if first == last && matches!(first, '"' | '\'' | '`') {
                    out = out[1..out.len() - 1].to_vec();
                }
            }
            return Some(out.into_iter().collect());
        }
    }

    /// Faithful simulator of Windows MSVCRT / `CommandLineToArgvW` argument parsing.
    fn simulate_windows_cmdline_to_argv(cmdline: &str) -> Vec<String> {
        let chars: Vec<char> = cmdline.chars().collect();
        let mut args = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            while i < chars.len() && matches!(chars[i], ' ' | '\t') {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            let mut arg = String::new();
            let mut in_quotes = false;
            while i < chars.len() {
                let c = chars[i];
                if !in_quotes && matches!(c, ' ' | '\t') {
                    break;
                }
                if c == '\\' {
                    let mut bs = 0usize;
                    while i < chars.len() && chars[i] == '\\' {
                        bs += 1;
                        i += 1;
                    }
                    if i < chars.len() && chars[i] == '"' {
                        for _ in 0..(bs / 2) {
                            arg.push('\\');
                        }
                        if bs % 2 == 1 {
                            arg.push('"');
                        } else {
                            in_quotes = !in_quotes;
                        }
                        i += 1;
                    } else {
                        for _ in 0..bs {
                            arg.push('\\');
                        }
                    }
                } else if c == '"' {
                    if in_quotes && i + 1 < chars.len() && chars[i + 1] == '"' {
                        arg.push('"');
                        i += 2;
                    } else {
                        in_quotes = !in_quotes;
                        i += 1;
                    }
                } else {
                    arg.push(c);
                    i += 1;
                }
            }
            args.push(arg);
        }
        args
    }

    /// Extract and unescape `LAUNCHAPPARGS="..."` as `msiexec.exe` does (`""` -> `"`).
    fn simulate_msi_extract_launchappargs(params: &str) -> String {
        let marker = "LAUNCHAPPARGS=\"";
        let start = params.find(marker).expect("LAUNCHAPPARGS missing") + marker.len();
        let bytes = params[start..].as_bytes();
        let mut out = String::new();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    out.push('"');
                    i += 2;
                } else {
                    break;
                }
            } else {
                let rest = &params[start + i..];
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    #[test]
    fn filter_relaunch_args_strips_one_shot_urls_and_paths_while_preserving_persistent_flags() {
        let input: Vec<OsString> = vec![
            "--start-hidden".into(),
            "automater-lite://signin?handoff=secret".into(),
            "automater://open/chat?code=abc123&state=xyz".into(),
            "https://example.com/callback?token=tok".into(),
            "--url=https://example.com/one-shot".into(),
            "--handoff=secret-value".into(),
            "--token".into(),
            "super-secret".into(),
            "--profile".into(),
            "work".into(),
            "--shell=zsh".into(),
            "--minimized".into(),
            "/tmp/opened-document.txt".into(),
            r"C:\Temp\opened-file.md".into(),
            "--".into(),
            "--ignored-after-double-dash".into(),
        ];

        let filtered = filter_relaunch_args(&input);
        assert_eq!(
            filtered,
            vec![
                OsString::from("--start-hidden"),
                OsString::from("--profile"),
                OsString::from("work"),
                OsString::from("--shell=zsh"),
                OsString::from("--minimized"),
            ]
        );
    }

    #[test]
    fn windows_installer_detection_paths_and_arguments() {
        // OLE2 magic bytes identify MSI regardless of URL extension
        assert!(is_msi_payload(
            &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0x00],
            "https://updates.example.com/download/latest"
        ));
        // PE header identifies NSIS exe even if URL happens to end in .msi
        assert!(!is_msi_payload(
            b"MZ\x90\x00\x03\x00\x00\x00",
            "https://updates.example.com/fake.msi"
        ));
        // URL fallback detects .msi when payload bytes are generic
        assert!(is_msi_payload(
            b"generic-test-bytes",
            "https://updates.example.com/App_1.0.0.msi?token=abc"
        ));
        assert!(!is_msi_payload(
            b"generic-test-bytes",
            "https://updates.example.com/App_1.0.0-setup.exe"
        ));

        // Absolute msiexec.exe resolution
        assert_eq!(
            resolve_msiexec_path(Some(OsStr::new(r"D:\Windows"))),
            PathBuf::from(r"D:\Windows\System32\msiexec.exe")
        );
        assert_eq!(
            resolve_msiexec_path(Some(OsStr::new(r"C:\Windows\"))),
            PathBuf::from(r"C:\Windows\System32\msiexec.exe")
        );
        assert_eq!(
            resolve_msiexec_path(None),
            PathBuf::from(r"C:\Windows\System32\msiexec.exe")
        );
        assert_eq!(
            resolve_msiexec_path(Some(OsStr::new(""))),
            PathBuf::from(r"C:\Windows\System32\msiexec.exe")
        );

        let installer = Path::new(r"C:\Temp\app-setup.exe");

        // NSIS round-trip tests through simulated `FileFunc.nsh` `${GetOptions}` + `CommandLineToArgvW`:
        // 1 unquoted arg, 1 quoted arg, 2 quoted args, mixed + trailing backslash, quotes + backticks!
        let nsis_cases: &[Vec<&str>] = &[
            vec!["--start-hidden"],
            vec![r"--dir=C:\My Dir"],
            vec![r"--dir=C:\My Dir", "--profile=my work"],
            vec![
                "--start-hidden",
                r"--dir=C:\Program Files\Example\",
                "/custom-flag",
            ],
            vec![r#"--note=say "hi"\"#, "--dir=a\tb"],
            vec!["--name=Bob's Dir", "--flag=/x"],
            vec!["--a=Bob's", "--b=foo`bar", "--c=x/y"],
        ];
        for case in nsis_cases {
            let extra: Vec<OsString> = case.iter().map(OsString::from).collect();
            let (target, params) = build_windows_installer_launch(
                false,
                installer,
                WindowsInstallMode::Passive,
                true,
                &extra,
                Some(OsStr::new(r"C:\Windows")),
            );
            assert_eq!(target, installer);
            let full_cmdline = format!(
                "\"{}\" {}",
                installer.display(),
                params.to_string_lossy()
            );
            assert!(simulate_nsis_get_options(&full_cmdline, "/P").is_some());
            assert!(simulate_nsis_get_options(&full_cmdline, "/UPDATE").is_some());
            assert!(simulate_nsis_get_options(&full_cmdline, "/R").is_some());
            let extracted = simulate_nsis_get_options(&full_cmdline, "/ARGS")
                .expect("/ARGS must be found");
            let parsed = simulate_windows_cmdline_to_argv(&extracted);
            let expected: Vec<String> = case.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(
                parsed, expected,
                "NSIS /ARGS round-trip failed for {case:?} (params: {:?}, GetOptions: {:?})",
                params.to_string_lossy(),
                extracted
            );
        }

        // NSIS Quiet without extra args omits /ARGS
        let (_, quiet_params) = build_windows_installer_launch(
            false,
            installer,
            WindowsInstallMode::Quiet,
            true,
            &[],
            None,
        );
        assert_eq!(quiet_params.to_string_lossy(), "/S /UPDATE /R");

        // NSIS BasicUi without restart
        let (_, ui_params) = build_windows_installer_launch(
            false,
            installer,
            WindowsInstallMode::BasicUi,
            false,
            &[OsString::from("--start-hidden")],
            None,
        );
        assert_eq!(ui_params.to_string_lossy(), "/UPDATE");

        // MSI mode flags:
        // Passive -> `/passive /promptrestart`
        // BasicUi -> `/qb+ /promptrestart`
        // Quiet   -> `/quiet /norestart` (Microsoft forbids `/quiet /promptrestart`)
        let msi = Path::new(r"C:\Temp\My App\app.msi");
        let (msi_target, msi_passive) = build_windows_installer_launch(
            true,
            msi,
            WindowsInstallMode::Passive,
            true,
            &[OsString::from("--start-hidden"), OsString::from("--dir=a b")],
            Some(OsStr::new(r"C:\Windows")),
        );
        assert_eq!(msi_target, PathBuf::from(r"C:\Windows\System32\msiexec.exe"));
        assert_eq!(
            msi_passive.to_string_lossy(),
            r#"/i "C:\Temp\My App\app.msi" /passive /promptrestart AUTOLAUNCHAPP=True LAUNCHAPPARGS="--start-hidden --dir=""a b""""#
        );

        let (_, msi_basic) = build_windows_installer_launch(
            true,
            msi,
            WindowsInstallMode::BasicUi,
            false,
            &[],
            None,
        );
        assert_eq!(
            msi_basic.to_string_lossy(),
            r#"/i "C:\Temp\My App\app.msi" /qb+ /promptrestart"#
        );

        let (_, msi_quiet) = build_windows_installer_launch(
            true,
            msi,
            WindowsInstallMode::Quiet,
            true,
            &[],
            None,
        );
        assert_eq!(
            msi_quiet.to_string_lossy(),
            r#"/i "C:\Temp\My App\app.msi" /quiet /norestart AUTOLAUNCHAPP=True"#
        );

        // MSI LAUNCHAPPARGS escaping for tabs, trailing backslashes (`C:\My Dir\`), and quotes
        assert_eq!(
            escape_msi_property_arg(OsStr::new(r"C:\My Dir\")),
            r#"""C:\My Dir\\"""#
        );
        assert_eq!(
            escape_msi_property_arg(OsStr::new("a\tb")),
            "\"\"a\tb\"\""
        );
        let msi_tricky_args = [
            "--start-hidden",
            r"C:\My Dir\",
            r"--dir=C:\My Dir\",
            "tab\tval",
            r#"say "hi"\"#,
            r#"a\"b"#,
            "",
        ];
        let msi_extra: Vec<OsString> = msi_tricky_args.iter().map(OsString::from).collect();
        let (_, msi_tricky_params) = build_windows_installer_launch(
            true,
            msi,
            WindowsInstallMode::Passive,
            true,
            &msi_extra,
            None,
        );
        let launch_args_prop =
            simulate_msi_extract_launchappargs(&msi_tricky_params.to_string_lossy());
        let parsed_msi_args = simulate_windows_cmdline_to_argv(&launch_args_prop);
        let expected_msi_args: Vec<String> =
            msi_tricky_args.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(parsed_msi_args, expected_msi_args);
    }

    #[test]
    fn macos_app_bundle_safety_rejects_readonly_locations_symlinks_and_bad_signatures() {
        // Reject /Volumes and /AppTranslocation paths
        assert!(matches!(
            validate_macos_app_bundle_location(Path::new("/Volumes/Example/Example.app")),
            Err(UpdaterError::InstallFailed(msg)) if msg.contains("Volumes") || msg.contains("disk image")
        ));
        assert!(matches!(
            validate_macos_app_bundle_location(Path::new(
                "/private/var/folders/ab/cd/T/AppTranslocation/1234/d/Example.app"
            )),
            Err(UpdaterError::InstallFailed(msg)) if msg.contains("Translocation")
        ));
        assert!(validate_macos_app_bundle_location(Path::new("/Applications/Example.app")).is_ok());

        // Reject 0 or >1 top-level .app directories
        {
            let empty_dir = temp_extract_dir("macos-zero-app");
            assert!(matches!(
                find_extracted_macos_app(&empty_dir),
                Err(UpdaterError::InstallFailed(_))
            ));
            let _ = std::fs::remove_dir_all(&empty_dir);

            let multi_dir = temp_extract_dir("macos-multi-app");
            std::fs::create_dir_all(multi_dir.join("One.app")).unwrap();
            std::fs::create_dir_all(multi_dir.join("Two.app")).unwrap();
            assert!(matches!(
                find_extracted_macos_app(&multi_dir),
                Err(UpdaterError::InstallFailed(msg)) if msg.contains("2")
            ));
            let _ = std::fs::remove_dir_all(&multi_dir);
        }

        // Designated requirement & TeamIdentifier parsing and strict matching
        let req_output = "Executable=/Applications/Example.app/Contents/MacOS/Example\n\
            designated => anchor apple generic and identifier \"com.example.app\" and certificate leaf[subject.OU] = \"TEAM123456\"\n";
        assert_eq!(
            parse_macos_designated_requirement(req_output).as_deref(),
            Some(
                "anchor apple generic and identifier \"com.example.app\" and certificate leaf[subject.OU] = \"TEAM123456\""
            )
        );
        // Commented default ad-hoc cdhash line must be ignored
        assert_eq!(
            parse_macos_designated_requirement("# designated => cdhash H\"0123456789abcdef\"\n"),
            None
        );
        assert_eq!(parse_macos_designated_requirement("designated =>   \n"), None);

        let dvv_signed = "Executable=/Applications/Example.app/Contents/MacOS/Example\n\
            Identifier=com.example.app\n\
            TeamIdentifier=TEAM123456\n";
        assert_eq!(
            parse_macos_team_identifier(dvv_signed).as_deref(),
            Some("TEAM123456")
        );
        assert_eq!(
            parse_macos_team_identifier("TeamIdentifier=not set\n"),
            None
        );

        assert!(validate_macos_team_identifiers(Some("TEAM123456"), Some("TEAM123456")).is_ok());
        assert!(validate_macos_team_identifiers(None, None).is_ok());
        assert!(validate_macos_team_identifiers(Some("TEAM123456"), Some("EVIL999999")).is_err());
        assert!(validate_macos_team_identifiers(Some("TEAM123456"), None).is_err());
        assert!(validate_macos_team_identifiers(None, Some("EVIL999999")).is_err());

        // Reject symlink spoofing of .app directory in staging dir
        #[cfg(unix)]
        {
            let dir = temp_extract_dir("macos-symlink-spoof");
            let real_dir = dir.join("real_target");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, dir.join("Spoof.app")).unwrap();
            assert!(matches!(
                find_extracted_macos_app(&dir),
                Err(UpdaterError::InstallFailed(_))
            ));
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Verification failure must abort BEFORE on_before_exit and preserve existing .app
        let dir = temp_extract_dir("macos-swap");
        let existing_app = dir.join("Example.app");
        std::fs::create_dir_all(existing_app.join("Contents")).unwrap();
        std::fs::write(existing_app.join("Contents/version.txt"), b"1.0.0").unwrap();

        let mut tb = TarBuilder::new();
        tb.add_dir("Example.app/Contents", 0o755);
        tb.add_file("Example.app/Contents/version.txt", 0o644, b"2.0.0");
        let gz = gzip_stored_blocks(&tb.finish());

        let mut before_exit_called = false;
        let err = install_macos_app_at(
            &existing_app,
            &gz,
            |_, _| Err(UpdaterError::InstallFailed("bad signature".into())),
            || before_exit_called = true,
        )
        .unwrap_err();
        assert!(matches!(err, UpdaterError::InstallFailed(msg) if msg.contains("bad signature")));
        assert!(
            !before_exit_called,
            "on_before_exit must not run when verification fails"
        );
        assert_eq!(
            std::fs::read(existing_app.join("Contents/version.txt")).unwrap(),
            b"1.0.0"
        );

        // Passing verification swaps bundle atomically and runs on_before_exit after verification
        let order = std::cell::RefCell::new(Vec::<&'static str>::new());
        install_macos_app_at(
            &existing_app,
            &gz,
            |_, _| {
                order.borrow_mut().push("verify");
                Ok(())
            },
            || order.borrow_mut().push("before_exit"),
        )
        .unwrap();
        assert_eq!(*order.borrow(), vec!["verify", "before_exit"]);
        assert_eq!(
            std::fs::read(existing_app.join("Contents/version.txt")).unwrap(),
            b"2.0.0"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_appimage_relaunch_strips_stale_fuse_env_vars() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "printf '%s|%s|%s|%s' \"$APPDIR\" \"$ARGV0\" \"$OWD\" \"$APPIMAGE\"",
        ])
        .env("APPDIR", "/tmp/.mount_stale")
        .env("ARGV0", "old-appimage")
        .env("OWD", "/work/old")
        .env("APPIMAGE", "/opt/Example.AppImage");
        strip_appimage_relaunch_env(&mut cmd);

        let out = cmd.output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "|||");
    }
}
