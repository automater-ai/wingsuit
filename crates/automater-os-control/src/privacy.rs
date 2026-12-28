// SPDX-License-Identifier: Apache-2.0
//! Privacy guarantees for **Automater Wingsuit**:
//! - Fail-closed Private-mode [`FrameGuard`] bound to `(pid, start_time_ns)`
//! - Cross-platform **Pixel Password Blackout** (`blackout_rgba_rects`) applied
//!   directly to raw RGBA frame pixels *before* compression on Windows, macOS & Linux
//! - Secret / API-key / JWT / credential redaction before logs or model context

use automater_wingsuit_core::Rect;
use automater_json::{JsonDeserialize, JsonSerialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time_ns: u64,
}

/// Fail-closed guard for Private Single-App Mode.
/// Once a foreign process frame arrives or the bound process exits / PID is reused,
/// the guard latches tripped permanently until the user explicitly starts a new session.
#[derive(Clone, Debug)]
pub struct FrameGuard {
    bound: ProcessIdentity,
    tripped: bool,
    reason: Option<String>,
}

impl FrameGuard {
    pub fn bind(identity: ProcessIdentity) -> Self {
        Self {
            bound: identity,
            tripped: false,
            reason: None,
        }
    }

    pub fn is_tripped(&self) -> bool {
        self.tripped
    }

    pub fn trip_reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    pub fn verify_frame(&mut self, observed: Option<ProcessIdentity>) -> Result<(), String> {
        if self.tripped {
            return Err(self.reason.clone().unwrap_or_else(|| "frame guard tripped".into()));
        }
        match observed {
            Some(id) if id == self.bound => Ok(()),
            Some(other) => {
                let msg = format!(
                    "foreign or reused process detected (expected pid={} start={}, got pid={} start={})",
                    self.bound.pid, self.bound.start_time_ns, other.pid, other.start_time_ns
                );
                self.tripped = true;
                self.reason = Some(msg.clone());
                Err(msg)
            }
            None => {
                let msg = "bound process exited or window unavailable".to_string();
                self.tripped = true;
                self.reason = Some(msg.clone());
                Err(msg)
            }
        }
    }
}

/// Paints every sensitive/password rectangle solid opaque black `(0, 0, 0, 255)`
/// directly into an RGBA8888 pixel buffer BEFORE JPEG/PNG encoding.
///
/// Works identically across Windows (UIA `IsPassword`), macOS (`AXSecureTextField`),
/// and Linux (`ATSPI_ROLE_PASSWORD_TEXT`).
pub fn blackout_rgba_rects(rgba: &mut [u8], width: u32, height: u32, rects: &[Rect]) -> usize {
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if rgba.len() < expected || width == 0 || height == 0 {
        return 0;
    }
    let mut painted_pixels = 0usize;
    for rect in rects {
        let x0 = rect.x.max(0) as u32;
        let y0 = rect.y.max(0) as u32;
        let x1 = rect.x.saturating_add(rect.width as i32).clamp(0, width as i32) as u32;
        let y1 = rect.y.saturating_add(rect.height as i32).clamp(0, height as i32) as u32;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for y in y0..y1 {
            let row_start = (y as usize) * (width as usize) * 4;
            for x in x0..x1 {
                let idx = row_start + (x as usize) * 4;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = 255;
                painted_pixels += 1;
            }
        }
    }
    painted_pixels
}

/// Scrubs common API keys, Bearer tokens, JWTs, and URL credentials from text/errors.
pub fn redact_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // 1. sk-(?:proj-|ant-)?[A-Za-z0-9_\-]{16,} (case-insensitive)
        if let Some(end) = match_sk_key(bytes, i) {
            out.push_str("[REDACTED]");
            i = end;
            continue;
        }
        // 2. AIza[0-9A-Za-z_\-]{20,} (case-insensitive)
        if let Some(end) = match_prefixed_token(bytes, i, b"aiza", 20, is_key_char) {
            out.push_str("[REDACTED]");
            i = end;
            continue;
        }
        // 3. gh[pousr]_[A-Za-z0-9]{20,} (case-insensitive)
        if let Some(end) = match_gh_key(bytes, i) {
            out.push_str("[REDACTED]");
            i = end;
            continue;
        }
        // 4. Bearer\s+[A-Za-z0-9._\-+/=]{12,} (case-insensitive)
        if let Some(end) = match_bearer_token(bytes, i) {
            out.push_str("[REDACTED]");
            i = end;
            continue;
        }
        // 5. eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,} (case-sensitive)
        if let Some(end) = match_jwt(bytes, i) {
            out.push_str("[REDACTED]");
            i = end;
            continue;
        }
        // 6. ([a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@]+:)([^/\s@]+)(@)
        if let Some((prefix_end, at_pos)) = match_url_cred(bytes, i) {
            out.push_str(&input[i..prefix_end]);
            out.push_str("[REDACTED]@");
            i = at_pos + 1;
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_bearer_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'=')
}

