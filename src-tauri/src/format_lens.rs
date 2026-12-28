// SPDX-License-Identifier: MPL-2.0
//! Local, deterministic Voice Format Lens transformations.
//! Zero network calls, zero LLM latency: pure text rules applied immediately
//! after dictionary/snippet substitution or retroactively via `mini_reformat_last_take`.

use crate::settings::VoiceLens;

/// Applies the requested local Voice Format Lens to `text`.
pub fn apply_lens(text: &str, lens: VoiceLens) -> String {
    match lens {
        VoiceLens::Raw => text.to_owned(),
        VoiceLens::Clean => clean_prose(text, true),
        VoiceLens::Bullets => format_bullets(text),
        VoiceLens::Email => format_email(text),
        VoiceLens::Code => format_code(text),
    }
}

const SPAN_OPEN: char = '\u{E000}';
const SPAN_CLOSE: char = '\u{E001}';

#[derive(Clone, Debug)]
struct ProtectedSpan {
    original: String,
    no_trailing_period: bool,
}

fn make_placeholder(idx: usize) -> String {
    format!("{SPAN_OPEN}{idx}{SPAN_CLOSE}")
}

fn parse_placeholder_index(token: &str) -> Option<usize> {
    let inner = token.strip_prefix(SPAN_OPEN)?.strip_suffix(SPAN_CLOSE)?;
    inner.parse().ok()
}

fn ends_with_no_period_placeholder(text: &str, spans: &[ProtectedSpan]) -> bool {
    let Some(stripped) = text.strip_suffix(SPAN_CLOSE) else {
        return false;
    };
    let Some(open) = stripped.rfind(SPAN_OPEN) else {
        return false;
    };
    stripped[open + SPAN_OPEN.len_utf8()..]
        .parse::<usize>()
        .ok()
        .and_then(|idx| spans.get(idx))
        .is_some_and(|span| span.no_trailing_period)
}

/// Replaces literal URLs, email addresses, file paths, and quoted spans with
/// opaque placeholders so prose rules never split, strip, or recase them.
fn protect_spans(text: &str) -> (String, Vec<ProtectedSpan>) {
    let mut out = String::with_capacity(text.len());
    let mut spans: Vec<ProtectedSpan> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let rest = &text[i..];
        let ch = rest.chars().next().unwrap();

        // 1. Backtick or double-quoted literal spans on the same line.
        if ch == '`' || ch == '"' {
            let after_open = i + ch.len_utf8();
            if let Some(rel_close) = text[after_open..].find(|c| c == ch || c == '\n') {
                let close_idx = after_open + rel_close;
                if text[close_idx..].starts_with(ch) && rel_close > 0 {
                    let end = close_idx + ch.len_utf8();
                    let idx = spans.len();
                    spans.push(ProtectedSpan {
                        original: text[i..end].to_owned(),
                        no_trailing_period: false,
                    });
                    out.push_str(&make_placeholder(idx));
                    i = end;
                    continue;
                }
            }
        }

        // 2. Non-whitespace token inspection at token boundaries (URLs, emails, paths).
        let at_token_start = i == 0
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(|prev| prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '<' | ','));
        if at_token_start && !ch.is_whitespace() {
            let tok_len = rest
                .find(|c: char| c.is_whitespace())
                .unwrap_or(rest.len());
            let raw_tok = &rest[..tok_len];
            if let Some((protected_len, no_trailing_period)) = classify_literal_token(raw_tok) {
                let idx = spans.len();
                spans.push(ProtectedSpan {
                    original: raw_tok[..protected_len].to_owned(),
                    no_trailing_period,
                });
                out.push_str(&make_placeholder(idx));
                i += protected_len;
                continue;
            }
        }

        out.push(ch);
        i += ch.len_utf8();
    }

    (out, spans)
}

fn trim_trailing_sentence_punct(token: &str, trim_question_and_bang: bool) -> usize {
    let mut end = token.len();
    while end > 0 {
        let slice = &token[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' => true,
            '!' | '?' if trim_question_and_bang => true,
            ')' => slice.matches(')').count() > slice.matches('(').count(),
            ']' => slice.matches(']').count() > slice.matches('[').count(),
            '}' => slice.matches('}').count() > slice.matches('{').count(),
            '>' => slice.matches('>').count() > slice.matches('<').count(),
            _ => false,
        };
        if strip {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn classify_literal_token(token: &str) -> Option<(usize, bool)> {
    let lower = token.to_ascii_lowercase();
    // URL: http:// or https://
    if (lower.starts_with("https://") || lower.starts_with("http://")) && token.len() > 8 {
        let len = trim_trailing_sentence_punct(token, false);
        if len > 8 {
            return Some((len, true));
        }
    }

    // Email address: local@automater.ai
    let trimmed_len = trim_trailing_sentence_punct(token, true);
    let candidate = &token[..trimmed_len];
    if let Some((local, domain)) = candidate.split_once('@') {
        if !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            if let Some((host, tld)) = domain.rsplit_once('.') {
                if !host.is_empty() && tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()) {
                    return Some((trimmed_len, false));
                }
            }
        }
    }

    // File paths: Windows (`C:\...`), Unix absolute/relative (`/foo/bar`, `./foo`, `~/foo`),
    // or multi-segment / extension relative paths (`src/bar.rs`, `apps/mini/src`).
    let is_win_path = candidate.len() >= 3
        && candidate.as_bytes()[0].is_ascii_alphabetic()
        && candidate.as_bytes()[1] == b':'
        && candidate.as_bytes()[2] == b'\\';
    let is_unix_prefix_path = (candidate.starts_with('/')
        || candidate.starts_with("./")
        || candidate.starts_with("../")
        || candidate.starts_with("~/"))
        && candidate.len() >= 2
        && candidate[1..].chars().any(|c| c.is_alphanumeric() || c == '_');
    let is_slash_path = if candidate.contains('\\') && candidate.chars().any(char::is_alphanumeric) {
        true
    } else if candidate.contains('/')
        && !candidate.starts_with('/')
        && !candidate.ends_with('/')
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'~'))
    {
        let slash_count = candidate.bytes().filter(|&b| b == b'/').count();
        slash_count >= 2
            || candidate.contains('.')
            || candidate.contains('_')
            || candidate.contains('-')
    } else {
        false
    };
    if (is_win_path || is_unix_prefix_path || is_slash_path) && trimmed_len >= 2 {
        return Some((trimmed_len, false));
    }

    None
}

