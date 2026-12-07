// SPDX-License-Identifier: MIT
//! Query parsing, FTS5 MATCH expression builder, 3-stage relaxation
//! (`none` -> `identifiers` -> `or`), and evidence snippet windowing.

use crate::types::{RelaxationStage, MAX_QUERY_CHARS, MAX_QUERY_TERMS};

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "have", "what", "how", "why", "where",
    "when", "was", "were", "are", "not", "but", "you", "your", "our", "can", "did", "does",
    "into", "about", "there", "their", "then", "than", "also", "just", "like", "some", "more",
    "will", "would", "could", "should", "been", "being", "into", "over", "after", "before",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    pub phrases: Vec<String>,
    pub terms: Vec<String>,
}

impl ParsedQuery {
    pub fn is_empty(&self) -> bool {
        self.phrases.is_empty() && self.terms.is_empty()
    }

    pub fn highlight_needles(&self) -> Vec<String> {
        let mut needles: Vec<String> = self
            .phrases
            .iter()
            .chain(self.terms.iter())
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| s.chars().count() >= 2)
            .collect();
        needles.sort_by_key(|s| std::cmp::Reverse(s.len()));
        needles.dedup();
        needles
    }
}

/// Extract quoted phrases and unquoted terms (capped at `MAX_QUERY_CHARS` and
/// `MAX_QUERY_TERMS`).
pub fn parse_query(raw: &str) -> ParsedQuery {
    let bounded: String = raw.trim().chars().take(MAX_QUERY_CHARS).collect();
    let mut phrases = Vec::new();
    let mut terms = Vec::new();
    let mut chars = bounded.chars().peekable();
    let mut total = 0usize;

    while let Some(ch) = chars.next() {
        if total >= MAX_QUERY_TERMS {
            break;
        }
        if ch.is_whitespace() {
            continue;
        }
        if ch == '"' {
            let mut phrase = String::new();
            for next in chars.by_ref() {
                if next == '"' {
                    break;
                }
                phrase.push(next);
            }
            let cleaned = sanitize_fts_phrase(&phrase);
            if cleaned.chars().count() >= 2 {
                phrases.push(cleaned);
                total += 1;
            }
            continue;
        }
        let mut token = String::new();
        token.push(ch);
        while let Some(&peek) = chars.peek() {
            if peek.is_whitespace() || peek == '"' {
                break;
            }
            token.push(chars.next().unwrap());
        }
        let cleaned = sanitize_fts_token(&token);
        if cleaned.chars().count() >= 2 {
            terms.push(cleaned);
            total += 1;
        }
    }
    ParsedQuery { phrases, terms }
}

fn sanitize_fts_phrase(raw: &str) -> String {
    raw.split_whitespace()
        .map(|part| part.replace('"', ""))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn sanitize_fts_token(raw: &str) -> String {
    raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '.')
        .replace('"', "")
}

/// Identifier-like tokens (`snake_case`, `camelCase`, `ALLCAPS`, dotted paths,
/// or tokens containing digits) carry high search selectivity.
pub fn is_identifier_like(token: &str) -> bool {
    if token.contains('_') || token.contains('.') || token.contains('-') {
        return true;
    }
    if token.bytes().any(|b| b.is_ascii_digit()) {
        return true;
    }
    let has_upper = token.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = token.bytes().any(|b| b.is_ascii_lowercase());
    (has_upper && has_lower && token.bytes().skip(1).any(|b| b.is_ascii_uppercase()))
        || (has_upper && !has_lower && token.len() >= 3)
}

fn fts_quote_prefix(token: &str) -> String {
    let escaped = token.replace('"', "\"\"");
    format!("\"{escaped}\"*")
}

