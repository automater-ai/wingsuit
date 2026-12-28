//! Windows verbatim path simplification (`\\?\` stripping) using only `std`.

use std::io;
use std::path::{Path, PathBuf};

/// Strip a Windows verbatim prefix (`\\?\C:\...`) when safe for legacy Win32 APIs,
/// returning the original path unchanged on non-Windows targets or when unsafe.
pub fn simplified<P: AsRef<Path> + ?Sized>(path: &P) -> &Path {
    let path = path.as_ref();
    #[cfg(windows)]
    {
        use std::ffi::OsStr;

        let bytes = path.as_os_str().as_encoded_bytes();
        if let Some(stripped) = simplify_windows_drive_bytes(bytes) {
            // SAFETY: `stripped` is a suffix of a valid `OsStr` encoded bytes
            // slice split at an ASCII boundary (`\\?\`).
            let os = unsafe { OsStr::from_encoded_bytes_unchecked(stripped) };
            return Path::new(os);
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// Canonicalize `path` via `std::fs::canonicalize`, then simplify any Windows
/// verbatim prefix when safe (`\\?\C:\...` -> `C:\...`, `\\?\UNC\s\p` -> `\\s\p`).
pub fn canonicalize<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path.as_ref())?;
    #[cfg(windows)]
    {
        use std::ffi::OsString;

        let bytes = canonical.as_os_str().as_encoded_bytes();
        if let Some(stripped) = simplify_windows_drive_bytes(bytes) {
            // SAFETY: split at ASCII `\\?\` boundary of valid encoded OsStr bytes.
            let os = unsafe { OsString::from_encoded_bytes_unchecked(stripped.to_vec()) };
            return Ok(PathBuf::from(os));
        }
        if let Some(unc) = simplify_windows_unc_bytes(bytes) {
            // SAFETY: `\\` + suffix split at ASCII `\\?\UNC\` boundary.
            let os = unsafe { OsString::from_encoded_bytes_unchecked(unc) };
            return Ok(PathBuf::from(os));
        }
    }
    Ok(canonical)
}

#[cfg(any(windows, test))]
fn simplify_windows_drive_bytes(bytes: &[u8]) -> Option<&[u8]> {
    if !bytes.starts_with(br"\\?\") {
        return None;
    }
    let rest = &bytes[4..];
    if rest.len() < 3 || !rest[0].is_ascii_alphabetic() || rest[1] != b':' || rest[2] != b'\\' {
        return None;
    }
    if !is_safe_win32_path(&rest[2..], rest) {
        return None;
    }
    Some(rest)
}

#[cfg(any(windows, test))]
fn simplify_windows_unc_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(br"\\?\UNC\") {
        return None;
    }
    let rest = &bytes[8..];
    if rest.is_empty() {
        return None;
    }
    let mut candidate = Vec::with_capacity(2 + rest.len());
    candidate.extend_from_slice(br"\\");
    candidate.extend_from_slice(rest);
    if !is_safe_win32_path(rest, &candidate) {
        return None;
    }
    Some(candidate)
}

#[cfg(any(windows, test))]
fn is_safe_win32_path(tail: &[u8], full_candidate: &[u8]) -> bool {
    // MAX_PATH is 260 UTF-16 code units including the terminating NUL.
    if utf16_len_approx(full_candidate) >= 260 {
        return false;
    }
    for component in tail.split(|&b| b == b'\\' || b == b'/') {
        if component.is_empty() {
            continue;
        }
        if component == b"." || component == b".." {
            return false;
        }
        if component.ends_with(b" ") || component.ends_with(b".") {
            return false;
        }
        if component
            .iter()
            .any(|&b| matches!(b, 0 | b'<' | b'>' | b'"' | b'|' | b'?' | b'*' | b':'))
        {
            return false;
        }
        let stem = match component.iter().position(|&b| b == b'.') {
            Some(dot) => &component[..dot],
            None => component,
        };
        if is_reserved_dos_device(stem) {
            return false;
        }
    }
    true
}

#[cfg(any(windows, test))]
fn utf16_len_approx(bytes: &[u8]) -> usize {
    let text = String::from_utf8_lossy(bytes);
    text.encode_utf16().count()
}

#[cfg(any(windows, test))]
fn is_reserved_dos_device(name: &[u8]) -> bool {
    let len = name.len();
    if len == 3 {
        return name.eq_ignore_ascii_case(b"CON")
            || name.eq_ignore_ascii_case(b"PRN")
            || name.eq_ignore_ascii_case(b"AUX")
            || name.eq_ignore_ascii_case(b"NUL");
    }
    if len == 4 {
        let prefix = &name[..3];
        let digit = name[3];
        return (prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
            && (b'1'..=b'9').contains(&digit);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_safe_windows_drive_verbatim() {
        assert_eq!(
            simplify_windows_drive_bytes(br"\\?\C:\Users\alice\file.txt"),
            Some(br"C:\Users\alice\file.txt".as_slice())
        );
        assert_eq!(
            simplify_windows_drive_bytes(br"\\?\C:\"),
            Some(br"C:\".as_slice())
        );
    }

    #[test]
    fn rejects_unsafe_windows_verbatim_paths() {
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:foo"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:/foo"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:\dir\file "), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:\dir\file."), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:\dir\NUL.txt"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:\dir\com1"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\C:\dir\..\x"), None);
        assert_eq!(simplify_windows_drive_bytes(br"\\?\Volume{1234}\foo"), None);

        let long = format!(r"\\?\C:\{}", "a".repeat(260));
        assert_eq!(simplify_windows_drive_bytes(long.as_bytes()), None);
    }

    #[test]
    fn strips_safe_windows_unc_verbatim() {
        assert_eq!(
            simplify_windows_unc_bytes(br"\\?\UNC\server\share\dir"),
            Some(br"\\server\share\dir".to_vec())
        );
        assert_eq!(simplify_windows_unc_bytes(br"\\?\UNC\server\con"), None);
    }

    #[test]
    fn canonicalize_works_on_host_tempdir() {
        let dir = std::env::temp_dir();
        let canonical = canonicalize(&dir).expect("canonicalize tempdir");
        assert!(canonical.is_dir());
        assert_eq!(simplified(&canonical), simplified(&canonical));
    }
}