fn restore_spans(text: &str, spans: &[ProtectedSpan]) -> String {
    if spans.is_empty() || !text.contains(SPAN_OPEN) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(SPAN_OPEN) {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + SPAN_OPEN.len_utf8()..];
        if let Some(close) = after_open.find(SPAN_CLOSE) {
            if let Ok(idx) = after_open[..close].parse::<usize>() {
                if let Some(span) = spans.get(idx) {
                    out.push_str(&span.original);
                    rest = &after_open[close + SPAN_CLOSE.len_utf8()..];
                    continue;
                }
            }
        }
        out.push(SPAN_OPEN);
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn clean_prose(text: &str, add_terminal_period: bool) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (protected, spans) = protect_spans(trimmed);
    let cleaned = clean_prose_protected(&protected, &spans, add_terminal_period);
    if cleaned.trim().is_empty() {
        return trimmed.to_owned();
    }
    restore_spans(&cleaned, &spans)
}

fn clean_prose_protected(
    protected: &str,
    spans: &[ProtectedSpan],
    add_terminal_period: bool,
) -> String {
    let trimmed = protected.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let corrected = apply_self_corrections(trimmed);
    let no_fillers = strip_fillers(&corrected);
    let deduped = dedup_repeated_words(&no_fillers);
    let normalized = normalize_spacing_and_punctuation(&deduped);
    if normalized.trim().is_empty() {
        return trimmed.to_owned();
    }
    capitalize_and_punctuate(&normalized, spans, add_terminal_period)
}

/// Handles spoken self-corrections like `"wait no, X"` and `"scratch that, X"`
/// by discarding the current incomplete sentence/clause before the marker.
fn apply_self_corrections(text: &str) -> String {
    const MARKERS: [&str; 2] = ["scratch that", "wait no"];
    let mut current = text.to_owned();
    loop {
        let lower = current.to_ascii_lowercase();
        let found = MARKERS
            .iter()
            .filter_map(|marker| find_word_phrase(&lower, marker).map(|pos| (pos, marker.len())))
            .min_by_key(|(pos, _)| *pos);
        let Some((pos, len)) = found else {
            break;
        };
        let before = &current[..pos];
        // Trim trailing whitespace and an immediately preceding terminator/comma
        // so `"Wrong sentence. Scratch that, right sentence"` discards `"Wrong sentence."`.
        let mut trimmed_before = before.trim_end();
        if let Some(last) = trimmed_before.chars().last() {
            if matches!(last, ',' | ';' | ':' | '-' | '.' | '!' | '?') {
                trimmed_before = trimmed_before[..trimmed_before.len() - last.len_utf8()].trim_end();
            }
        }
        let keep_prefix = match trimmed_before.rfind(|c| matches!(c, '.' | '!' | '?' | '\n')) {
            Some(boundary) => {
                let end = boundary + trimmed_before[boundary..].chars().next().map_or(1, char::len_utf8);
                trimmed_before[..end].to_owned()
            }
            None => String::new(),
        };

        let mut rest = &current[pos + len..];
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '.'));

        let mut rebuilt = keep_prefix;
        if !rebuilt.is_empty() && !rest.is_empty() && !rebuilt.ends_with('\n') {
            rebuilt.push(' ');
        }
        rebuilt.push_str(rest);
        current = rebuilt;
    }
    current
}

