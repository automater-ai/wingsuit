// SPDX-License-Identifier: MPL-2.0
//! Local, atomic dictionary and one-pass phrase matching.

use crate::settings;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};
use automater_std::grapheme::UnicodeSegmentation;

const MAX_ENTRY_BYTES: usize = 4096;
const MAX_ENTRIES: usize = 2_000;
/// Aggregate output cap for spoken snippet expansion (matches paste's 16 KiB limit).
pub const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnippetWarning {
    ClipboardUnavailable,
    Oversized,
    PrivateMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    #[default]
    Spelling,
    Snippet,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Entry {
    pub id: String,
    pub spoken: String,
    pub preferred: String,
    pub learned: bool,
    #[serde(default)]
    pub kind: EntryKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub id: Option<String>,
    pub spoken: String,
    pub preferred: String,
    #[serde(default)]
    pub kind: Option<EntryKind>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyOutcome {
    pub text: String,
    pub snippet_triggered: Option<String>,
    pub warning: Option<SnippetWarning>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Data {
    entries: Vec<Entry>,
    suppressed: Vec<(Vec<String>, Vec<String>)>,
    next_id: u64,
}

pub struct Dictionary {
    path: PathBuf,
    data: Mutex<Data>,
}

impl Dictionary {
    pub fn load(app_data_dir: &Path) -> Self {
        let path = app_data_dir.join("dictionary.json");
        let data = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            data: Mutex::new(data),
        }
    }

    fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.data().entries.clone()
    }

    pub fn upsert(&self, edit: Edit) -> Result<(), String> {
        let preferred = edit.preferred.trim().to_owned();
        let spoken = match edit.spoken.trim() {
            "" => preferred.clone(),
            spoken => spoken.to_owned(),
        };
        let mut current = self.data();
        let mut next = current.clone();
        let key = normalized(&spoken);
        let existing = match edit.id {
            Some(id) => Some(
                next.entries
                    .iter()
                    .position(|entry| entry.id == id)
                    .ok_or("dictionary_entry_missing")?,
            ),
            None => next
                .entries
                .iter()
                .position(|entry| normalized(&entry.spoken) == key),
        };
        let kind = edit
            .kind
            .or_else(|| existing.map(|idx| next.entries[idx].kind))
            .unwrap_or_default();
        validate(&spoken, &preferred, kind)?;
        let id = match existing {
            Some(index) => next.entries.remove(index).id,
            None => next.new_id()?,
        };
        // The new manual mapping supersedes any mapping for the same phrase.
        next.entries
            .retain(|entry| normalized(&entry.spoken) != key);
        let preferred_key = normalized(&preferred);
        next.suppressed
            .retain(|(spoken, preferred)| spoken != &key || preferred != &preferred_key);
        next.entries.push(Entry {
            id,
            spoken,
            preferred,
            learned: false,
            kind,
        });
        self.commit(&mut current, next)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut current = self.data();
        let mut next = current.clone();
        let index = next
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or("dictionary_entry_missing")?;
        let entry = next.entries.remove(index);
        if entry.learned {
            next.suppressed
                .push((normalized(&entry.spoken), normalized(&entry.preferred)));
        }
        self.commit(&mut current, next)
    }

    #[cfg(any(windows, test))]
    pub fn learn(&self, spoken: String, preferred: String) -> Result<bool, String> {
        validate(&spoken, &preferred, EntryKind::Spelling)?;
        let spoken_key = normalized(&spoken);
        let preferred_key = normalized(&preferred);
        let mut current = self.data();
        if current
            .entries
            .iter()
            .any(|entry| normalized(&entry.spoken) == spoken_key)
            || current.suppressed.contains(&(spoken_key, preferred_key))
        {
            return Ok(false);
        }
        let mut next = current.clone();
        let id = next.new_id()?;
        next.entries.push(Entry {
            id,
            spoken,
            preferred,
            learned: true,
            kind: EntryKind::Spelling,
        });
        self.commit(&mut current, next)?;
        Ok(true)
    }

    fn commit(&self, current: &mut Data, next: Data) -> Result<(), String> {
        settings::write_json(&self.path, &next).map_err(|_| "dictionary_not_saved".to_owned())?;
        *current = next;
        Ok(())
    }

    #[cfg(test)]
    pub fn apply(&self, text: &str) -> String {
        self.apply_with_meta(text, || None).text
    }

    /// Applies ONLY spelling normalization entries (`EntryKind::Spelling`).
    /// Spoken snippets are intentionally skipped so dictation templates (e.g.
    /// email signatures or clipboard expansions) never hijack Wingsuit commands.
    pub fn apply_spelling_only(&self, text: &str) -> String {
        let entries = self.entries();
        self.apply_entries(text, &entries, false, false, || None).text
    }

    /// Applies spelling corrections and spoken snippets, resolving `{{clipboard}}`
    /// lazily ONLY when a matched snippet actually references `{{clipboard}}`.
    /// Enforces [`MAX_TRANSCRIPT_BYTES`] aggregate output size during expansion.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn apply_with_meta<F>(&self, text: &str, read_clipboard: F) -> ApplyOutcome
    where
        F: FnMut() -> Option<String>,
    {
        self.apply_with_meta_in_mode(text, false, read_clipboard)
    }

    /// Like [`Dictionary::apply_with_meta`], but when `private_mode == true`
    /// suppresses all `{{clipboard}}` reads and emits [`SnippetWarning::PrivateMode`]
    /// if a matched snippet references `{{clipboard}}`.
    pub fn apply_with_meta_in_mode<F>(
        &self,
        text: &str,
        private_mode: bool,
        read_clipboard: F,
    ) -> ApplyOutcome
    where
        F: FnMut() -> Option<String>,
    {
        let entries = self.entries();
        self.apply_entries(text, &entries, true, private_mode, read_clipboard)
    }

    fn apply_entries<F>(
        &self,
        text: &str,
        entries: &[Entry],
        allow_snippets: bool,
        private_mode: bool,
        mut read_clipboard: F,
    ) -> ApplyOutcome
    where
        F: FnMut() -> Option<String>,
    {
        let mut patterns: Vec<_> = entries
            .iter()
            .filter(|entry| allow_snippets || entry.kind == EntryKind::Spelling)
            .map(|entry| (normalized(&entry.spoken), entry))
            .filter(|(pattern, _)| !pattern.is_empty())
            .collect();
        if patterns.is_empty() {
            return ApplyOutcome {
                text: text.to_owned(),
                snippet_triggered: None,
                warning: None,
            };
        }
        patterns.sort_by(|(left, a), (right, b)| {
            a.learned
                .cmp(&b.learned)
                .then_with(|| right.len().cmp(&left.len()))
                .then_with(|| a.id.cmp(&b.id))
        });
        let parts = normalized_parts(text);
        let mut output = String::with_capacity(text.len());
        let mut cursor = 0;
        let mut index = 0;
        let mut snippet_triggered: Option<String> = None;
        let mut warning: Option<SnippetWarning> = None;
        let mut clipboard_cache: Option<Option<String>> = None;
        let mut oversized_aborted = false;

        while index < parts.len() {
            let matching = patterns.iter().find(|(pattern, _)| {
                parts
                    .get(index..index + pattern.len())
                    .is_some_and(|span| span.iter().map(|(_, _, part)| part).eq(pattern.iter()))
            });
            if let Some((pattern, entry)) = matching {
                let match_start = parts[index].0;
                let match_end = parts[index + pattern.len() - 1].1;
                output.push_str(&text[cursor..match_start]);
                if entry.kind == EntryKind::Snippet {
                    if oversized_aborted {
                        output.push_str(&text[match_start..match_end]);
                    } else {
                        let (expanded, clip_warning) = expand_snippet(
                            &entry.preferred,
                            &text[match_start..match_end],
                            private_mode,
                            &mut clipboard_cache,
                            &mut read_clipboard,
                        );
                        if let Some(w) = clip_warning {
                            if warning.is_none() {
                                warning = Some(w);
                            }
                        }
                        if output.len().saturating_add(expanded.len()) > MAX_TRANSCRIPT_BYTES {
                            warning = Some(SnippetWarning::Oversized);
                            oversized_aborted = true;
                            output.push_str(&text[match_start..match_end]);
                        } else {
                            output.push_str(&expanded);
                            if snippet_triggered.is_none() {
                                snippet_triggered = Some(entry.spoken.clone());
                            }
                        }
                    }
                } else {
                    output.push_str(&entry.preferred);
                }
                index += pattern.len();
                cursor = match_end;
            } else {
                index += 1;
            }
        }
        output.push_str(&text[cursor..]);
        if (snippet_triggered.is_some() || oversized_aborted) && output.len() > MAX_TRANSCRIPT_BYTES
        {
            warning = Some(SnippetWarning::Oversized);
            output = truncate_utf8_bytes(&output, MAX_TRANSCRIPT_BYTES);
        }
        ApplyOutcome {
            text: output,
            snippet_triggered,
            warning,
        }
    }
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

impl Data {
    fn new_id(&mut self) -> Result<String, String> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err("dictionary_full".into());
        }
        self.next_id = self.next_id.checked_add(1).ok_or("dictionary_full")?;
        Ok(format!("word-{}", self.next_id))
    }
}

