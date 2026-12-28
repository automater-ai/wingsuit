// SPDX-License-Identifier: MIT
/*
 * MIT License
 *
 * Copyright (c) 2026 Kenn Software LLC
 * Copyright (c) 2026 AUTOMATER.ai
 *
 * Adapted from the 16-rule secret detection engine in kenn-io/agentsview
 * (MIT License, Kenn Software LLC).
 */
//! Pure secret masking run on every title, ask, and message BEFORE anything
//! is written to `index.db` or returned to a caller.

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn at_word_start(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !is_word_byte(bytes[pos - 1])
}

#[inline]
fn at_word_end(bytes: &[u8], pos: usize) -> bool {
    pos == bytes.len() || !is_word_byte(bytes[pos])
}

#[inline]
fn is_ident_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline]
fn is_b64_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'_' | b'-')
}

fn take_while(bytes: &[u8], start: usize, pred: impl Fn(u8) -> bool) -> usize {
    let mut i = start;
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

fn scan_prefixed_fixed(
    text: &str,
    prefixes: &[&str],
    min_tail: usize,
    max_tail: Option<usize>,
    tail_pred: impl Fn(u8) -> bool,
    require_word_end: bool,
    rule_name: &'static str,
    spans: &mut Vec<(usize, usize, &'static str)>,
) {
    let bytes = text.as_bytes();
    for &prefix in prefixes {
        let mut pos = 0;
        while let Some(rel) = text[pos..].find(prefix) {
            let start = pos + rel;
            let body_start = start + prefix.len();
            if at_word_start(bytes, start) {
                let end = take_while(bytes, body_start, &tail_pred);
                let tail_len = end - body_start;
                let ok_len = tail_len >= min_tail && max_tail.is_none_or(|m| tail_len == m);
                let ok_end = if require_word_end {
                    at_word_end(bytes, end)
                } else {
                    true
                };
                if ok_len && ok_end {
                    spans.push((start, end, rule_name));
                    pos = end;
                    continue;
                }
            }
            pos = start + prefix.len();
        }
    }
}

fn scan_anthropic(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    let prefix = "sk-ant-";
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(prefix) {
        let start = pos + rel;
        let body = start + prefix.len();
        if at_word_start(bytes, start) && body < bytes.len() && bytes[body].is_ascii_alphanumeric()
        {
            let end = take_while(bytes, body + 1, is_ident_dash);
            if end - (body + 1) >= 18 {
                spans.push((start, end, "anthropic-key"));
                pos = end;
                continue;
            }
        }
        pos = start + prefix.len();
    }
}

fn scan_sendgrid(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("SG.") {
        let start = pos + rel;
        let p1 = start + 3;
        if at_word_start(bytes, start) {
            let e1 = take_while(bytes, p1, is_ident_dash);
            if e1 - p1 == 22 && e1 < bytes.len() && bytes[e1] == b'.' {
                let p2 = e1 + 1;
                let e2 = take_while(bytes, p2, is_ident_dash);
                if e2 - p2 == 43 {
                    spans.push((start, e2, "sendgrid-key"));
                    pos = e2;
                    continue;
                }
            }
        }
        pos = start + 3;
    }
}

fn scan_basic_auth_url(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("://") {
        let sep = pos + rel;
        // Walk backwards to verify scheme `[a-zA-Z][a-zA-Z0-9+.-]*`
        let mut scheme_start = sep;
        while scheme_start > 0 {
            let b = bytes[scheme_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-') {
                scheme_start -= 1;
            } else {
                break;
            }
        }
        let valid_scheme = scheme_start < sep && bytes[scheme_start].is_ascii_alphabetic();
        if valid_scheme {
            let user_start = sep + 3;
            let user_end = take_while(bytes, user_start, |b| {
                !b.is_ascii_whitespace() && !matches!(b, b':' | b'/' | b'@')
            });
            if user_end > user_start && user_end < bytes.len() && bytes[user_end] == b':' {
                let pass_start = user_end + 1;
                let pass_end = take_while(bytes, pass_start, |b| {
                    !b.is_ascii_whitespace() && !matches!(b, b':' | b'/' | b'@')
                });
                if pass_end > pass_start && pass_end < bytes.len() && bytes[pass_end] == b'@' {
                    let host_start = pass_end + 1;
                    let host_end = take_while(bytes, host_start, |b| {
                        !b.is_ascii_whitespace() && b != b'/'
                    });
                    if host_end > host_start {
                        spans.push((pass_start, pass_end, "basic-auth-url"));
                        pos = host_end;
                        continue;
                    }
                }
            }
        }
        pos = sep + 3;
    }
}

fn scan_slack(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    for prefix in ["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"] {
        let mut pos = 0;
        while let Some(rel) = text[pos..].find(prefix) {
            let start = pos + rel;
            let p1 = start + prefix.len();
            if at_word_start(bytes, start) {
                let mut end = take_while(bytes, p1, |b| b.is_ascii_alphanumeric());
                if end - p1 >= 10 {
                    while end + 1 < bytes.len()
                        && bytes[end] == b'-'
                        && bytes[end + 1].is_ascii_alphanumeric()
                    {
                        end = take_while(bytes, end + 1, |b| b.is_ascii_alphanumeric());
                    }
                    spans.push((start, end, "slack-token"));
                    pos = end;
                    continue;
                }
            }
            pos = start + prefix.len();
        }
    }
}

fn scan_private_key_blocks(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("-----BEGIN ") {
        let start = pos + rel;
        let label_start = start + "-----BEGIN ".len();
        let Some(end_hdr_rel) = text[label_start..].find("PRIVATE KEY-----") else {
            break;
        };
        let label = &bytes[label_start..label_start + end_hdr_rel];
        if !label.iter().all(|&b| b.is_ascii_uppercase() || b == b' ') {
            pos = label_start;
            continue;
        }
        let body_start = label_start + end_hdr_rel + "PRIVATE KEY-----".len();
        let mut search = body_start;
        let mut found_end = None;
        while let Some(frel) = text[search..].find("-----END ") {
            let fstart = search + frel;
            let flabel_start = fstart + "-----END ".len();
            if let Some(fend_rel) = text[flabel_start..].find("PRIVATE KEY-----") {
                let flabel = &bytes[flabel_start..flabel_start + fend_rel];
                if flabel.iter().all(|&b| b.is_ascii_uppercase() || b == b' ') {
                    found_end = Some(flabel_start + fend_rel + "PRIVATE KEY-----".len());
                    break;
                }
            }
            search = flabel_start;
        }
        if let Some(end) = found_end {
            spans.push((start, end, "private-key-block"));
            pos = end;
        } else {
            pos = body_start;
        }
    }
}

fn scan_jwt(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("eyJ") {
        let start = pos + rel;
        if at_word_start(bytes, start) {
            let e1 = take_while(bytes, start + 3, is_ident_dash);
            if e1 - (start + 3) >= 10 && e1 < bytes.len() && bytes[e1] == b'.' {
                let p2 = e1 + 1;
                let e2 = take_while(bytes, p2, is_ident_dash);
                if e2 - p2 >= 10 && e2 < bytes.len() && bytes[e2] == b'.' {
                    let p3 = e2 + 1;
                    let e3 = take_while(bytes, p3, is_ident_dash);
                    if e3 - p3 >= 10 {
                        spans.push((start, e3, "jwt"));
                        pos = e3;
                        continue;
                    }
                }
            }
        }
        pos = start + 3;
    }
}

fn scan_high_entropy_assignments(text: &str, spans: &mut Vec<(usize, usize, &'static str)>) {
    if !text.contains('=') && !text.contains(':') {
        return;
    }
    const KEYWORDS: &[&str] = &[
        "api_key",
        "apikey",
        "secret",
        "token",
        "password",
        "passwd",
        "auth_token",
        "authtoken",
        "bearer",
        "private_key",
        "privatekey",
        "access_key",
        "accesskey",
        "client_secret",
        "clientsecret",
    ];
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let lbytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !at_word_start(bytes, i) || !lbytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let matched_kw = KEYWORDS
            .iter()
            .find(|&&kw| lower[i..].starts_with(kw))
            .copied();
        let Some(kw) = matched_kw else {
            // Skip to end of this word.
            i = take_while(bytes, i + 1, is_word_byte);
            continue;
        };
        let mut p = take_while(lbytes, i + kw.len(), |b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
        });
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < bytes.len() && matches!(bytes[p], b'=' | b':') {
            p += 1;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && matches!(bytes[p], b'\'' | b'"') {
                p += 1;
            }
            let val_start = p;
            let base_end = take_while(bytes, val_start, is_b64_token);
            if base_end - val_start >= 20 {
                let mut val_end = base_end;
                let mut eq = 0;
                while val_end < bytes.len() && bytes[val_end] == b'=' && eq < 2 {
                    val_end += 1;
                    eq += 1;
                }
                let candidate = &text[val_start..val_end];
                if has_secret_shape(candidate) {
                    spans.push((val_start, val_end, "high-entropy-assignment"));
                    i = val_end;
                    continue;
                }
            }
        }
        i = take_while(bytes, i + 1, is_word_byte);
    }
}

fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    let bytes = s.as_bytes();
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0;
    for &count in &counts {
        if count > 0 {
            let p = f64::from(count) / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

fn has_secret_shape(s: &str) -> bool {
    if s.len() < 20 || s.contains('/') && s.starts_with('/') {
        return false;
    }
    let mut has_upper = false;
    let mut has_lower = false;
    let mut has_digit = false;
    for b in s.bytes() {
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        }
    }
    let classes = usize::from(has_upper) + usize::from(has_lower) + usize::from(has_digit);
    classes >= 2 && shannon_entropy(s) >= 3.2
}

/// Mask every matched secret span in `text` with `[REDACTED:<rule>]`.
pub fn mask_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();

    // 1. aws-access-key
    if text.contains("AKIA") || text.contains("ASIA") {
        scan_prefixed_fixed(
            text,
            &["AKIA", "ASIA"],
            16,
            Some(16),
            |b| b.is_ascii_digit() || b.is_ascii_uppercase(),
            true,
            "aws-access-key",
            &mut spans,
        );
    }
    // 2. anthropic-key
    if text.contains("sk-ant-") {
        scan_anthropic(text, &mut spans);
    }
    // 3. openai-key
    if text.contains("sk-proj-") || text.contains("sk-svcacct-") || text.contains("sk-admin-") {
        scan_prefixed_fixed(
            text,
            &["sk-proj-", "sk-svcacct-", "sk-admin-"],
            20,
            None,
            is_ident_dash,
            false,
            "openai-key",
            &mut spans,
        );
    }
    // 4. gitlab-pat
    if text.contains("glpat-") {
        scan_prefixed_fixed(
            text,
            &["glpat-"],
            20,
            None,
            is_ident_dash,
            false,
            "gitlab-pat",
            &mut spans,
        );
    }
    // 5. npm-token
    if text.contains("npm_") {
        scan_prefixed_fixed(
            text,
            &["npm_"],
            36,
            Some(36),
            |b| b.is_ascii_alphanumeric(),
            true,
            "npm-token",
            &mut spans,
        );
    }
    // 6. pypi-token
    if text.contains("pypi-") {
        scan_prefixed_fixed(
            text,
            &["pypi-AgEIcHlwaS5vcmcC"],
            69,
            None,
            is_ident_dash,
            false,
            "pypi-token",
            &mut spans,
        );
    }
    // 7. huggingface-token
    if text.contains("hf_") {
        scan_prefixed_fixed(
            text,
            &["hf_"],
            30,
            None,
            |b| b.is_ascii_alphanumeric(),
            true,
            "huggingface-token",
            &mut spans,
        );
    }
    // 8. sendgrid-key
    if text.contains("SG.") {
        scan_sendgrid(text, &mut spans);
    }
    // 9. basic-auth-url
    if text.contains("://") {
        scan_basic_auth_url(text, &mut spans);
    }
    // 10. github-pat
    if text.contains("ghp_") {
        scan_prefixed_fixed(
            text,
            &["ghp_"],
            36,
            None,
            |b| b.is_ascii_alphanumeric(),
            true,
            "github-pat",
            &mut spans,
        );
    }
    if text.contains("github_pat_") {
        scan_prefixed_fixed(
            text,
            &["github_pat_"],
            40,
            None,
            is_word_byte,
            true,
            "github-pat",
            &mut spans,
        );
    }
    // 11. slack-token
    if text.contains("xox") {
        scan_slack(text, &mut spans);
    }
    // 12. stripe-secret
    if text.contains("sk_live_") || text.contains("rk_live_") {
        scan_prefixed_fixed(
            text,
            &["sk_live_", "rk_live_"],
            16,
            None,
            |b| b.is_ascii_alphanumeric(),
            true,
            "stripe-secret",
            &mut spans,
        );
    }
    // 13. google-api-key
    if text.contains("AIza") {
        scan_prefixed_fixed(
            text,
            &["AIza"],
            35,
            Some(35),
            is_ident_dash,
            false,
            "google-api-key",
            &mut spans,
        );
    }
    // 14. private-key-block
    if text.contains("-----BEGIN") {
        scan_private_key_blocks(text, &mut spans);
    }
    // 15. jwt
    if text.contains("eyJ") {
        scan_jwt(text, &mut spans);
    }
    // 16. high-entropy-assignment
    scan_high_entropy_assignments(text, &mut spans);

    if spans.is_empty() {
        return text.to_string();
    }
    spans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end, name) in spans {
        if start < cursor {
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str("[REDACTED:");
        out.push_str(name);
        out.push(']');
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_anthropic_and_github_keys_assembled_dynamically() {
        let ant = format!("{}{}{}", "sk-", "ant-", "api03-ABCDEFGH1234567890ijklmnop");
        let gh = format!("{}{}", "ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        let input = format!("use {ant} and {gh} now");
        let masked = mask_secrets(&input);
        assert!(!masked.contains(&ant));
        assert!(!masked.contains(&gh));
        assert!(masked.contains("[REDACTED:anthropic-key]"));
        assert!(masked.contains("[REDACTED:github-pat]"));
    }

    #[test]
    fn masks_private_key_block_and_jwt() {
        let header = format!("-----{} {} {}-----", "BEGIN", "PRIVATE", "KEY");
        let footer = format!("-----{} {} {}-----", "END", "PRIVATE", "KEY");
        let pem = format!("{header}\nMIIBVQIBADANBgkqhkiG9w0BAQEFAASCAT8=\n{footer}");
        let jwt = format!(
            "{}.{}.{}",
            "eyJhbGciOiJIUzI1NiJ9",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        );
        let masked = mask_secrets(&format!("pem:\n{pem}\njwt: {jwt}"));
        assert!(masked.contains("[REDACTED:private-key-block]"));
        assert!(masked.contains("[REDACTED:jwt]"));
        assert!(!masked.contains("MIIBVQIB"));
        assert!(!masked.contains("SflKxwRJS"));
    }

    #[test]
    fn preserves_plain_code_and_identifiers() {
        let text = "fn handle_request(session_id: &str) -> Result<String> { Ok(session_id.into()) }";
        assert_eq!(mask_secrets(text), text);
    }

    #[test]
    fn masks_url_auth_aws_and_high_entropy_assignment() {
        let aws = format!("{}{}", "AKIA", "0123456789ABCDEF");
        let url = "https://alice:s3cr3tP4ss!@example.com/path";
        let assign = format!("api_key = \"{}\"", "AbCdEfGh1234567890IjKlMnOpQr");
        let masked = mask_secrets(&format!("{aws} {url} {assign}"));
        assert!(masked.contains("[REDACTED:aws-access-key]"));
        assert!(masked.contains("https://alice:[REDACTED:basic-auth-url]@example.com/path"));
        assert!(masked.contains("api_key = \"[REDACTED:high-entropy-assignment]\""));
    }
}