fn find_word_phrase(haystack_lower: &str, needle: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = haystack_lower[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = start == 0
            || !haystack_lower[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let right_ok = end == haystack_lower.len()
            || !haystack_lower[end..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
        if left_ok && right_ok {
            return Some(start);
        }
        offset = start + 1;
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Punct(char),
    Space,
    Newline,
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == SPAN_OPEN {
            let mut word = String::new();
            word.push(ch);
            for next in chars.by_ref() {
                word.push(next);
                if next == SPAN_CLOSE {
                    break;
                }
            }
            tokens.push(Token::Word(word));
        } else if ch == '\n' {
            tokens.push(Token::Newline);
        } else if ch == '\r' {
            continue;
        } else if ch.is_whitespace() {
            if !matches!(tokens.last(), Some(Token::Space | Token::Newline)) {
                tokens.push(Token::Space);
            }
        } else if ch.is_alphanumeric() {
            let mut word = String::new();
            word.push(ch);
            while let Some(&next) = chars.peek() {
                if next.is_alphanumeric() || next == '\'' || next == '’' {
                    word.push(chars.next().unwrap());
                } else if next == '-' {
                    // Keep hyphenated compounds like `uh-huh` or `well-known` together.
                    let mut lookahead = chars.clone();
                    lookahead.next();
                    if lookahead.peek().is_some_and(|c| c.is_alphanumeric()) {
                        word.push(chars.next().unwrap());
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            tokens.push(Token::Word(word));
        } else {
            tokens.push(Token::Punct(ch));
        }
    }
    tokens
}

fn render_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for tok in tokens {
        match tok {
            Token::Word(w) => out.push_str(w),
            Token::Punct(c) => out.push(*c),
            Token::Space => out.push(' '),
            Token::Newline => out.push('\n'),
        }
    }
    out
}

fn is_single_filler(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "um" | "uh" | "er" | "ah" | "umm" | "uhh" | "uhm" | "erm"
    )
}

fn strip_fillers(text: &str) -> String {
    let tokens = tokenize(text);
    let mut out: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        // Two-word filler `"you know"` ONLY when clearly parenthetical / pause-delimited
        // (e.g. `, you know,`, `^you know,`, `, you know.`). Never strip meaningful prose
        // such as `"Do you know why?"` or `"if you know"`.
        let is_you_know_words = matches!(&tokens[i], Token::Word(w) if w.eq_ignore_ascii_case("you"))
            && matches!(tokens.get(i + 1), Some(Token::Space))
            && matches!(tokens.get(i + 2), Some(Token::Word(w)) if w.eq_ignore_ascii_case("know"));
        let is_parenthetical_you_know = if is_you_know_words {
            let prev_non_space = out.iter().rev().find(|tok| !matches!(tok, Token::Space));
            let after_comma = matches!(prev_non_space, Some(Token::Punct(',')));
            let at_clause_start = prev_non_space.is_none()
                || matches!(
                    prev_non_space,
                    Some(Token::Newline | Token::Punct('.' | '!' | '?' | ';' | ':'))
                );
            let mut after = i + 3;
            while matches!(tokens.get(after), Some(Token::Space)) {
                after += 1;
            }
            let before_comma_or_ellipsis = matches!(tokens.get(after), Some(Token::Punct(',')))
                || (matches!(tokens.get(after), Some(Token::Punct('.')))
                    && matches!(tokens.get(after + 1), Some(Token::Punct('.'))));
            let at_clause_end = tokens.get(after).is_none()
                || matches!(
                    tokens.get(after),
                    Some(Token::Newline | Token::Punct('.' | '!' | '?' | ';'))
                );
            (after_comma && (before_comma_or_ellipsis || at_clause_end))
                || (at_clause_start && before_comma_or_ellipsis)
        } else {
            false
        };
        let skip_len = if is_parenthetical_you_know {
            3
        } else if matches!(&tokens[i], Token::Word(w) if is_single_filler(w)) {
            1
        } else {
            0
        };

        if skip_len > 0 {
            // Check if preceded by a comma (ignoring spaces) and/or followed by a comma/ellipsis.
            let prev_comma_idx = {
                let mut idx = out.len();
                while idx > 0 && matches!(out[idx - 1], Token::Space) {
                    idx -= 1;
                }
                (idx > 0 && matches!(out[idx - 1], Token::Punct(','))).then(|| idx - 1)
            };
            let mut next = i + skip_len;
            while matches!(tokens.get(next), Some(Token::Space)) {
                next += 1;
            }
            let mut had_trailing_comma_or_dots = false;
            if matches!(tokens.get(next), Some(Token::Punct(','))) {
                next += 1;
                had_trailing_comma_or_dots = true;
            } else if matches!(tokens.get(next), Some(Token::Punct('.')))
                && matches!(tokens.get(next + 1), Some(Token::Punct('.')))
            {
                // Ellipsis hesitation like `"uh... wait"`
                while matches!(tokens.get(next), Some(Token::Punct('.'))) {
                    next += 1;
                }
                had_trailing_comma_or_dots = true;
            }
            if had_trailing_comma_or_dots {
                if let Some(comma_idx) = prev_comma_idx {
                    out.truncate(comma_idx);
                }
            } else if let Some(comma_idx) = prev_comma_idx {
                // Filler right before sentence terminator: `"foo, um."` -> `"foo."`
                if matches!(tokens.get(next), Some(Token::Punct('.' | '!' | '?' | ';'))) || next >= tokens.len() {
                    out.truncate(comma_idx);
                }
            }
            // Keep a single separating space if both sides are words.
            while matches!(out.last(), Some(Token::Space)) {
                out.pop();
            }
            if !out.is_empty()
                && !matches!(out.last(), Some(Token::Newline))
                && matches!(tokens.get(next), Some(Token::Word(_)))
            {
                out.push(Token::Space);
            }
            i = next;
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    render_tokens(&out)
}

fn dedup_repeated_words(text: &str) -> String {
    let tokens = tokenize(text);
    let mut out: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if let Token::Word(ref word) = tokens[i] {
            let is_alpha_word = parse_placeholder_index(word).is_none()
                && word.chars().any(char::is_alphabetic);
            out.push(tokens[i].clone());
            i += 1;
            if is_alpha_word {
                while i + 1 < tokens.len()
                    && matches!(tokens[i], Token::Space)
                    && matches!(&tokens[i + 1], Token::Word(next) if next.eq_ignore_ascii_case(word))
                {
                    i += 2;
                }
            }
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    render_tokens(&out)
}

fn normalize_spacing_and_punctuation(text: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        let mut line = String::with_capacity(raw_line.len());
        let mut prev_space = true;
        let chars: Vec<char> = raw_line.chars().collect();
        for (idx, &ch) in chars.iter().enumerate() {
            if ch.is_whitespace() {
                if !prev_space {
                    line.push(' ');
                    prev_space = true;
                }
                continue;
            }
            if matches!(ch, ',' | '.' | '!' | '?' | ';' | ':') {
                if line.ends_with(' ') {
                    line.pop();
                }
                // Avoid duplicate commas or comma right before period.
                if ch == ',' && line.ends_with(',') {
                    continue;
                }
                if matches!(ch, '.' | '!' | '?') && line.ends_with(',') {
                    line.pop();
                }
                line.push(ch);
                prev_space = false;
                // Ensure a space after punctuation when followed by a word,
                // unless this looks like a decimal (`3.14`), time (`10:30`),
                // URL (`https://`), or filename (`bar.rs`).
                let next = chars.get(idx + 1).copied();
                let prev = idx.checked_sub(1).and_then(|p| chars.get(p).copied());
                let keep_tight = match ch {
                    '.' => prev.is_some_and(|p| p.is_ascii_alphanumeric())
                        && next.is_some_and(|n| n.is_ascii_alphanumeric()),
                    ':' => next == Some('/') || (prev.is_some_and(|p| p.is_ascii_digit()) && next.is_some_and(|n| n.is_ascii_digit())),
                    _ => false,
                };
                if !keep_tight && next.is_some_and(|n| n.is_alphabetic()) {
                    line.push(' ');
                    prev_space = true;
                }
                continue;
            }
            line.push(ch);
            prev_space = false;
        }
        let cleaned = line.trim().trim_start_matches(',').trim();
        lines.push(cleaned.to_owned());
    }
    // Preserve intentional blank lines (max 1 consecutive empty line).
    let mut compact: Vec<String> = Vec::with_capacity(lines.len());
    for line in lines {
        if line.is_empty() {
            if compact.last().is_some_and(|prev| !prev.is_empty()) {
                compact.push(String::new());
            }
        } else {
            compact.push(line);
        }
    }
    while compact.last().is_some_and(String::is_empty) {
        compact.pop();
    }
    compact.join("\n")
}

fn capitalize_and_punctuate(
    text: &str,
    spans: &[ProtectedSpan],
    add_terminal_period: bool,
) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len() + 1);
    let mut cap_next = true;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == SPAN_OPEN {
            out.push(ch);
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                out.push(c);
                i += 1;
                if c == SPAN_CLOSE {
                    break;
                }
            }
            cap_next = false;
            continue;
        }
        if ch == '\n' {
            out.push(ch);
            cap_next = true;
            i += 1;
            continue;
        }
        if matches!(ch, '.' | '!' | '?') {
            out.push(ch);
            if chars.get(i + 1).is_none_or(|n| n.is_whitespace()) {
                cap_next = true;
            }
            i += 1;
            continue;
        }
        // Capitalize standalone English pronoun `"i"` and contractions (`"i'm"`, `"i'll"`, etc.).
        if ch == 'i' {
            let left_ok = i == 0 || !chars[i - 1].is_alphanumeric();
            let right = chars.get(i + 1).copied();
            let is_pronoun = left_ok
                && match right {
                    None => true,
                    Some(r) if !r.is_alphanumeric() && r != '\'' && r != '’' => true,
                    Some('\'' | '’') => {
                        let tail: String = chars[i + 2..]
                            .iter()
                            .take_while(|c| c.is_alphabetic())
                            .map(|c| c.to_ascii_lowercase())
                            .collect();
                        matches!(tail.as_str(), "m" | "ll" | "ve" | "d")
                    }
                    _ => false,
                };
            if is_pronoun {
                out.push('I');
                cap_next = false;
                i += 1;
                continue;
            }
        }
        if cap_next && ch.is_alphabetic() {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            cap_next = false;
        } else {
            out.push(ch);
            if ch.is_alphanumeric() {
                cap_next = false;
            }
        }
        i += 1;
    }
    if add_terminal_period
        && !out.is_empty()
        && !ends_with_no_period_placeholder(&out, spans)
        && !out
            .chars()
            .last()
            .is_some_and(|c| matches!(c, '.' | '!' | '?' | ':' | ';' | '"' | '\'' | ')' | ']'))
    {
        out.push('.');
    }
    out
}