/// Returns local wall-clock `(year, month, day, hour, minute)` with zero external
/// crate dependencies, falling back to UTC only if the OS clock call fails.
fn local_wall_clock() -> (i32, u8, u8, u8, u8) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        // SAFETY: `st` is a valid writable `SYSTEMTIME` struct.
        unsafe { GetLocalTime(&mut st) };
        if st.year > 0 && (1..=12).contains(&st.month) && (1..=31).contains(&st.day) {
            return (
                i32::from(st.year),
                st.month as u8,
                st.day as u8,
                st.hour as u8,
                st.minute as u8,
            );
        }
    }
    #[cfg(all(unix, target_pointer_width = "64"))]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            _ext: [isize; 4],
        }
        extern "C" {
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        if let Ok(dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            let secs = dur.as_secs() as i64;
            let mut tm = Tm {
                tm_sec: 0,
                tm_min: 0,
                tm_hour: 0,
                tm_mday: 0,
                tm_mon: 0,
                tm_year: 0,
                tm_wday: 0,
                tm_yday: 0,
                tm_isdst: 0,
                _ext: [0; 4],
            };
            // SAFETY: `secs` and `tm` are valid pointers; `localtime_r` is thread-safe.
            let res = unsafe { localtime_r(&secs, &mut tm) };
            if !res.is_null() && (0..=11).contains(&tm.tm_mon) && (1..=31).contains(&tm.tm_mday) {
                return (
                    tm.tm_year + 1900,
                    (tm.tm_mon + 1) as u8,
                    tm.tm_mday as u8,
                    tm.tm_hour.clamp(0, 23) as u8,
                    tm.tm_min.clamp(0, 59) as u8,
                );
            }
        }
    }
    let now = automater_std::time::OffsetDateTime::now_utc();
    (now.year(), u8::from(now.month()), now.day(), now.hour(), now.minute())
}