fn eq_ignore_ascii_case(bytes: &[u8], start: usize, needle_lower: &[u8]) -> bool {
    bytes.len().saturating_sub(start) >= needle_lower.len()
        && bytes[start..start + needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
}

fn match_prefixed_token(
    bytes: &[u8],
    start: usize,
    prefix_lower: &[u8],
    min_len: usize,
    pred: fn(u8) -> bool,
) -> Option<usize> {
    if !eq_ignore_ascii_case(bytes, start, prefix_lower) {
        return None;
    }
    let mut end = start + prefix_lower.len();
    while end < bytes.len() && pred(bytes[end]) {
        end += 1;
    }
    if end - (start + prefix_lower.len()) >= min_len {
        Some(end)
    } else {
        None
    }
}

fn match_sk_key(bytes: &[u8], start: usize) -> Option<usize> {
    if !eq_ignore_ascii_case(bytes, start, b"sk-") {
        return None;
    }
    let mut body_start = start + 3;
    if eq_ignore_ascii_case(bytes, body_start, b"proj-") {
        body_start += 5;
    } else if eq_ignore_ascii_case(bytes, body_start, b"ant-") {
        body_start += 4;
    }
    let mut end = body_start;
    while end < bytes.len() && is_key_char(bytes[end]) {
        end += 1;
    }
    if end - body_start >= 16 {
        Some(end)
    } else {
        None
    }
}

fn match_gh_key(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.len().saturating_sub(start) < 4 {
        return None;
    }
    if bytes[start].to_ascii_lowercase() != b'g' || bytes[start + 1].to_ascii_lowercase() != b'h' {
        return None;
    }
    if !matches!(
        bytes[start + 2].to_ascii_lowercase(),
        b'p' | b'o' | b'u' | b's' | b'r'
    ) || bytes[start + 3] != b'_'
    {
        return None;
    }
    let mut end = start + 4;
    while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end - (start + 4) >= 20 {
        Some(end)
    } else {
        None
    }
}

fn match_bearer_token(bytes: &[u8], start: usize) -> Option<usize> {
    if !eq_ignore_ascii_case(bytes, start, b"bearer") {
        return None;
    }
    let mut pos = start + 6;
    let ws_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos == ws_start {
        return None;
    }
    let tok_start = pos;
    while pos < bytes.len() && is_bearer_char(bytes[pos]) {
        pos += 1;
    }
    if pos - tok_start >= 12 {
        Some(pos)
    } else {
        None
    }
}

fn match_jwt(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"eyJ") {
        return None;
    }
    let mut pos = start + 3;
    let seg1_start = pos;
    while pos < bytes.len() && is_key_char(bytes[pos]) {
        pos += 1;
    }
    if pos - seg1_start < 10 || !bytes[pos..].starts_with(b".eyJ") {
        return None;
    }
    pos += 4;
    let seg2_start = pos;
    while pos < bytes.len() && is_key_char(bytes[pos]) {
        pos += 1;
    }
    if pos - seg2_start < 10 || pos >= bytes.len() || bytes[pos] != b'.' {
        return None;
    }
    pos += 1;
    let seg3_start = pos;
    while pos < bytes.len() && is_key_char(bytes[pos]) {
        pos += 1;
    }
    if pos - seg3_start >= 10 {
        Some(pos)
    } else {
        None
    }
}

fn match_url_cred(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    if !bytes[start].is_ascii_alphabetic() {
        return None;
    }
    let mut pos = start + 1;
    while pos < bytes.len()
        && (bytes[pos].is_ascii_alphanumeric() || matches!(bytes[pos], b'+' | b'.' | b'-'))
    {
        pos += 1;
    }
    if !bytes[pos..].starts_with(b"://") {
        return None;
    }
    pos += 3;
    let user_start = pos;
    while pos < bytes.len()
        && !matches!(bytes[pos], b'/' | b':' | b'@')
        && !bytes[pos].is_ascii_whitespace()
    {
        pos += 1;
    }
    if pos == user_start || pos >= bytes.len() || bytes[pos] != b':' {
        return None;
    }
    let prefix_end = pos + 1;
    pos = prefix_end;
    let pass_start = pos;
    while pos < bytes.len()
        && !matches!(bytes[pos], b'/' | b'@')
        && !bytes[pos].is_ascii_whitespace()
    {
        pos += 1;
    }
    if pos == pass_start || pos >= bytes.len() || bytes[pos] != b'@' {
        return None;
    }
    Some((prefix_end, pos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_guard_latches_fail_closed_on_pid_reuse() {
        let id = ProcessIdentity { pid: 4242, start_time_ns: 99_000 };
        let mut guard = FrameGuard::bind(id);
        assert!(guard.verify_frame(Some(id)).is_ok());

        // Same PID, different start time -> PID reuse must latch tripped permanently.
        let reused = ProcessIdentity { pid: 4242, start_time_ns: 100_500 };
        assert!(guard.verify_frame(Some(reused)).is_err());
        assert!(guard.is_tripped());
        assert!(guard.verify_frame(Some(id)).is_err());
    }

    #[test]
    fn pixel_password_blackout_masks_exact_rect_and_leaves_outside_untouched() {
        let mut rgba = vec![200u8; 4 * 4 * 4]; // 4x4 bright gray
        let painted = blackout_rgba_rects(
            &mut rgba,
            4,
            4,
            &[Rect { x: 1, y: 1, width: 2, height: 2 }],
        );
        assert_eq!(painted, 4);
        // Inside (1,1) is solid black opaque.
        let inner = (1 * 4 + 1) * 4;
        assert_eq!(&rgba[inner..inner + 4], &[0, 0, 0, 255]);
        // Outside (0,0) untouched.
        assert_eq!(&rgba[0..4], &[200, 200, 200, 200]);
    }

    #[test]
    fn secret_redactor_scrubs_api_keys_and_url_passwords() {
        let raw = "err sk-proj-abcdefghijklmnop12345 and https://alice:supersecret@automater.ai/api";
        let scrubbed = redact_secrets(raw);
        assert!(!scrubbed.contains("abcdefghijklmnop"));
        assert!(!scrubbed.contains("supersecret"));
        assert!(scrubbed.contains("[REDACTED]"));
    }
}