fn strip_bullet_marker(item: &str) -> &str {
    let mut cur = item.trim();
    loop {
        if let Some(rest) = cur.strip_prefix("- ").or_else(|| cur.strip_prefix("-\t")) {
            cur = rest.trim_start();
        } else if let Some(rest) = cur.strip_prefix("* ").or_else(|| cur.strip_prefix("*\t")) {
            cur = rest.trim_start();
        } else if let Some(rest) = cur.strip_prefix('•') {
            cur = rest.trim_start();
        } else {
            break;
        }
    }
    cur
}

fn format_bullets(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (protected, spans) = protect_spans(trimmed);
    let cleaned = clean_prose_protected(&protected, &spans, false);
    if cleaned.is_empty() {
        return String::new();
    }
    let mut items: Vec<String> = Vec::new();
    for line in cleaned.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        for part in split_sentences_and_semicolons(line) {
            if !part.is_empty() {
                items.push(part);
            }
        }
    }
    // If the utterance was a single run-on sentence with comma clauses, split those into bullets.
    if items.len() == 1 {
        let single = &items[0];
        let clause_parts = split_spoken_clauses(single);
        if clause_parts.len() >= 2 {
            items = clause_parts;
        }
    }
    let bullets = items
        .into_iter()
        .filter_map(|item| {
            let trimmed = strip_bullet_marker(&item)
                .trim_end_matches(|c: char| matches!(c, ',' | ';'));
            if trimmed.is_empty() {
                return None;
            }
            let bullet_body = capitalize_first_char(trimmed);
            Some(format!("- {bullet_body}"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    restore_spans(&bullets, &spans)
}

fn split_sentences_and_semicolons(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = line.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        let next_ws = chars.get(idx + 1).is_none_or(|c| c.is_whitespace());
        if matches!(ch, '.' | '!' | '?' | ';') && next_ws {
            if matches!(ch, '!' | '?') {
                cur.push(ch);
            }
            let piece = cur.trim().to_owned();
            if !piece.is_empty() {
                parts.push(piece);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let rest = cur.trim().to_owned();
    if !rest.is_empty() {
        parts.push(rest);
    }
    parts
}

fn split_spoken_clauses(text: &str) -> Vec<String> {
    // Prefer explicit list connectors first.
    let lowered = text.to_ascii_lowercase();
    for sep in [", and then ", ", also ", ", then ", ", next ", ", finally "] {
        if lowered.contains(sep) {
            let mut out = Vec::new();
            let mut start = 0;
            while let Some(rel) = lowered[start..].find(sep) {
                let piece = text[start..start + rel].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                start += rel + sep.len();
            }
            let tail = text[start..].trim();
            if !tail.is_empty() {
                out.push(tail.to_owned());
            }
            if out.len() >= 2 {
                return out;
            }
        }
    }
    // Otherwise split comma-separated list clauses (`"fix auth, update docs, ship build"`).
    let comma_parts: Vec<String> = text
        .split(',')
        .map(|part| {
            let p = part.trim();
            p.strip_prefix("and ")
                .or_else(|| p.strip_prefix("And "))
                .unwrap_or(p)
                .trim()
                .to_owned()
        })
        .filter(|p| !p.is_empty())
        .collect();
    if comma_parts.len() >= 3
        || (comma_parts.len() == 2 && comma_parts.iter().all(|p| p.split_whitespace().count() >= 2))
    {
        return comma_parts;
    }
    vec![text.to_owned()]
}

fn capitalize_first_char(s: &str) -> String {
    if s.starts_with(SPAN_OPEN) {
        return s.to_owned();
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    for upper in first.to_uppercase() {
        out.push(upper);
    }
    out.push_str(chars.as_str());
    out
}

fn format_email(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (protected, spans) = protect_spans(trimmed);
    let cleaned = clean_prose_protected(&protected, &spans, true);
    if cleaned.is_empty() {
        return String::new();
    }
    let (greeting, after_greeting) = split_email_greeting(&cleaned);
    let (body, signoff) = split_email_signoff(after_greeting);

    let mut sections: Vec<String> = Vec::new();
    if let Some(g) = greeting {
        sections.push(g);
    }
    let body = body.trim();
    if !body.is_empty() {
        sections.push(capitalize_and_punctuate(body, &spans, true));
    }
    if let Some(s) = signoff {
        sections.push(s);
    }
    restore_spans(&sections.join("\n\n"), &spans)
}

fn split_email_greeting(text: &str) -> (Option<String>, &str) {
    let lower = text.to_ascii_lowercase();
    for phrase in ["good morning", "good afternoon", "good evening"] {
        if lower.starts_with(phrase) {
            let after = &text[phrase.len()..];
            if after.is_empty() {
                return (None, text);
            }
            if let Some((greet, rest)) = consume_greeting_tail(text, phrase.len()) {
                return (Some(greet), rest);
            }
        }
    }
    for prefix in ["hi ", "hello ", "hey ", "dear "] {
        if lower.starts_with(prefix) {
            if let Some((greet, rest)) = consume_greeting_tail(text, prefix.len()) {
                return (Some(greet), rest);
            }
        }
    }
    (None, text)
}

fn consume_greeting_tail(text: &str, after_prefix: usize) -> Option<(String, &str)> {
    let tail = &text[after_prefix..];
    // Look for an explicit comma, exclamation, period, or newline within the first 40 bytes.
    let search_window = tail
        .char_indices()
        .take_while(|(i, _)| *i <= 40)
        .find(|(_, c)| matches!(c, ',' | '!' | '.' | '\n'));
    if let Some((rel, punct)) = search_window {
        let name_part = tail[..rel].trim();
        let word_count = name_part.split_whitespace().count();
        if word_count <= 3 {
            let greet_raw = text[..after_prefix + rel].trim();
            let rest = tail[rel + punct.len_utf8()..].trim_start();
            if !rest.is_empty() {
                let end_char = if punct == '!' { '!' } else { ',' };
                return Some((format!("{}{end_char}", capitalize_first_char(greet_raw)), rest));
            }
        }
    }
    // Or a single capitalized/spoken first name followed by body: `"Hi Sarah just following up..."`
    let mut parts = tail.splitn(2, char::is_whitespace);
    let first_word = parts.next()?.trim();
    let rest = parts.next()?.trim();
    let clean_name = first_word.trim_end_matches(|c: char| matches!(c, ',' | '.' | '!'));
    if !clean_name.is_empty()
        && clean_name.chars().all(|c| c.is_alphabetic() || c == '-' || c == '\'')
        && !rest.is_empty()
        && !matches!(
            clean_name.to_ascii_lowercase().as_str(),
            "there" | "i" | "we" | "you" | "it" | "this" | "that"
        )
    {
        let greet_raw = format!("{}{}", &text[..after_prefix], clean_name);
        return Some((format!("{},", capitalize_first_char(greet_raw.trim())), rest));
    }
    None
}

fn split_email_signoff(text: &str) -> (&str, Option<String>) {
    const SIGNOFFS: [&str; 10] = [
        "best regards",
        "warm regards",
        "kind regards",
        "thank you",
        "talk soon",
        "sincerely",
        "regards",
        "thanks",
        "cheers",
        "best",
    ];
    let lower = text.to_ascii_lowercase();
    for phrase in SIGNOFFS {
        // Find the last word-bounded occurrence near the end of the text.
        let mut search_end = lower.len();
        while let Some(pos) = lower[..search_end].rfind(phrase) {
            let left_ok = pos == 0
                || !lower[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            let after_pos = pos + phrase.len();
            let right_ok = after_pos == lower.len()
                || !lower[after_pos..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric);
            if left_ok && right_ok {
                let before_trimmed = text[..pos].trim_end_matches([' ', '\t']);
                let prev_char = before_trimmed.chars().next_back();
                let strong_boundary = matches!(prev_char, Some('.' | '!' | '?' | '\n' | ';'));
                let comma_boundary = prev_char == Some(',');
                let raw_after = &text[after_pos..];
                let after_ws = raw_after.trim_start_matches([' ', '\t']);
                let has_explicit_punct_after = after_ws.is_empty()
                    || after_ws.starts_with(|c| matches!(c, ',' | '!' | '.' | '\n'));

                let tail = raw_after
                    .trim_start_matches(|c: char| matches!(c, ',' | '.' | '!' | ' ' | '\t' | '\n'));
                let tail_clean = tail.trim_end_matches('.');
                let tail_words = tail_clean.split_whitespace().count();

                // Require explicit grammatical sign-off boundaries so mid-sentence phrases
                // like `"choose the best option"` are never mistaken for email closings.
                let boundary_ok = match phrase {
                    "best regards" | "warm regards" | "kind regards" | "talk soon" => {
                        strong_boundary || comma_boundary
                    }
                    "best" => (strong_boundary || comma_boundary) && has_explicit_punct_after,
                    "thank you" => {
                        strong_boundary && (has_explicit_punct_after || tail_words <= 2)
                    }
                    _ => strong_boundary || (comma_boundary && has_explicit_punct_after),
                };

                let body = before_trimmed.trim_end_matches(',').trim_end();
                if boundary_ok && !body.is_empty() && tail_words <= 3 {
                    let sign_label = capitalize_first_char(phrase);
                    let formatted = if tail_clean.is_empty() {
                        format!("{sign_label},")
                    } else {
                        format!("{sign_label},\n{}", capitalize_first_char(tail_clean))
                    };
                    return (body, Some(formatted));
                }
            }
            if pos == 0 {
                break;
            }
            search_end = pos;
        }
    }
    (text, None)
}

#[derive(Clone, Copy)]
enum CaseStyle {
    Camel,
    Pascal,
    Snake,
    Kebab,
    Constant,
}

fn format_code(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let is_multiline = normalized.contains('\n');
    if !is_multiline && !normalized.starts_with("  ") && !normalized.starts_with('\t') {
        let trimmed = normalized.trim();
        let converted = convert_spoken_casing_line(trimmed);
        return if looks_like_source_code_line(&converted) {
            converted
        } else {
            wrap_code_tokens(&converted)
        };
    }

    normalized
        .split('\n')
        .map(|raw_line| {
            let trimmed_end = raw_line.trim_end_matches([' ', '\t']);
            if trimmed_end.is_empty() {
                return String::new();
            }
            let indent_len = trimmed_end.len() - trimmed_end.trim_start_matches([' ', '\t']).len();
            let indent = &trimmed_end[..indent_len];
            let body = &trimmed_end[indent_len..];
            let converted = convert_spoken_casing_line(body);
            if !indent.is_empty() || is_multiline && looks_like_source_code_line(&converted) {
                format!("{indent}{converted}")
            } else {
                format!("{indent}{}", wrap_code_tokens(&converted))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_spoken_casing_trigger(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "camel case",
        "pascal case",
        "snake case",
        "kebab case",
        "constant case",
        "screaming snake case",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn looks_like_source_code_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('{')
        || trimmed.contains('}')
        || trimmed.contains("=>")
        || trimmed.contains("::")
        || trimmed.contains(" = ")
        || trimmed.ends_with(';')
        || trimmed.starts_with("fn ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("let ")
        || trimmed.starts_with("const ")
        || trimmed.starts_with("def ")
        || trimmed.starts_with("class ")
        || trimmed.starts_with("return ")
}

fn convert_spoken_casing_line(text: &str) -> String {
    if !has_spoken_casing_trigger(text) {
        return text.to_owned();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let style = match (
            words.get(i).map(|w| w.to_ascii_lowercase()),
            words.get(i + 1).map(|w| w.to_ascii_lowercase()),
            words.get(i + 2).map(|w| w.to_ascii_lowercase()),
        ) {
            (Some(a), Some(b), Some(c)) if a == "screaming" && b == "snake" && c == "case" => {
                Some((CaseStyle::Constant, 3))
            }
            (Some(a), Some(b), _) if a == "camel" && b == "case" => Some((CaseStyle::Camel, 2)),
            (Some(a), Some(b), _) if a == "pascal" && b == "case" => Some((CaseStyle::Pascal, 2)),
            (Some(a), Some(b), _) if a == "snake" && b == "case" => Some((CaseStyle::Snake, 2)),
            (Some(a), Some(b), _) if a == "kebab" && b == "case" => Some((CaseStyle::Kebab, 2)),
            (Some(a), Some(b), _) if a == "constant" && b == "case" => Some((CaseStyle::Constant, 2)),
            _ => None,
        };

        let Some((style, skip)) = style else {
            out.push(words[i].to_owned());
            i += 1;
            continue;
        };

        let mut parts: Vec<String> = Vec::new();
        let mut trailing = String::new();
        let mut j = i + skip;
        while j < words.len() {
            // Stop before another spoken casing trigger.
            if matches!(
                (
                    words.get(j).map(|w| w.to_ascii_lowercase()),
                    words.get(j + 1).map(|w| w.to_ascii_lowercase()),
                ),
                (Some(a), Some(b))
                    if b == "case"
                        && matches!(a.as_str(), "camel" | "pascal" | "snake" | "kebab" | "constant")
            ) {
                break;
            }
            let raw = words[j];
            let core = raw.trim_end_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '?' | '!' | ')' | ']'));
            let trail = &raw[core.len()..];
            if core.is_empty() || !core.chars().all(|c| c.is_ascii_alphanumeric()) {
                break;
            }
            if !parts.is_empty() && is_code_clause_break(core) {
                break;
            }
            parts.push(core.to_ascii_lowercase());
            j += 1;
            if !trail.is_empty() {
                trailing = trail.to_owned();
                break;
            }
        }

        if parts.is_empty() {
            out.push(words[i].to_owned());
            i += 1;
            continue;
        }

        let ident = match style {
            CaseStyle::Camel => {
                let mut s = parts[0].clone();
                for p in &parts[1..] {
                    s.push_str(&capitalize_first_char(p));
                }
                s
            }
            CaseStyle::Pascal => parts.iter().map(|p| capitalize_first_char(p)).collect(),
            CaseStyle::Snake => parts.join("_"),
            CaseStyle::Kebab => parts.join("-"),
            CaseStyle::Constant => parts
                .iter()
                .map(|p| p.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join("_"),
        };
        out.push(format!("{ident}{trailing}"));
        i = j;
    }
    out.join(" ")
}

fn is_code_clause_break(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "in" | "to"
            | "from"
            | "with"
            | "for"
            | "on"
            | "at"
            | "by"
            | "and"
            | "or"
            | "is"
            | "are"
            | "was"
            | "were"
            | "should"
            | "into"
            | "then"
            | "that"
            | "this"
            | "which"
            | "where"
            | "when"
            | "inside"
            | "called"
            | "named"
            | "returns"
            | "equals"
            | "please"
    )
}

fn wrap_code_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut in_ticks = false;
    let mut segment = String::new();
    for ch in text.chars() {
        if ch == '`' {
            if !in_ticks {
                out.push_str(&wrap_plain_segment(&segment));
                segment.clear();
            } else {
                out.push_str(&segment);
                segment.clear();
            }
            out.push('`');
            in_ticks = !in_ticks;
        } else {
            segment.push(ch);
        }
    }
    if !segment.is_empty() {
        if in_ticks {
            out.push_str(&segment);
        } else {
            out.push_str(&wrap_plain_segment(&segment));
        }
    }
    out
}

fn wrap_plain_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len() + 8);
    let mut chars = segment.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch.is_whitespace() {
            out.push(ch);
            continue;
        }
        let mut end = start + ch.len_utf8();
        while let Some(&(idx, next)) = chars.peek() {
            if next.is_whitespace() {
                break;
            }
            end = idx + next.len_utf8();
            chars.next();
        }
        let token = &segment[start..end];
        let lead_len = token
            .bytes()
            .take_while(|b| matches!(b, b'(' | b'[' | b'{' | b'"' | b'\''))
            .count();
        let rest = &token[lead_len..];
        let trail_len = rest
            .bytes()
            .rev()
            .take_while(|b| matches!(b, b'.' | b',' | b';' | b':' | b'?' | b'!' | b')' | b']' | b'}' | b'"' | b'\''))
            .count();
        let core_end = rest.len().saturating_sub(trail_len);
        let core = &rest[..core_end];
        let lead = &token[..lead_len];
        let trail = &rest[core_end..];
        if should_wrap_code_token(core) {
            out.push_str(lead);
            out.push('`');
            out.push_str(core);
            out.push('`');
            out.push_str(trail);
        } else {
            out.push_str(token);
        }
    }
    out
}

fn should_wrap_code_token(core: &str) -> bool {
    if core.is_empty() || core.starts_with("http://") || core.starts_with("https://") {
        return false;
    }
    // CLI flags like `--foo`, `--no-cache`, `--features=official`
    if let Some(flag) = core.strip_prefix("--") {
        return !flag.is_empty()
            && flag.as_bytes()[0].is_ascii_alphanumeric()
            && flag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='));
    }
    // Recognizable source / config filenames like `bar.rs`, `src/ipc.ts`, `package.json`
    if let Some((stem, ext)) = core.rsplit_once('.') {
        if !stem.is_empty()
            && stem.bytes().any(|b| b.is_ascii_alphanumeric())
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/' | b'\\' | b'.'))
            && matches!(
                ext.to_ascii_lowercase().as_str(),
                "rs" | "ts" | "tsx" | "js" | "jsx" | "css" | "json" | "md" | "toml" | "py" | "yml" | "yaml"
            )
        {
            return true;
        }
    }
    // `snake_case` identifiers like `voice_lens`, `foo_bar`
    if core.contains('_')
        && !core.starts_with('_')
        && !core.ends_with('_')
        && core.as_bytes()[0].is_ascii_lowercase()
        && core
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_lens_returns_verbatim_text() {
        let input = "  um, the the foo_bar  ";
        assert_eq!(apply_lens(input, VoiceLens::Raw), input);
    }

    #[test]
    fn clean_lens_strips_fillers_dedups_words_handles_self_corrections_and_punctuates() {
        assert_eq!(
            apply_lens("um, i think, you know, the the build is uh ready", VoiceLens::Clean),
            "I think the build is ready."
        );
        assert_eq!(
            apply_lens("send it monday, wait no, send it tuesday", VoiceLens::Clean),
            "Send it tuesday."
        );
        assert_eq!(
            apply_lens("First point is good. Wrong idea. Scratch that, ship it Friday", VoiceLens::Clean),
            "First point is good. Ship it Friday."
        );
        // Never mangles real words containing filler substrings.
        assert_eq!(
            apply_lens("the umbrella ahead had an error in summer", VoiceLens::Clean),
            "The umbrella ahead had an error in summer."
        );
    }

    #[test]
    fn bullets_lens_splits_sentences_and_clauses_into_markdown_list() {
        assert_eq!(
            apply_lens("um ship the build. update the tests. notify the team", VoiceLens::Bullets),
            "- Ship the build\n- Update the tests\n- Notify the team"
        );
        assert_eq!(
            apply_lens("fix auth, update docs, and ship release", VoiceLens::Bullets),
            "- Fix auth\n- Update docs\n- Ship release"
        );
    }

    #[test]
    fn email_lens_formats_greeting_body_and_signoff() {
        assert_eq!(
            apply_lens("hi sarah, um the build is ready for review. thanks alex", VoiceLens::Email),
            "Hi sarah,\n\nThe build is ready for review.\n\nThanks,\nAlex"
        );
        assert_eq!(
            apply_lens("hello team, we shipped the update today. best regards", VoiceLens::Email),
            "Hello team,\n\nWe shipped the update today.\n\nBest regards,"
        );
    }

    #[test]
    fn code_lens_converts_spoken_casing_and_wraps_code_tokens() {
        assert_eq!(apply_lens("camel case foo bar", VoiceLens::Code), "fooBar");
        assert_eq!(apply_lens("snake case foo bar", VoiceLens::Code), "`foo_bar`");
        assert_eq!(apply_lens("kebab case foo bar", VoiceLens::Code), "foo-bar");
        assert_eq!(apply_lens("constant case foo bar", VoiceLens::Code), "FOO_BAR");
        assert_eq!(
            apply_lens("open bar.rs and pass --release for voice_lens.", VoiceLens::Code),
            "open `bar.rs` and pass `--release` for `voice_lens`."
        );
        // Already backticked tokens are never double-wrapped.
        assert_eq!(
            apply_lens("check `settings.rs` and ipc.ts", VoiceLens::Code),
            "check `settings.rs` and `ipc.ts`"
        );
    }

    #[test]
    fn astra_audit_regressions_are_preserved_across_all_lenses() {
        // 1. Clean: meaningful "you know" is never stripped.
        assert_eq!(apply_lens("Do you know why?", VoiceLens::Clean), "Do you know why?");
        assert_eq!(
            apply_lens("if you know the answer let me know", VoiceLens::Clean),
            "If you know the answer let me know."
        );

        // 2. Clean: URLs, emails, paths, and quoted spans are protected verbatim.
        assert_eq!(
            apply_lens("https://ex.test/a?x=1", VoiceLens::Clean),
            "https://ex.test/a?x=1"
        );
        assert_eq!(
            apply_lens(
                "um send https://ex.test/a?x=1 and alice@automater.ai from src/bar.rs and \"um, you know\"",
                VoiceLens::Clean
            ),
            "Send https://ex.test/a?x=1 and alice@automater.ai from src/bar.rs and \"um, you know\"."
        );

        // 3. Bullets: negative numbers keep their minus sign.
        assert_eq!(apply_lens("-5", VoiceLens::Bullets), "- -5");
        assert_eq!(apply_lens("-3.14", VoiceLens::Bullets), "- -3.14");
        assert_eq!(apply_lens("- existing item", VoiceLens::Bullets), "- Existing item");

        // 4. Email: mid-sentence "best option" is never split into a sign-off.
        assert_eq!(
            apply_lens("please choose the best option", VoiceLens::Email),
            "Please choose the best option."
        );
        assert_eq!(
            apply_lens("Hi Sarah, please choose the best option. Best, Alex", VoiceLens::Email),
            "Hi Sarah,\n\nPlease choose the best option.\n\nBest,\nAlex"
        );

        // 5. Code: multiline code preserves newlines and leading indentation verbatim.
        let multiline = "fn main() {\n    let total_count = 1;\n    if total_count > 0 {\n        println!(\"{total_count}\");\n    }\n}";
        assert_eq!(apply_lens(multiline, VoiceLens::Code), multiline);

        // 6. Clean: filler-only input never produces an empty string.
        assert_eq!(apply_lens("um", VoiceLens::Clean), "um");
        assert_eq!(apply_lens("  uh, um  ", VoiceLens::Clean), "uh, um");
    }

    #[test]
    fn format_lenses_are_idempotent_and_unicode_safe() {
        let cases = [
            (VoiceLens::Raw, "café — naïve 🚀"),
            (VoiceLens::Clean, "um, café naïve, you know, https://ex.test/q?a=1"),
            (VoiceLens::Clean, "Do you know why?"),
            (VoiceLens::Clean, "um"),
            (VoiceLens::Bullets, "-5"),
            (VoiceLens::Bullets, "Ship café build. Update naïve tests."),
            (VoiceLens::Email, "Hi Sarah, we shipped café v2. Best regards, Alex"),
            (VoiceLens::Email, "Please choose the best option."),
            (VoiceLens::Code, "fn café() {\n    let x = 1;\n}"),
            (VoiceLens::Code, "open bar.rs and pass --release for voice_lens."),
        ];
        for (lens, input) in cases {
            let once = apply_lens(input, lens);
            let twice = apply_lens(&once, lens);
            assert_eq!(once, twice, "not idempotent for {lens:?} on {input:?}");
        }
    }
}