fn expand_snippet<F>(
    template: &str,
    original_spoken: &str,
    private_mode: bool,
    clipboard_cache: &mut Option<Option<String>>,
    read_clipboard: &mut F,
) -> (String, Option<SnippetWarning>)
where
    F: FnMut() -> Option<String>,
{
    let mut out = template.to_owned();
    if out.contains("{{date}}") || out.contains("{{time}}") {
        let (year, month, day, hour, minute) = local_wall_clock();
        if out.contains("{{date}}") {
            let date = format!("{year:04}-{month:02}-{day:02}");
            out = out.replace("{{date}}", &date);
        }
        if out.contains("{{time}}") {
            let hhmm = format!("{hour:02}:{minute:02}");
            out = out.replace("{{time}}", &hhmm);
        }
    }
    let mut clip_warning = None;
    if out.contains("{{clipboard}}") {
        if private_mode {
            clip_warning = Some(SnippetWarning::PrivateMode);
            out = out.replace("{{clipboard}}", "");
            if out.trim().is_empty() {
                out = original_spoken.to_owned();
            }
        } else {
            let clip = clipboard_cache.get_or_insert_with(|| read_clipboard());
            match clip.as_deref() {
                Some(value) => {
                    out = out.replace("{{clipboard}}", value);
                }
                None => {
                    clip_warning = Some(SnippetWarning::ClipboardUnavailable);
                    out = out.replace("{{clipboard}}", "");
                    if out.trim().is_empty() {
                        out = original_spoken.to_owned();
                    }
                }
            }
        }
    }
    (out, clip_warning)
}

fn validate(spoken: &str, preferred: &str, kind: EntryKind) -> Result<(), String> {
    let spoken_bad = !spoken.chars().any(char::is_alphanumeric)
        || spoken.len() > MAX_ENTRY_BYTES
        || spoken.chars().any(|ch| ch.is_control() && ch != '\t');
    let preferred_bad = preferred.is_empty()
        || preferred.len() > MAX_ENTRY_BYTES
        || preferred.chars().any(|ch| {
            ch.is_control()
                && ch != '\t'
                && !(kind == EntryKind::Snippet && matches!(ch, '\n' | '\r'))
        });
    if spoken_bad || preferred_bad {
        return Err("invalid_dictionary_entry".into());
    }
    Ok(())
}

