// SPDX-License-Identifier: MPL-2.0
//! Local, atomic dictionary and one-pass phrase matching.

use crate::settings;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};
use unicode_segmentation::UnicodeSegmentation;

const MAX_ENTRY_BYTES: usize = 256;
const MAX_ENTRIES: usize = 2_000;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Entry {
    pub id: String,
    pub spoken: String,
    pub preferred: String,
    pub learned: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub id: Option<String>,
    pub spoken: String,
    pub preferred: String,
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
        validate(&spoken, &preferred)?;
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
        validate(&spoken, &preferred)?;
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
        });
        self.commit(&mut current, next)?;
        Ok(true)
    }

    fn commit(&self, current: &mut Data, next: Data) -> Result<(), String> {
        settings::write_json(&self.path, &next).map_err(|_| "dictionary_not_saved".to_owned())?;
        *current = next;
        Ok(())
    }

    pub fn apply(&self, text: &str) -> String {
        let entries = self.entries();
        let mut patterns: Vec<_> = entries
            .iter()
            .map(|entry| (normalized(&entry.spoken), entry))
            .filter(|(pattern, _)| !pattern.is_empty())
            .collect();
        if patterns.is_empty() {
            return text.to_owned();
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
        while index < parts.len() {
            let matching = patterns.iter().find(|(pattern, _)| {
                parts
                    .get(index..index + pattern.len())
                    .is_some_and(|span| span.iter().map(|(_, _, part)| part).eq(pattern.iter()))
            });
            if let Some((pattern, entry)) = matching {
                output.push_str(&text[cursor..parts[index].0]);
                output.push_str(&entry.preferred);
                index += pattern.len();
                cursor = parts[index - 1].1;
            } else {
                index += 1;
            }
        }
        output.push_str(&text[cursor..]);
        output
    }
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

fn validate(spoken: &str, preferred: &str) -> Result<(), String> {
    if !spoken.chars().any(char::is_alphanumeric)
        || preferred.is_empty()
        || [spoken, preferred].iter().any(|part| {
            part.len() > MAX_ENTRY_BYTES || part.chars().any(|ch| ch.is_control() && ch != '\t')
        })
    {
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
}