fn fts_quote_phrase(phrase: &str) -> String {
    let escaped = phrase.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// Build the SQLite FTS5 `MATCH` expression for a given relaxation stage.
pub fn build_fts_match(parsed: &ParsedQuery, stage: RelaxationStage) -> Option<String> {
    if parsed.is_empty() {
        return None;
    }
    match stage {
        RelaxationStage::None => {
            let mut parts = Vec::new();
            for p in &parsed.phrases {
                parts.push(fts_quote_phrase(p));
            }
            for t in &parsed.terms {
                parts.push(fts_quote_prefix(t));
            }
            (!parts.is_empty()).then(|| parts.join(" AND "))
        }
        RelaxationStage::Identifiers => {
            let idents: Vec<String> = parsed
                .terms
                .iter()
                .filter(|t| is_identifier_like(t))
                .map(|t| fts_quote_prefix(t))
                .collect();
            if idents.is_empty() {
                return None;
            }
            // Only distinct from `None` if fewer clauses than strict stage.
            if parsed.phrases.is_empty() && idents.len() == parsed.terms.len() {
                return None;
            }
            Some(idents.join(" AND "))
        }
        RelaxationStage::Or => {
            let mut parts = Vec::new();
            for p in &parsed.phrases {
                for word in p.split_whitespace() {
                    let clean = sanitize_fts_token(word);
                    if clean.chars().count() >= 3
                        && !STOPWORDS.contains(&clean.to_ascii_lowercase().as_str())
                    {
                        parts.push(fts_quote_prefix(&clean));
                    }
                }
            }
            for t in &parsed.terms {
                if t.chars().count() >= 3
                    && !STOPWORDS.contains(&t.to_ascii_lowercase().as_str())
                {
                    parts.push(fts_quote_prefix(t));
                }
            }
            if parts.is_empty() {
                for t in &parsed.terms {
                    parts.push(fts_quote_prefix(t));
                }
            }
            parts.dedup();
            // OR over a single term adds nothing beyond `None`.
            if parts.len() <= 1 && parsed.phrases.is_empty() {
                return None;
            }
            (!parts.is_empty()).then(|| parts.join(" OR "))
        }
    }
}

/// Extract a compact evidence window around the first matched term in `text`.
pub fn snippet_window(text: &str, needles: &[String], max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= max_chars {
        return collapsed;
    }
    let lower_chars: Vec<String> = chars.iter().map(|c| c.to_lowercase().collect()).collect();
    let lower_full = lower_chars.concat();

    let mut match_char_idx: Option<usize> = None;
    for needle in needles {
        if let Some(byte_pos) = lower_full.find(needle.as_str()) {
            let mut acc = 0usize;
            let mut idx = 0usize;
            while idx < lower_chars.len() && acc < byte_pos {
                acc += lower_chars[idx].len();
                idx += 1;
            }
            match_char_idx = Some(idx);
            break;
        }
    }

    let center = match_char_idx.unwrap_or(0);
    let start = center.saturating_sub(max_chars / 3);
    let end = (start + max_chars).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_phrases_and_terms() {
        let q = parse_query(r#"fix "consent pending" ECONNREFUSED"#);
        assert_eq!(q.phrases, vec!["consent pending"]);
        assert_eq!(q.terms, vec!["fix", "ECONNREFUSED"]);
        assert_eq!(
            build_fts_match(&q, RelaxationStage::None).as_deref(),
            Some(r#""consent pending" AND "fix"* AND "ECONNREFUSED"*"#)
        );
        assert_eq!(
            build_fts_match(&q, RelaxationStage::Identifiers).as_deref(),
            Some(r#""ECONNREFUSED"*"#)
        );
        assert_eq!(
            build_fts_match(&q, RelaxationStage::Or).as_deref(),
            Some(r#""consent"* OR "pending"* OR "fix"* OR "ECONNREFUSED"*"#)
        );
    }

    #[test]
    fn centers_snippet_window_around_match() {
        let long = format!("{} ECONNREFUSED {}", "alpha ".repeat(40), "beta ".repeat(40));
        let win = snippet_window(&long, &["econnrefused".into()], 80);
        assert!(win.contains("ECONNREFUSED"));
        assert!(win.starts_with('…'));
        assert!(win.ends_with('…'));
    }
}