fn normalized(text: &str) -> Vec<String> {
    normalized_parts(text)
        .into_iter()
        .map(|(_, _, part)| part)
        .collect()
}

fn normalized_parts(text: &str) -> Vec<(usize, usize, String)> {
    let mut parts: Vec<(usize, usize, String)> = Vec::new();
    for (start, part) in text.split_word_bound_indices() {
        let end = start + part.len();
        if part.chars().all(char::is_whitespace) {
            if let Some((_, previous_end, previous)) = parts.last_mut() {
                if previous == " " {
                    *previous_end = end;
                    continue;
                }
            }
            parts.push((start, end, " ".into()));
        } else {
            parts.push((start, end, part.to_lowercase()));
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::Scratch;

    fn edit(spoken: &str, preferred: &str) -> Edit {
        Edit {
            id: None,
            spoken: spoken.into(),
            preferred: preferred.into(),
            kind: None,
        }
    }

    fn snippet(spoken: &str, preferred: &str) -> Edit {
        Edit {
            id: None,
            spoken: spoken.into(),
            preferred: preferred.into(),
            kind: Some(EntryKind::Snippet),
        }
    }

    #[test]
    fn phrases_use_unicode_word_boundaries_and_preserve_the_surrounding_text() {
        let scratch = Scratch::new("dictionary-ranges");
        let dictionary = Dictionary::load(&scratch.0);
        dictionary.upsert(edit("new", "fresh")).unwrap();
        dictionary.upsert(edit("New   York", "NYC")).unwrap();
        dictionary.upsert(edit("café", "Café GmbH")).unwrap();
        dictionary.upsert(edit("", "SaaS")).unwrap();
        assert_eq!(
            dictionary.apply("renew NEW \t York, New. CAFÉ cafés, saas!"),
            "renew NYC, fresh. Café GmbH cafés, SaaS!"
        );
    }

    #[test]
    fn manual_precedence_and_learned_removal_survive_reopen() {
        let scratch = Scratch::new("dictionary-reopen");
        let dictionary = Dictionary::load(&scratch.0);
        assert!(dictionary.learn("forma".into(), "Formah".into()).unwrap());
        let learned = dictionary.entries().remove(0);
        dictionary.remove(&learned.id).unwrap();
        let dictionary = Dictionary::load(&scratch.0);
        assert!(!dictionary.learn("FORMA".into(), "formah".into()).unwrap());
        assert!(dictionary.learn("forma".into(), "FORM A".into()).unwrap());
        dictionary.upsert(edit("Forma", "Formah")).unwrap();
        assert_eq!(dictionary.apply("forma!"), "Formah!");
        assert!(!dictionary.entries()[0].learned);
        assert!(!dictionary.learn("forma".into(), "formal".into()).unwrap());
        dictionary.remove(&dictionary.entries()[0].id).unwrap();
        assert!(dictionary.learn("forma".into(), "Formah".into()).unwrap());
    }

    #[test]
    fn spoken_snippets_expand_placeholders_allow_4k_multiline_and_report_trigger() {
        let scratch = Scratch::new("dictionary-snippets");
        let dictionary = Dictionary::load(&scratch.0);
        let long_body = format!("Best regards,\n{}\n-- {{{{date}}}} {{{{time}}}} {{{{clipboard}}}}", "x".repeat(500));
        dictionary.upsert(snippet("my sig", &long_body)).unwrap();

        let mut clip_reads = 0usize;
        let outcome = dictionary.apply_with_meta("Thanks! my sig", || {
            clip_reads += 1;
            Some("https://automater.ai".to_string())
        });
        assert_eq!(clip_reads, 1, "clipboard resolved once when matched");
        assert_eq!(outcome.snippet_triggered.as_deref(), Some("my sig"));
        assert_eq!(outcome.warning, None);
        assert!(outcome.text.starts_with("Thanks! Best regards,\n"));
        assert!(outcome.text.contains("https://automater.ai"));
        assert!(!outcome.text.contains("{{date}}"));
        assert!(!outcome.text.contains("{{time}}"));
        assert!(!outcome.text.contains("{{clipboard}}"));

        // Plain spelling entries never set snippet_triggered and NEVER read clipboard.
        dictionary.upsert(edit("forma", "Formah")).unwrap();
        let mut unrelated_reads = 0usize;
        let spelling = dictionary.apply_with_meta("forma", || {
            unrelated_reads += 1;
            Some("secret-password".to_string())
        });
        assert_eq!(unrelated_reads, 0, "unrelated dictation must never read clipboard");
        assert_eq!(spelling.text, "Formah");
        assert_eq!(spelling.snippet_triggered, None);
        assert_eq!(spelling.warning, None);

        // Reload preserves EntryKind::Snippet.
        let reloaded = Dictionary::load(&scratch.0);
        let entries = reloaded.entries();
        assert_eq!(entries.iter().find(|e| e.spoken == "my sig").unwrap().kind, EntryKind::Snippet);
        assert_eq!(entries.iter().find(|e| e.spoken == "forma").unwrap().kind, EntryKind::Spelling);
    }

    #[test]
    fn snippets_warn_on_missing_clipboard_cap_aggregate_size_and_stay_isolated_from_spelling_only() {
        let scratch = Scratch::new("dictionary-snippet-guards");
        let dictionary = Dictionary::load(&scratch.0);
        dictionary
            .upsert(snippet("paste link", "{{clipboard}}"))
            .unwrap();
        dictionary
            .upsert(snippet("big block", &"A".repeat(4000)))
            .unwrap();
        dictionary.upsert(edit("forma", "Formah")).unwrap();

        // Missing clipboard keeps trigger cleanly and sets ClipboardUnavailable warning.
        let missing = dictionary.apply_with_meta("check paste link now", || None);
        assert_eq!(missing.warning, Some(SnippetWarning::ClipboardUnavailable));
        assert_eq!(missing.text, "check paste link now");

        // Repeated triggers exceeding 16 KiB cap cleanly with Oversized warning.
        let huge = dictionary.apply_with_meta("big block big block big block big block big block", || None);
        assert_eq!(huge.warning, Some(SnippetWarning::Oversized));
        assert!(huge.text.len() <= MAX_TRANSCRIPT_BYTES);

        // Wingsuit spelling-only mode ignores snippets completely while preserving spelling fixes.
        assert_eq!(
            dictionary.apply_spelling_only("open forma and big block"),
            "open Formah and big block"
        );

        // Editing an existing snippet without passing `kind` preserves EntryKind::Snippet.
        let existing_id = dictionary
            .entries()
            .into_iter()
            .find(|e| e.spoken == "paste link")
            .unwrap()
            .id;
        dictionary
            .upsert(Edit {
                id: Some(existing_id.clone()),
                spoken: "paste link".into(),
                preferred: "Line 1\n{{clipboard}}".into(),
                kind: None,
            })
            .unwrap();
        let updated = dictionary
            .entries()
            .into_iter()
            .find(|e| e.id == existing_id)
            .unwrap();
        assert_eq!(updated.kind, EntryKind::Snippet);
        assert_eq!(updated.preferred, "Line 1\n{{clipboard}}");
    }

    #[test]
    fn private_mode_skips_clipboard_reads_and_emits_private_mode_warning() {
        let scratch = Scratch::new("dictionary-private-mode");
        let dictionary = Dictionary::load(&scratch.0);
        dictionary
            .upsert(snippet("paste link", "Link: {{clipboard}}"))
            .unwrap();
        dictionary
            .upsert(snippet("only clip", "{{clipboard}}"))
            .unwrap();
        dictionary
            .upsert(snippet("date stamp", "Today is {{date}}"))
            .unwrap();

        let mut clip_reads = 0usize;
        let outcome = dictionary.apply_with_meta_in_mode("check paste link", true, || {
            clip_reads += 1;
            Some("secret-token".to_string())
        });
        assert_eq!(clip_reads, 0, "private mode must never touch clipboard");
        assert_eq!(outcome.warning, Some(SnippetWarning::PrivateMode));
        assert_eq!(
            serde_json::to_value(outcome.warning).unwrap(),
            serde_json::json!("private_mode")
        );
        assert!(!outcome.text.contains("secret-token"));

        let fallback = dictionary.apply_with_meta_in_mode("only clip", true, || {
            clip_reads += 1;
            Some("secret-token".to_string())
        });
        assert_eq!(clip_reads, 0);
        assert_eq!(fallback.text, "only clip");
        assert_eq!(fallback.warning, Some(SnippetWarning::PrivateMode));

        // Non-clipboard snippets still work cleanly in private mode with no warning.
        let date_only = dictionary.apply_with_meta_in_mode("date stamp", true, || {
            clip_reads += 1;
            None
        });
        assert_eq!(clip_reads, 0);
        assert_eq!(date_only.warning, None);
        assert!(date_only.text.starts_with("Today is "));
    }
}
