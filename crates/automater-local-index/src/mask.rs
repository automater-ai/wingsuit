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

use regex::Regex;
use std::sync::OnceLock;

struct Rule {
    name: &'static str,
    prefilters: &'static [&'static str],
    regex: Regex,
    group: usize,
    require_entropy: bool,
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let specs: &[(&str, &[&str], &str, usize, bool)] = &[
            (
                "aws-access-key",
                &["AKIA", "ASIA"],
                r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
                0,
                false,
            ),
            (
                "anthropic-key",
                &["sk-ant-"],
                r"\bsk-ant-[0-9A-Za-z][0-9A-Za-z_\-]{18,}",
                0,
                false,
            ),
            (
                "openai-key",
                &["sk-proj-", "sk-svcacct-", "sk-admin-"],
                r"\b(sk-(?:proj|svcacct|admin)-[0-9A-Za-z_\-]{20,})(?:[^0-9A-Za-z_\-]|$)",
                1,
                false,
            ),
            (
                "gitlab-pat",
                &["glpat-"],
                r"\b(glpat-[0-9A-Za-z_\-]{20,})(?:[^0-9A-Za-z_\-]|$)",
                1,
                false,
            ),
            (
                "npm-token",
                &["npm_"],
                r"\bnpm_[0-9A-Za-z]{36}\b",
                0,
                false,
            ),
            (
                "pypi-token",
                &["pypi-"],
                r"\b(pypi-AgEIcHlwaS5vcmcC[0-9A-Za-z_\-]{69,})(?:[^0-9A-Za-z_\-]|$)",
                1,
                false,
            ),
            (
                "huggingface-token",
                &["hf_"],
                r"\bhf_[0-9A-Za-z]{30,}\b",
                0,
                false,
            ),
            (
                "sendgrid-key",
                &["SG."],
                r"\b(SG\.[0-9A-Za-z_\-]{22}\.[0-9A-Za-z_\-]{43})(?:[^0-9A-Za-z_\-]|$)",
                1,
                false,
            ),
            (
                "basic-auth-url",
                &["://"],
                r"[a-zA-Z][a-zA-Z0-9+.\-]*://[^\s:/@]+:([^\s:/@]+)@[^\s/]+",
                1,
                false,
            ),
            (
                "github-pat",
                &["ghp_", "github_pat_"],
                r"\b(?:ghp_[0-9A-Za-z]{36,}|github_pat_[0-9A-Za-z_]{40,})\b",
                0,
                false,
            ),
            (
                "slack-token",
                &["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"],
                r"\bxox[baprs]-[0-9A-Za-z]{10,}(?:-[0-9A-Za-z]+)*",
                0,
                false,
            ),
            (
                "stripe-secret",
                &["sk_live_", "rk_live_"],
                r"\b[sr]k_live_[0-9A-Za-z]{16,}\b",
                0,
                false,
            ),
            (
                "google-api-key",
                &["AIza"],
                r"\b(AIza[0-9A-Za-z_\-]{35})(?:[^0-9A-Za-z_\-]|$)",
                1,
                false,
            ),
            (
                "private-key-block",
                &["-----BEGIN"],
                r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
                0,
                false,
            ),
            (
                "jwt",
                &["eyJ"],
                r"\beyJ[0-9A-Za-z_\-]{10,}\.[0-9A-Za-z_\-]{10,}\.[0-9A-Za-z_\-]{10,}",
                0,
                false,
            ),
            (
                "high-entropy-assignment",
                &["=", ":"],
                r#"(?i)\b(?:api_?key|secret|token|password|passwd|auth_?token|bearer|private_?key|access_?key|client_?secret)[a-z0-9_]*\s*[=:]\s*['"]?([A-Za-z0-9+/_\-]{20,}={0,2})['"]?"#,
                1,
                true,
            ),
        ];
        specs
            .iter()
            .map(|(name, prefilters, pattern, group, require_entropy)| Rule {
                name,
                prefilters,
                regex: Regex::new(pattern).expect("static secret regex"),
                group: *group,
                require_entropy: *require_entropy,
            })
            .collect()
    })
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
    for rule in rules() {
        if !rule.prefilters.iter().any(|needle| text.contains(needle)) {
            continue;
        }
        for caps in rule.regex.captures_iter(text) {
            let Some(m) = caps.get(rule.group) else {
                continue;
            };
            if rule.require_entropy && !has_secret_shape(m.as_str()) {
                continue;
            }
            spans.push((m.start(), m.end(), rule.name));
        }
    }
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
        let jwt = format!("{}.{}.{}", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjM0NTY3ODkwIn0", "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c");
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
}
