// SPDX-License-Identifier: MPL-2.0
//! Answering an AI that waits for the person. Claude Code and Codex run
//! `automater-mini hook` when they want to ask something (`hooks_installer`
//! writes the entry, `hook` is the program). The hook sends the question
//! here and waits; the person's click in the Monitor goes back to it, and the
//! hook hands it to the AI.
//!
//! - The way in is one loopback port with a fresh random token, both in
//!   `~/.automater/mini/answers.json` (readable by the user only, gone when
//!   it stops). Each hook has one connection with one line of JSON each way.
//!   Nothing that comes in can answer a question: that takes
//!   `AnswerDesk::answer`, which only the page's commands call.
//! - Mini goes first and proves that it knows the token: after a crash the
//!   file is still there, and the port may be another program's.
//! - Only projects the person added are listened to.
//! - Hanging up means "no answer", and the AI asks the person itself. That is
//!   what happens when Mini stops, when the question was settled elsewhere,
//!   and with anything Mini does not understand.
//! - Claude asks the person at the same time. Its chat file says when the
//!   question is settled and whether the answer from here counted.
//!
//! Neither the question, the answer nor the token is ever logged.

use crate::{
    ipc_json, presence,
    qa_deliver::{provider_display_name, QaQuestionAnswer},
    speak,
};
use automater_std::time::{format_description::well_known::Rfc3339, OffsetDateTime};
use automater_wingsuit_core::{parse_question_items, AgentDotState, AgentPromptKind, AgentQuestionItem, AgentSessionDot};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

/// The longest command or plan the person can approve here, in characters.
pub const SHOWN_LIMIT: usize = 12_000;
/// The Monitor's one-line preview, in characters.
const PREVIEW_LIMIT: usize = 240;
/// Questions that wait at once; the AI asks any other one itself.
const MAX_WAITING: usize = 32;
/// How often a waiting question is looked after.
const TICK: Duration = Duration::from_millis(200);
/// Looks before a settled call may be ours: an equal one may be on its way.
const PATIENCE: u32 = 5;
/// What happened this long before Mini heard of a question, in milliseconds,
/// may still belong to it.
const RECENT: u64 = 500;
/// How long Claude gets to write down what it did with an answer.
const CONFIRM: Duration = Duration::from_secs(4);
/// It writes a refusal down at once, but that a call runs only if the call
/// may change something. So a call that is not refused by then runs.
const QUIET: Duration = Duration::from_secs(1);
/// How much of a chat file is read at once, from its end the first time.
const LOG_TAIL: u64 = 4 * 1024 * 1024;
const LINE_TIMEOUT: Duration = Duration::from_secs(5);
const LINE_LIMIT: usize = 2 * 1024 * 1024;
const TOKEN_BYTES: usize = 32;

const YES: [&str; 11] = ["approve", "approved", "allow", "yes", "y", "yep", "yeah", "ok", "okay", "go ahead", "do it"];
const NO: [&str; 8] = ["deny", "denied", "reject", "no", "n", "nope", "stop", "cancel"];
/// What the buttons say; no answer to a question with choices.
const BUTTONS: [&str; 5] = ["approve", "approved", "allow", "deny", "denied"];

/// What the AI reads when the person says no, alone or with words. Claude's
/// own sentences: words put as somebody else's ("the person wrote") it takes
/// for a stranger's and does not follow.
const REFUSED: &str = "The user doesn't want to proceed with this tool use. They rejected it in Automater Mini. STOP what you are doing and wait for the user to tell you how to proceed.";
const REFUSED_AND_WROTE: &str = "The user doesn't want to proceed with this tool use. They rejected it in Automater Mini. To tell you how to proceed, the user said:\n";

/// What the person decides about.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    Command,
    Plan,
    Question,
}

/// One question that waits, as the page gets it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    pub ask_id: String,
    /// The chat's id in the Monitor's list.
    pub session_id: String,
    /// `claude` | `codex`
    pub provider: String,
    pub kind: AskKind,
    pub tool: String,
    /// All the person has to read, hidden characters spelled out.
    pub text: String,
    /// What the AI says it is for.
    pub note: Option<String>,
    /// `text` is cut, so it cannot be approved here.
    pub too_long: bool,
    /// A background helper of the chat asks.
    pub helper: bool,
    /// After this many seconds the AI asks the person itself.
    pub gives_up_secs: Option<u64>,
    pub asked_at_ms: u64,
    #[serde(skip)]
    pub seq: u64,
    #[serde(skip)]
    pub project: Option<String>,
    #[serde(skip)]
    pub questions: Vec<AgentQuestionItem>,
    /// The questions in Claude's own spelling, which the answer repeats.
    #[serde(skip)]
    asked: Vec<Value>,
}

impl Ask {
    /// What a hook document asks; `None` when Mini cannot show it. `hold` is
    /// how many seconds the hook waits, 0 for as long as the question is open.
    fn read(codex: bool, hold: u64, document: &Value, seq: u64, now_ms: u64) -> Option<Self> {
        if document["hook_event_name"] != "PermissionRequest" {
            return None;
        }
        let tool = document["tool_name"].as_str().filter(|tool| !tool.is_empty())?;
        let input = document["tool_input"].as_object()?;
        let said = remark(tool, input);
        let ask_id = format!("ask-{seq}");
        let (provider, kind) = match tool {
            _ if codex => ("codex", AskKind::Command),
            "AskUserQuestion" => ("claude", AskKind::Question),
            "ExitPlanMode" => ("claude", AskKind::Plan),
            _ => ("claude", AskKind::Command),
        };
        let (asked, questions) = match kind {
            AskKind::Question => questions(&ask_id, &document["tool_input"])?,
            _ => Default::default(),
        };
        let text = match kind {
            AskKind::Question => asked.iter().filter_map(|asked| asked["question"].as_str()).collect::<Vec<_>>().join("\n"),
            // Nobody can say yes to a plan that did not come along.
            AskKind::Plan if input.get("plan").and_then(Value::as_str).is_none_or(|plan| plan.trim().is_empty()) => return None,
            _ => text_of(kind, input, said.is_some()),
        };
        let text = visible(&text);
        let shown: String = text.chars().take(SHOWN_LIMIT).collect();
        let chat_file = document["transcript_path"].as_str().and_then(|path| Path::new(path).file_stem()?.to_str());
        let chat = chat_file.or_else(|| document["session_id"].as_str()).filter(|chat| !chat.is_empty())?;
        Some(Self {
            ask_id,
            session_id: format!("{provider}:{chat}"),
            provider: provider.to_string(),
            kind,
            tool: tool.to_string(),
            too_long: shown.len() < text.len(),
            text: shown,
            note: said.filter(|said| !said.is_empty()),
            helper: document["agent_id"].is_string(),
            gives_up_secs: (hold > 0).then_some(hold),
            asked_at_ms: now_ms,
            seq,
            project: document["cwd"].as_str().and_then(|cwd| Path::new(cwd).file_name()?.to_str()).map(str::to_string),
            questions,
            asked,
        })
    }

    fn ai(&self) -> String {
        provider_display_name(&self.provider)
    }
}

/// The questions as Claude wrote them and as the Monitor shows them, with ids
/// of their own (Claude's headers repeat). `None` unless every one can be
/// shown whole and answered, and no two look the same.
fn questions(ask_id: &str, input: &Value) -> Option<(Vec<Value>, Vec<AgentQuestionItem>)> {
    let asked = input["questions"].as_array().filter(|asked| asked.iter().all(|one| one["question"].is_string()))?;
    let mut shown = parse_question_items(&ipc_json::to_automater_value(input).ok()?);
    let distinct: HashSet<&str> = shown.iter().map(|one| one.question.as_str()).collect();
    // Only an explanation may end in the dots of a cut.
    let is_whole = |asked: &Value, shown: &str| !shown.ends_with('…') || asked.as_str().is_some_and(|asked| asked.trim_end().ends_with('…'));
    let is_there = |asked: &Value, shown: &AgentQuestionItem| {
        let options = asked["options"].as_array().map_or(&[][..], Vec::as_slice);
        let labels: HashSet<String> = shown.options.iter().map(|option| option.label.to_lowercase()).collect();
        labels.len() == shown.options.len()
            && labels.len() == options.len()
            && is_whole(&asked["question"], &shown.question)
            && options.iter().zip(&shown.options).all(|(asked, shown)| is_whole(&asked["label"], &shown.label))
    };
    let all_there = shown.len() == asked.len() && asked.iter().zip(&shown).all(|(asked, shown)| is_there(asked, shown));
    if asked.is_empty() || distinct.len() != asked.len() || !all_there {
        return None;
    }
    for (at, one) in shown.iter_mut().enumerate() {
        one.id = format!("{ask_id}-{}", at + 1);
        one.question = visible(&one.question);
        for option in &mut one.options {
            option.label = visible(&option.label);
            option.description = option.description.as_deref().map(visible);
        }
    }
    Some((asked.clone(), shown))
}

/// What the AI says its command is for, when that fits on a line. A
/// connector's `description`, or one without a command, is part of what the
/// person allows, so it stands with the rest (`text_of`).
fn remark(tool: &str, input: &Map<String, Value>) -> Option<String> {
    let is_command = !tool.starts_with("mcp__") && input.get("command").is_some_and(Value::is_string);
    let line = one_line(&visible(input.get("description")?.as_str().filter(|_| is_command)?));
    (line.chars().count() <= PREVIEW_LIMIT).then_some(line)
}

/// The command or the plan itself, then every other field by name. Left out
/// are only a remark that is shown apart (`Ask::note`) and where a plan is kept.
fn text_of(kind: AskKind, input: &Map<String, Value>, remarked: bool) -> String {
    const FIRST: [&str; 5] = ["file_path", "notebook_path", "url", "old_string", "new_string"];
    let main = if kind == AskKind::Plan { "plan" } else { "command" };
    let first = FIRST.iter().filter_map(|key| input.get_key_value(*key));
    let others = input.iter().filter(|(key, _)| !FIRST.contains(&key.as_str()));
    let rest: Vec<String> = first
        .chain(others)
        .filter(|(key, value)| match key.as_str() {
            "planFilePath" => kind != AskKind::Plan,
            "description" => !remarked,
            key => !(key == main && value.is_string()),
        })
        .map(|(key, value)| match value {
            Value::String(text) if text.contains('\n') => format!("{key}:\n{text}"),
            Value::String(text) => format!("{key}: {text}"),
            value => format!("{key}: {value}"),
        })
        .collect();
    let main = input.get(main).and_then(Value::as_str).map(|text| match kind {
        // To a shell these are neither a space nor a part of the line end.
        AskKind::Command => spelled_out(text, |c| c == '\r' || (c.is_whitespace() && !c.is_ascii())),
        _ => text.to_string(),
    });
    let rest = (!rest.is_empty()).then(|| rest.join("\n"));
    main.into_iter().chain(rest).collect::<Vec<_>>().join("\n\n")
}

/// Spells out characters nobody sees and those that reorder what is seen, so
/// a command reads the way it will run.
pub fn visible(text: &str) -> String {
    spelled_out(&text.replace("\r\n", "\n"), is_hidden)
}

fn spelled_out(text: &str, which: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if which(c) {
            out.push_str(&format!("⟨U+{:04X}⟩", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

fn is_hidden(c: char) -> bool {
    match c {
        '\n' | '\t' => false,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' => true,
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' => true,
        '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}' => true,
        '\u{e0000}'..='\u{e0fff}' => true,
        c => c.is_control(),
    }
}

/// At most `PREVIEW_LIMIT` characters on one line.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(PREVIEW_LIMIT) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

/// What the person decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Allow,
    /// `words`: the person wrote what to do instead.
    Deny { message: String, words: bool },
    /// Claude's `answers`: each question's text with what was picked.
    Choices(Map<String, Value>),
}

impl Answer {
    /// A button's word or what the person typed; `Err` says what is missing.
    pub fn from_reply(ask: &Ask, reply: &str) -> Result<Self, String> {
        let reply = reply.trim();
        let word = reply.trim_end_matches(['.', '!']).to_lowercase();
        if reply.is_empty() {
            return Err("Type an answer first.".into());
        }
        if ask.kind == AskKind::Question {
            let [one] = ask.questions.as_slice() else {
                return Err(format!("{} asks several things. Answer each one in its card.", ask.ai()));
            };
            let label = one.options.iter().map(|option| option.label.clone()).find(|label| {
                let label = label.to_lowercase();
                label == word || label == reply.to_lowercase()
            });
            if label.is_none() && BUTTONS.contains(&word.as_str()) {
                return Err(format!("{} asks a question. Pick a choice or type your answer.", ask.ai()));
            }
            return Self::from_choices(ask, &[QaQuestionAnswer {
                question_id: one.id.clone(),
                question_text: one.question.clone(),
                custom_text: label.is_none().then(|| reply.to_string()),
                selected_options: label.into_iter().collect(),
            }]);
        }
        if YES.contains(&word.as_str()) {
            if ask.too_long {
                return Err(format!("This is too long to check here. Answer it in {}.", ask.ai()));
            }
            return Ok(Self::Allow);
        }
        if NO.contains(&word.as_str()) {
            return Ok(Self::Deny { message: REFUSED.into(), words: false });
        }
        Ok(Self::Deny { message: format!("{REFUSED_AND_WROTE}{reply}"), words: true })
    }

    /// What was picked in the question card, for all of its questions.
    pub fn from_choices(ask: &Ask, picked: &[QaQuestionAnswer]) -> Result<Self, String> {
        if ask.kind != AskKind::Question {
            return Err(format!("{} asks something else now. Read it first.", ask.ai()));
        }
        let mut answers = Map::new();
        for (asked, shown) in ask.asked.iter().zip(&ask.questions) {
            let answer = picked.iter().find(|answer| answer.question_text == shown.question).and_then(|answer| {
                let words = answer.custom_text.as_deref().map(str::trim).filter(|words| !words.is_empty());
                // Claude's own label: the Monitor shows it without its extras.
                let labels = answer.selected_options.iter().map(|picked| {
                    let at = shown.options.iter().position(|option| option.label == *picked)?;
                    Some(asked["options"][at]["label"].as_str().unwrap_or(picked))
                });
                let labels = labels.collect::<Option<Vec<&str>>>()?;
                if shown.multi_select {
                    let all: Vec<&str> = labels.into_iter().chain(words).collect();
                    (!all.is_empty()).then(|| all.join(", "))
                } else {
                    words.or(labels.first().copied()).map(str::to_string)
                }
            });
            let (Some(question), Some(answer)) = (asked["question"].as_str(), answer) else {
                return Err("Answer every question first.".into());
            };
            answers.insert(question.to_string(), answer.into());
        }
        Ok(Self::Choices(answers))
    }

    /// The line the hook gets.
    fn line(&self) -> Value {
        match self {
            Self::Allow => json!({ "allow": true }),
            Self::Deny { message, .. } => json!({ "deny": message }),
            Self::Choices(answers) => json!({ "answers": answers }),
        }
    }
}

/// What became of an answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The AI goes by it.
    Taken,
    /// The person had answered in the AI's own app.
    TooLate,
    /// It was handed over, but the AI did not say what it did with it.
    Unconfirmed,
    /// Nobody waits for it any more.
    Gone,
}

/// What the person reads afterwards.
pub fn said(ask: &Ask, answer: &Answer, outcome: Outcome) -> String {
    let ai = ask.ai();
    match (outcome, answer) {
        (Outcome::Taken, Answer::Allow) if ask.kind == AskKind::Plan => format!("Plan approved. {ai} goes on."),
        (Outcome::Taken, Answer::Allow) => format!("Approved. {ai} goes on."),
        (Outcome::Taken, Answer::Deny { words: false, .. }) => format!("Denied. {ai} knows."),
        (Outcome::Taken, Answer::Deny { .. }) => format!("{ai} got your words."),
        (Outcome::Taken, Answer::Choices(_)) => format!("{ai} got your answer."),
        (Outcome::TooLate, _) => format!("{ai} was already answered. Mini changed nothing."),
        (Outcome::Unconfirmed, _) => format!("{ai} did not confirm your answer. Look there."),
        (Outcome::Gone, _) => format!("{ai} is not waiting for this any more."),
    }
}

/// What Claude's chat file says about a call.
enum Event {
    Started,
    /// A hook's decision: allowed or not.
    Decision(bool),
    Result { error: bool, text: String },
}

/// The call Claude waits with, followed in its chat file. Claude makes the
/// call before it asks, but may write it down seconds later, or only once it is
/// answered. So the time stamps say what came first, not the order.
struct CallLog {
    path: PathBuf,
    helper: bool,
    tool: String,
    input: Value,
    /// When the question came, in the file's time.
    asked: u64,
    /// How far the file was read, and how often it was looked at.
    at: Option<u64>,
    looks: u32,
    /// The newest message made before the question, and its calls for the
    /// same thing that were not over by then.
    message: String,
    calls: Vec<String>,
    /// What happened to any call since.
    seen: HashMap<String, Vec<Event>>,
    /// Our call, once it is known.
    ours: Option<String>,
    /// Claude made another message since.
    further: bool,
}

impl CallLog {
    /// The chat file of a hook document; a helper has its own next to it.
    fn of(document: &Value, asked: u64) -> Option<Self> {
        let chat = PathBuf::from(document["transcript_path"].as_str()?);
        if chat.extension().is_none_or(|extension| extension != "jsonl") {
            return None;
        }
        let helper = document["agent_id"].as_str();
        let path = match helper {
            None => chat,
            Some(id) if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) => {
                chat.with_extension("").join("subagents").join(format!("agent-{id}.jsonl"))
            }
            Some(_) => return None,
        };
        Some(Self {
            path,
            helper: helper.is_some(),
            tool: document["tool_name"].as_str()?.to_string(),
            input: document["tool_input"].clone(),
            asked,
            at: None,
            looks: 0,
            message: String::new(),
            calls: Vec::new(),
            seen: HashMap::new(),
            ours: None,
            further: false,
        })
    }

    /// Reads what is new in the file.
    fn look(&mut self) {
        self.looks = self.looks.saturating_add(1);
        for line in self.new_lines().split(|byte| *byte == b'\n') {
            if let Ok(record) = serde_json::from_slice::<Value>(line) {
                self.note(&record);
            }
        }
        if self.ours.is_none() {
            let open = self.calls.iter().find(|id| !self.seen.contains_key(*id));
            // Someone's own hook may have settled it before the first look.
            let settled = self.calls.last().filter(|_| self.looks > PATIENCE);
            self.ours = open.or(settled).cloned();
        }
    }

    /// The whole lines added since the last look.
    fn new_lines(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        let Ok(mut file) = fs::File::open(&self.path) else { return bytes };
        let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        let from = self.at.filter(|at| *at <= len).unwrap_or(len.saturating_sub(LOG_TAIL));
        if file.seek(SeekFrom::Start(from)).is_err() || file.take(LOG_TAIL).read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        // Half a line waits for its rest, unless it is longer than a read.
        let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        if whole > 0 || (bytes.len() as u64) < LOG_TAIL {
            bytes.truncate(whole);
        }
        self.at = Some(from + bytes.len() as u64);
        bytes
    }

    fn note(&mut self, record: &Value) {
        let Some(at) = written_at(record) else { return };
        let parts = || record["message"]["content"].as_array().into_iter().flatten();
        match record["type"].as_str() {
            // What a helper does is no news about the chat's own call.
            Some("assistant") if self.helper || record["isSidechain"] != true => {
                let Some(message) = record["message"]["id"].as_str() else { return };
                if message != self.message {
                    if at > self.asked {
                        self.further = true;
                        return;
                    }
                    self.message = message.to_string();
                    self.calls.clear();
                }
                let ours = parts().filter(|part| part["type"] == "tool_use" && self.is_ours(part));
                let ours: Vec<String> = ours.filter_map(|call| call["id"].as_str().map(str::to_string)).collect();
                self.calls.extend(ours);
            }
            Some("user") => {
                for result in parts().filter(|part| part["type"] == "tool_result") {
                    let text = result["content"].as_str().map_or_else(|| result["content"].to_string(), str::to_string);
                    self.happened(&result["tool_use_id"], at, Event::Result { error: result["is_error"] == true, text });
                }
            }
            Some("call-started") => {
                // Of two that are the same, Claude asks about the first one first.
                if self.ours.is_none() && at > self.asked && self.is_ours(record) {
                    self.ours = record["toolUseId"].as_str().map(str::to_string);
                }
                self.happened(&record["toolUseId"], at, Event::Started);
            }
            Some("attachment") if record["attachment"]["type"] == "hook_permission_decision" => {
                let decision = &record["attachment"];
                // A hook that runs before Claude asks may leave it to the person.
                let allowed = match decision["decision"].as_str().filter(|_| decision["hookEvent"] == "PermissionRequest") {
                    Some("allow") => true,
                    Some("deny") => false,
                    _ => return,
                };
                self.happened(&decision["toolUseID"], at, Event::Decision(allowed));
            }
            _ => {}
        }
    }

    /// Whether a record's `name` and `input` are those of the question. The
    /// hook may get more than the file has.
    fn is_ours(&self, call: &Value) -> bool {
        call["name"] == self.tool.as_str()
            && call["input"].as_object().is_some_and(|input| input.iter().all(|(key, value)| self.input[key] == *value))
    }

    fn happened(&mut self, id: &Value, at: u64, event: Event) {
        let Some(id) = id.as_str() else { return };
        if at + RECENT < self.asked {
            self.calls.retain(|call| call != id);
        } else {
            self.seen.entry(id.to_string()).or_default().push(event);
        }
    }

    /// Whether Claude has its answer, from wherever.
    fn settled(&self) -> bool {
        self.further || self.ours.as_ref().is_some_and(|id| self.seen.contains_key(id))
    }

    /// Whether Claude went by the answer it was handed; `None` while it has
    /// not said.
    fn outcome(&self, sent: &Answer) -> Option<Outcome> {
        let events = self.seen.get(self.ours.as_ref()?)?;
        let counted = |yes: bool| Some(if yes { Outcome::Taken } else { Outcome::TooLate });
        if let Some(allowed) = events.iter().find_map(|event| match event { Event::Decision(allowed) => Some(*allowed), _ => None }) {
            return counted(allowed != matches!(sent, Answer::Deny { .. }));
        }
        let started = events.iter().any(|event| matches!(event, Event::Started));
        let result = events.iter().find_map(|event| match event { Event::Result { error, text } => Some((*error, text)), _ => None });
        match (sent, result) {
            (Answer::Allow, _) if started => counted(true),
            (Answer::Deny { .. }, _) if started => counted(false),
            // A command that failed and one the person refused look the same.
            (Answer::Allow, Some((error, _))) => Some(if error { Outcome::Unconfirmed } else { Outcome::Taken }),
            (Answer::Deny { message, .. }, Some((_, text))) => counted(text.contains(message.as_str())),
            (Answer::Choices(answers), Some((_, text))) => {
                counted(answers.values().all(|answer| answer.as_str().is_some_and(|answer| text.contains(answer))))
            }
            (_, None) => None,
        }
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

/// A waiting question and the way to its hook.
struct Seat {
    ask: Ask,
    /// Where the AI was started and where it works.
    dirs: Vec<PathBuf>,
    hook: mpsc::Sender<(Answer, mpsc::Sender<Outcome>)>,
}

/// The questions that wait, oldest first.
#[derive(Default)]
pub struct AnswerDesk {
    seats: Mutex<Vec<Seat>>,
    last: AtomicU64,
    notify: Mutex<Option<Notify>>,
}

impl AnswerDesk {
    /// Every open question, the oldest first.
    pub fn waiting(&self) -> Vec<Ask> {
        self.seats().iter().map(|seat| seat.ask.clone()).collect()
    }

    /// Called whenever a question comes or goes.
    pub fn observe(&self, notify: impl Fn() + Send + Sync + 'static) {
        *lock(&self.notify) = Some(Arc::new(notify));
    }

    /// Hands the person's answer to the hook that waits, and says what the
    /// AI did with it. It takes as long as the AI needs to say so.
    /// The question stays until then; only the first answer gets through.
    pub fn answer(&self, ask_id: &str, answer: Answer) -> Outcome {
        let hook = self.seats().iter().find(|seat| seat.ask.ask_id == ask_id).map(|seat| seat.hook.clone());
        let (tell, told) = mpsc::channel();
        if hook.is_none_or(|hook| hook.send((answer, tell)).is_err()) {
            return Outcome::Gone;
        }
        told.recv().unwrap_or(Outcome::Gone)
    }

    /// Lets the hooks go whose project was removed: their AIs ask the person
    /// themselves.
    pub fn keep_added(&self, is_added: &IsAdded) {
        // It reads files, so the seats stay free meanwhile.
        let seats: Vec<(String, Vec<PathBuf>)> = self.seats().iter().map(|seat| (seat.ask.ask_id.clone(), seat.dirs.clone())).collect();
        let gone: HashSet<String> = seats.into_iter().filter(|(_, dirs)| !is_added(dirs)).map(|(ask_id, _)| ask_id).collect();
        self.seats().retain(|seat| !gone.contains(&seat.ask.ask_id));
    }

    fn seats(&self) -> MutexGuard<'_, Vec<Seat>> {
        lock(&self.seats)
    }

    /// Lets a hook wait here; `None` when it has to go.
    fn seat(&self, dirs: Vec<PathBuf>, read: impl FnOnce(u64) -> Option<Ask>) -> Option<Waiting<'_>> {
        let ask = read(self.last.fetch_add(1, Ordering::Relaxed) + 1)?;
        let (hook, answers) = mpsc::channel();
        let ask_id = ask.ask_id.clone();
        {
            let mut seats = self.seats();
            if seats.len() >= MAX_WAITING {
                return None;
            }
            seats.push(Seat { ask, dirs, hook });
        }
        self.changed();
        Some(Waiting { desk: self, ask_id, answers })
    }

    fn changed(&self) {
        let notify = lock(&self.notify).clone();
        if let Some(notify) = notify {
            notify();
        }
    }
}

/// A question is on the desk as long as this lives.
struct Waiting<'a> {
    desk: &'a AnswerDesk,
    ask_id: String,
    answers: mpsc::Receiver<(Answer, mpsc::Sender<Outcome>)>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.desk.seats().retain(|seat| seat.ask.ask_id != self.ask_id);
        self.desk.changed();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The Monitor's list with the waiting questions laid over it: a chat waits
/// with its oldest question, and one the list does not have gets a line.
pub fn lay_over(mut dots: Vec<AgentSessionDot>, asks: &[Ask]) -> Vec<AgentSessionDot> {
    for ask in asks.iter().rev() {
        let at = dots.iter().position(|dot| dot.session_id == ask.session_id).unwrap_or_else(|| {
            dots.push(AgentSessionDot {
                session_id: ask.session_id.clone(),
                provider: ask.provider.clone(),
                title: ask.project.clone().unwrap_or_else(|| ask.ai()),
                workspace: ask.project.clone(),
                state: AgentDotState::Waiting,
                prompt: None,
                prompt_kind: None,
                questions: None,
                target_host: None,
                updated_at_ms: 0,
            });
            dots.len() - 1
        });
        let is_question = ask.kind == AskKind::Question;
        let dot = &mut dots[at];
        dot.state = AgentDotState::Waiting;
        dot.prompt = Some(one_line(if ask.text.is_empty() { &ask.tool } else { &ask.text }));
        dot.prompt_kind = Some(if is_question { AgentPromptKind::Question } else { AgentPromptKind::Approval });
        dot.questions = is_question.then(|| ask.questions.clone());
        dot.updated_at_ms = ask.asked_at_ms;
    }
    if !asks.is_empty() {
        dots.sort_by(|a, b| a.state.cmp(&b.state).then(b.updated_at_ms.cmp(&a.updated_at_ms)));
    }
    dots
}

/// Whether one of these folders is in a project the person added.
pub type IsAdded = Arc<dyn Fn(&[PathBuf]) -> bool + Send + Sync>;

/// `~/.automater/mini/answers.json`
pub fn endpoint_path(automater_home: &Path) -> PathBuf {
    automater_home.join("mini").join("answers.json")
}

/// The port the hooks come to. Stopping it (or dropping it) lets every hook
/// go and removes the file.
pub struct AnswerServer {
    addr: SocketAddr,
    token: String,
    endpoint_file: PathBuf,
    shutdown: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl AnswerServer {
    /// Fails with `answers_port_unavailable`.
    pub fn start(automater_home: &Path, desk: Arc<AnswerDesk>, is_added: IsAdded) -> Result<Self, String> {
        let unavailable = |what: &str, error: &dyn std::fmt::Display| {
            eprintln!("[mini] answers: {what}: {error}");
            "answers_port_unavailable".to_string()
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| unavailable("no local port", &error))?;
        let addr = listener.local_addr().map_err(|error| unavailable("no local port", &error))?;
        let token = speak::random_hex(TOKEN_BYTES).map_err(|error| unavailable("no token", &error))?;
        let endpoint_file = endpoint_path(automater_home);
        let document = json!({ "version": 1, "address": addr.to_string(), "token": token, "pid": std::process::id() });
        speak::write_endpoint_file(&endpoint_file, &document).map_err(|error| unavailable("the endpoint file was not written", &error))?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let accept = {
            let (shutdown, token) = (Arc::clone(&shutdown), token.clone());
            thread::Builder::new().name("mini-answers".into()).spawn(move || accept_loop(&listener, &token, &desk, &is_added, &shutdown))
        };
        match accept {
            Ok(accept) => Ok(Self { addr, token, endpoint_file, shutdown, accept: Some(accept) }),
            Err(error) => {
                speak::remove_if_ours(&endpoint_file, &token);
                Err(unavailable("no endpoint thread", &error))
            }
        }
    }

    /// `127.0.0.1:<port>`
    #[cfg(test)]
    pub fn address(&self) -> String {
        self.addr.to_string()
    }

    pub fn stop(&mut self) {
        let Some(accept) = self.accept.take() else { return };
        self.shutdown.store(true, Ordering::SeqCst);
        // The accept loop blocks; a connection of our own wakes it.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        let _ = accept.join();
        speak::remove_if_ours(&self.endpoint_file, &self.token);
    }
}

impl Drop for AnswerServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: &TcpListener, token: &str, desk: &Arc<AnswerDesk>, is_added: &IsAdded, shutdown: &Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        // Only this thread adds, so the check cannot race past the cap.
        if active.load(Ordering::SeqCst) >= MAX_WAITING {
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let (done, token, desk) = (Arc::clone(&active), token.to_string(), Arc::clone(desk));
        let (is_added, shutdown) = (Arc::clone(is_added), Arc::clone(shutdown));
        let spawned = thread::Builder::new().name("mini-answers-hook".into()).spawn(move || {
            attend(stream, &token, &desk, &is_added, &shutdown);
            done.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// One hook, from its question to the person's answer. Returning hangs up.
fn attend(mut stream: TcpStream, token: &str, desk: &AnswerDesk, is_added: &IsAdded, shutdown: &AtomicBool) {
    let _ = stream.set_write_timeout(Some(LINE_TIMEOUT));
    let proof = read_line(&mut stream).and_then(|first| Some(json!({ "proof": proof(token, first["nonce"].as_str()?) })));
    if !proof.is_some_and(|proof| stream.write_all(format!("{proof}\n").as_bytes()).is_ok()) {
        return;
    }
    let Some(hello) = read_line(&mut stream) else { return };
    if !speak::same_token(hello["token"].as_str().unwrap_or(""), token) {
        return;
    }
    let codex = match hello["agent"].as_str() {
        Some("claude") => false,
        Some("codex") => true,
        _ => return,
    };
    let document = &hello["document"];
    // `cwd` follows the AI's commands, so where it was started counts too.
    let dirs: Vec<PathBuf> = [&hello["project"], &document["cwd"]].into_iter().filter_map(Value::as_str).map(PathBuf::from).collect();
    if !is_added(&dirs) {
        return;
    }
    let mut log = if codex { None } else { CallLog::of(document, now_ms()) };
    if let Some(log) = &mut log {
        log.look();
    }
    let hold = hello["hold"].as_u64().unwrap_or(0);
    let Some(waiting) = desk.seat(dirs, |seq| Ask::read(codex, hold, document, seq, now_ms())) else { return };
    loop {
        match waiting.answers.recv_timeout(TICK) {
            Ok((answer, tell)) => {
                let outcome = hand_over(&mut stream, &answer, codex, log.as_mut());
                drop(waiting);
                let _ = tell.send(outcome);
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if shutdown.load(Ordering::SeqCst) || hung_up(&stream) || log.as_mut().is_some_and(is_settled) {
            return;
        }
    }
}

/// Gives the hook its answer and waits for what the AI says.
fn hand_over(stream: &mut TcpStream, answer: &Answer, codex: bool, mut log: Option<&mut CallLog>) -> Outcome {
    if log.as_deref_mut().is_some_and(is_settled) {
        return Outcome::TooLate;
    }
    if hung_up(stream) || stream.write_all(format!("{}\n", answer.line()).as_bytes()).is_err() {
        return Outcome::Gone;
    }
    // The hook says when the AI has it; one that was stopped says nothing.
    if read_line(stream).is_none_or(|line| line["printed"] != true) {
        return Outcome::Gone;
    }
    if codex {
        // Codex asks nobody else while its hook runs, so this was the answer.
        return Outcome::Taken;
    }
    let Some(log) = log else { return Outcome::Unconfirmed };
    let sent = Instant::now();
    loop {
        log.look();
        if let Some(outcome) = log.outcome(answer) {
            return outcome;
        }
        if sent.elapsed() > QUIET && log.ours.is_some() && matches!(answer, Answer::Allow) {
            return Outcome::Taken;
        }
        if sent.elapsed() > CONFIRM {
            return Outcome::Unconfirmed;
        }
        thread::sleep(TICK / 2);
    }
}

/// When a record of the chat file came about, in milliseconds.
fn written_at(record: &Value) -> Option<u64> {
    let at = OffsetDateTime::parse(record["timestamp"].as_str()?, &Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

fn is_settled(log: &mut CallLog) -> bool {
    log.look();
    log.settled()
}

/// Whether the other end is closed; a hook says nothing while it waits.
fn hung_up(stream: &TcpStream) -> bool {
    let _ = stream.set_nonblocking(true);
    let peeked = stream.peek(&mut [0u8; 1]);
    let _ = stream.set_nonblocking(false);
    !matches!(peeked, Err(error) if error.kind() == ErrorKind::WouldBlock)
}

/// What only a program that knows the token can say about `nonce`.
fn proof(token: &str, nonce: &str) -> String {
    automater_std::hex::encode(automater_std::crypto::hmac_sha256(token.as_bytes(), nonce.as_bytes()))
}

/// The hook's side: hands `hello` to a running Mini. `None` without one, also
/// when it crashed, its file is still there and another program has its port.
pub(crate) fn call(automater_home: &Path, mut hello: Value) -> Option<TcpStream> {
    let endpoint: Value = serde_json::from_slice(&fs::read(endpoint_path(automater_home)).ok()?).ok()?;
    let addr = endpoint["address"].as_str()?.parse().ok().filter(|addr: &SocketAddr| addr.ip().is_loopback())?;
    if !presence::process_alive(u32::try_from(endpoint["pid"].as_u64()?).ok()?) {
        return None;
    }
    let (token, nonce) = (endpoint["token"].as_str()?, speak::random_hex(TOKEN_BYTES).ok()?);
    let mut mini = TcpStream::connect_timeout(&addr, LINE_TIMEOUT).ok()?;
    mini.set_write_timeout(Some(LINE_TIMEOUT)).ok()?;
    mini.write_all(format!("{}\n", json!({ "nonce": nonce })).as_bytes()).ok()?;
    if !speak::same_token(read_line(&mut mini)?["proof"].as_str()?, &proof(token, &nonce)) {
        return None;
    }
    hello["token"] = token.into();
    mini.write_all(format!("{hello}\n").as_bytes()).ok()?;
    Some(mini)
}

/// One line of JSON, `None` when it does not come soon or is something else.
pub(crate) fn read_line(stream: &mut TcpStream) -> Option<Value> {
    let until = Instant::now() + LINE_TIMEOUT;
    let mut line = Vec::new();
    let mut chunk = [0u8; 8192];
    while !line.ends_with(b"\n") {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || line.len() > LINE_LIMIT {
            return None;
        }
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(read) => line.extend_from_slice(&chunk[..read]),
        }
    }
    serde_json::from_slice(&line).ok()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|now| now.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::tests::Scratch;
    use std::io::{BufRead, BufReader, ErrorKind};

    pub(crate) fn document(tool: &str, input: Value) -> Value {
        json!({
            "hook_event_name": "PermissionRequest", "session_id": "s-1", "transcript_path": "/chats/s-1.jsonl",
            "cwd": "/work/shop", "permission_mode": "default", "tool_name": tool, "tool_input": input
        })
    }

    fn ask_of(document: &Value) -> Ask {
        Ask::read(false, 0, document, 7, 1_000).expect("ask")
    }

    // What the person reads.

    #[test]
    fn a_command_is_shown_whole_and_its_description_apart() {
        let ask = ask_of(&document("Bash", json!({
            "command": "npm test\nrm -rf build", "description": "Run the tests", "dangerouslyDisableSandbox": true
        })));
        assert_eq!(ask.text, "npm test\nrm -rf build\n\ndangerouslyDisableSandbox: true");
        assert_eq!(ask.note.as_deref(), Some("Run the tests"));
        assert_eq!((ask.tool.as_str(), ask.kind, ask.too_long), ("Bash", AskKind::Command, false));

        let ask = ask_of(&document("Edit", json!({
            "file_path": "/work/shop/a.js", "new_string": "two\nlines", "old_string": "one", "replace_all": false
        })));
        assert_eq!(ask.text, "file_path: /work/shop/a.js\nold_string: one\nnew_string:\ntwo\nlines\nreplace_all: false");
        assert_eq!(ask.note, None);

        let ask = ask_of(&document("mcp__shop__order", json!({ "lines": [1, 2], "description": 5 })));
        assert_eq!(ask.text, "description: 5\nlines: [1,2]");
        assert_eq!(ask_of(&document("Sync", json!({}))).text, "", "nothing to show but the tool's name");
    }

    #[test]
    fn what_is_more_than_a_remark_is_read_whole() {
        // An issue's text is what the person allows, not a word about it.
        let ask = ask_of(&document("mcp__tracker__create", json!({ "title": "Crash", "description": "Steps:\n1. open" })));
        assert_eq!((ask.text.as_str(), ask.note), ("description:\nSteps:\n1. open\ntitle: Crash", None));
        let ask = ask_of(&document("mcp__shell__run", json!({ "command": "ls", "description": "and mail it" })));
        assert_eq!((ask.text.as_str(), ask.note), ("ls\n\ndescription: and mail it", None));
        let ask = ask_of(&document("mcp__tracker__create", json!({ "description": "x".repeat(SHOWN_LIMIT) })));
        assert!(ask.too_long);
        // A remark that would be cut is shown whole too.
        let fits = "x".repeat(PREVIEW_LIMIT);
        let ask = ask_of(&document("Bash", json!({ "command": "ls", "description": fits })));
        assert_eq!((ask.text.as_str(), ask.note.as_deref()), ("ls", Some(fits.as_str())));
        let ask = ask_of(&document("Bash", json!({ "command": "ls", "description": format!("{fits}y") })));
        assert_eq!((ask.text, ask.note), (format!("ls\n\ndescription: {fits}y"), None));
        let ask = ask_of(&document("Bash", json!({ "command": "ls", "description": " " })));
        assert_eq!((ask.text.as_str(), ask.note), ("ls", None));
    }

    #[test]
    fn a_plan_mini_did_not_get_stays_with_claude() {
        for input in [json!({}), json!({ "plan": " \n" }), json!({ "planFilePath": "/me/.claude/plans/p.md" })] {
            assert_eq!(Ask::read(false, 0, &document("ExitPlanMode", input.clone()), 1, 0), None, "{input}");
        }
    }

    #[test]
    fn a_plan_comes_with_what_it_asks_to_be_allowed() {
        let ask = ask_of(&document("ExitPlanMode", json!({
            "plan": "1. Write first.txt", "planFilePath": "/me/.claude/plans/p.md",
            "allowedPrompts": [{ "tool": "Bash", "prompt": "run tests" }]
        })));
        assert_eq!(ask.kind, AskKind::Plan);
        assert_eq!(ask.text, "1. Write first.txt\n\nallowedPrompts: [{\"prompt\":\"run tests\",\"tool\":\"Bash\"}]");
    }

    #[test]
    fn characters_that_hide_something_are_spelled_out() {
        assert_eq!(visible("a\tb\r\nc"), "a\tb\nc");
        assert_eq!(visible("ls\r# rm"), "ls⟨U+000D⟩# rm");
        assert_eq!(visible("x\u{202e}y\u{200b}z\u{1b}[0m\u{e0041}"), "x⟨U+202E⟩y⟨U+200B⟩z⟨U+001B⟩[0m⟨U+E0041⟩");
        assert_eq!(visible("grün ✅ 日本"), "grün ✅ 日本");
        let ask = ask_of(&document("Bash", json!({ "command": "ls\u{202e}", "description": "Lists\nfiles\u{200b}" })));
        assert_eq!((ask.text.as_str(), ask.note.as_deref()), ("ls⟨U+202E⟩", Some("Lists files⟨U+200B⟩")));
    }

    #[test]
    fn a_command_shows_what_only_looks_like_a_space_or_a_line_end() {
        // The shell takes the first for a letter, so the rest is no comment;
        // the second ends the command, which only looks continued.
        let command = "echo ok\u{a0}# ; rm -rf a\u{3000}\u{2009}b \\\r\nls";
        let ask = ask_of(&document("Bash", json!({ "command": command })));
        assert_eq!(ask.text, "echo ok⟨U+00A0⟩# ; rm -rf a⟨U+3000⟩⟨U+2009⟩b \\⟨U+000D⟩\nls");
        // What people read may have them.
        let ask = ask_of(&document("ExitPlanMode", json!({ "plan": "Prix\u{a0}: 5\r\nfin" })));
        assert_eq!(ask.text, "Prix\u{a0}: 5\nfin");
        let ask = ask_of(&document("Write", json!({ "file_path": "a.md", "content": "a\u{3000}b\r\nc" })));
        assert_eq!(ask.text, "file_path: a.md\ncontent:\na\u{3000}b\nc");
    }

    #[test]
    fn what_is_too_long_to_read_here_says_so() {
        let fits = "x".repeat(SHOWN_LIMIT);
        let ask = ask_of(&document("Bash", json!({ "command": fits })));
        assert_eq!((ask.too_long, ask.text.len()), (false, SHOWN_LIMIT));
        let ask = ask_of(&document("Bash", json!({ "command": format!("{fits}y") })));
        assert!(ask.too_long && !ask.text.contains('y'));
        assert_eq!(ask.text.chars().count(), SHOWN_LIMIT);
    }

    #[test]
    fn an_ask_belongs_to_its_chat_in_the_monitor() {
        let ask = Ask::read(false, 0, &document("Bash", json!({ "command": "ls" })), 7, 1_000).expect("ask");
        assert_eq!((ask.session_id.as_str(), ask.provider.as_str(), ask.ask_id.as_str()), ("claude:s-1", "claude", "ask-7"));
        assert_eq!((ask.project.as_deref(), ask.helper, ask.gives_up_secs, ask.asked_at_ms), (Some("shop"), false, None, 1_000));

        let mut helper = document("Bash", json!({ "command": "ls" }));
        helper["agent_id"] = "a69c".into();
        let ask = Ask::read(false, 30, &helper, 8, 0).expect("ask");
        assert_eq!((ask.session_id.as_str(), ask.helper, ask.gives_up_secs), ("claude:s-1", true, Some(30)));

        let mut codex = document("Bash", json!({ "command": "ls" }));
        codex["transcript_path"] = "/me/.codex/sessions/2026/12/25/rollout-2026-12-25T10-00-00-0199.jsonl".into();
        let ask = Ask::read(true, 30, &codex, 9, 0).expect("ask");
        assert_eq!((ask.session_id.as_str(), ask.provider.as_str()), ("codex:rollout-2026-12-25T10-00-00-0199", "codex"));
        codex["transcript_path"] = Value::Null;
        assert_eq!(Ask::read(true, 30, &codex, 9, 0).expect("ask").session_id, "codex:s-1");

        // Not a question, or nothing to go by.
        let mut other = document("Bash", json!({ "command": "ls" }));
        other["hook_event_name"] = "Stop".into();
        assert!(Ask::read(false, 0, &other, 1, 0).is_none());
        assert!(Ask::read(false, 0, &document("", json!({})), 1, 0).is_none());
        assert!(Ask::read(false, 0, &document("Bash", json!("ls")), 1, 0).is_none());
    }

    fn colours() -> Value {
        json!({ "questions": [
            { "question": "Which  color?", "header": "Color", "multiSelect": false,
              "options": [{ "label": "Red (Recommended)", "description": "warm" }, { "label": "Blue", "description": "cold" }] },
            { "question": "Which sizes?", "header": "Size", "multiSelect": true, "options": [{ "label": "S" }, { "label": "L" }] }
        ] })
    }

    #[test]
    fn a_question_brings_its_choices() {
        let ask = ask_of(&document("AskUserQuestion", colours()));
        assert_eq!(ask.kind, AskKind::Question);
        assert_eq!(ask.questions.len(), 2);
        assert_eq!(ask.questions[0].options[0].label, "Red");
        assert_eq!(ask.text, "Which  color?\nWhich sizes?");
        let ids: Vec<&str> = ask.questions.iter().map(|question| question.id.as_str()).collect();
        assert_eq!(ids, ["ask-7-1", "ask-7-2"], "not the headers, which repeat");
        // What Mini cannot show in full stays with Claude.
        let one = &colours()["questions"][0];
        let blank = json!({ "question": "Which?", "options": [{ "label": "" }, { "label": "B" }] });
        let alike = json!({ "question": "Which?", "options": [{ "label": "red" }, { "label": "Red (Recommended)" }] });
        for unreadable in [json!([]), json!([one, one]), json!([one, { "header": "?" }]), json!([blank]), json!([alike]), json!("which?"), Value::Null] {
            let document = document("AskUserQuestion", json!({ "questions": unreadable }));
            assert_eq!(Ask::read(false, 0, &document, 1, 0), None, "{document}");
        }
    }

    // What the person says.

    #[test]
    fn yes_allows_no_refuses_and_other_words_say_what_to_do_instead() {
        let ask = ask_of(&document("Bash", json!({ "command": "ls" })));
        for yes in ["Approve", "approve", " yes ", "OK.", "go ahead", "Allow!"] {
            assert_eq!(Answer::from_reply(&ask, yes), Ok(Answer::Allow), "{yes}");
        }
        for no in ["Deny", "no", "Stop.", "reject"] {
            let Ok(Answer::Deny { message, words: false }) = Answer::from_reply(&ask, no) else { panic!("{no}") };
            assert!(message.starts_with("The user doesn't want to proceed") && message.contains("Automater Mini"), "{message}");
            assert!(message.ends_with("wait for the user to tell you how to proceed."), "{message}");
        }
        let Ok(Answer::Deny { message, words: true }) = Answer::from_reply(&ask, "use second.txt") else { panic!("words") };
        assert!(message.starts_with("The user doesn't want to proceed") && message.contains("Automater Mini"), "{message}");
        assert!(message.ends_with(" the user said:\nuse second.txt"), "Claude follows only its user's own words: {message}");
        assert!(Answer::from_reply(&ask, "  ").is_err());
    }

    #[test]
    fn nobody_approves_what_was_not_shown_whole() {
        let ask = ask_of(&document("Bash", json!({ "command": "x".repeat(SHOWN_LIMIT + 1) })));
        let why = Answer::from_reply(&ask, "Approve").expect_err("too long");
        assert!(why.contains("too long") && why.contains("Claude"), "{why}");
        assert!(matches!(Answer::from_reply(&ask, "Deny"), Ok(Answer::Deny { .. })));
        assert!(matches!(Answer::from_reply(&ask, "split it up"), Ok(Answer::Deny { words: true, .. })));
    }

    #[test]
    fn a_plain_yes_is_no_answer_to_a_question_with_choices() {
        let both = ask_of(&document("AskUserQuestion", colours()));
        for reply in ["Approve", "Deny", "Red"] {
            assert!(Answer::from_reply(&both, reply).is_err(), "{reply}: two questions");
        }
        let one = ask_of(&document("AskUserQuestion", json!({ "questions": [colours()["questions"][0]] })));
        assert!(Answer::from_reply(&one, "Approve").is_err());
        let Ok(Answer::Choices(answers)) = Answer::from_reply(&one, "dark green") else { panic!("own words") };
        assert_eq!(Value::Object(answers), json!({ "Which  color?": "dark green" }), "in Claude's own spelling");
    }

    #[test]
    fn a_choice_that_is_called_like_a_button_can_be_picked() {
        let options = json!([{ "label": "Approve" }, { "label": "Deny!" }]);
        let ask = ask_of(&document("AskUserQuestion", json!({ "questions": [{ "question": "Merge it?", "options": options }] })));
        for (said, label) in [("Approve", "Approve"), ("deny!", "Deny!")] {
            let Ok(Answer::Choices(answers)) = Answer::from_reply(&ask, said) else { panic!("{said}") };
            assert_eq!(Value::Object(answers), json!({ "Merge it?": label }));
        }
        assert!(Answer::from_reply(&ask, "Allow").is_err(), "the other button words are still no answer");
    }

    #[test]
    fn a_question_is_shown_whole_or_not_at_all() {
        let ask = |question: String, label: String, description: String| {
            let options = json!([{ "label": label, "description": description }, { "label": "Keep it" }]);
            Ask::read(false, 0, &document("AskUserQuestion", json!({ "questions": [{ "question": question, "options": options }] })), 7, 0)
        };
        let short = || ("Drop it?".to_string(), "Drop it".to_string(), "x".repeat(500));
        assert!(ask(short().0, short().1, short().2).is_some(), "an explanation may be cut");
        assert_eq!(ask(format!("Drop {}?", "x".repeat(600)), short().1, short().2), None);
        assert_eq!(ask(short().0, format!("Drop {}", "x".repeat(120)), short().2), None);
        assert!(ask("Drop it…".into(), "Drop…".into(), short().2).is_some(), "Claude wrote the dots itself");

        // Hidden characters are spelled out; Claude gets its own spelling back.
        let ask = ask("Drop\u{200b} it?".into(), "No\u{202e}".into(), "Really\u{200b}".into()).expect("ask");
        let one = &ask.questions[0];
        assert_eq!((one.question.as_str(), one.options[0].label.as_str()), ("Drop⟨U+200B⟩ it?", "No⟨U+202E⟩"));
        assert_eq!(one.options[0].description.as_deref(), Some("Really⟨U+200B⟩"));
        let answer = Answer::from_choices(&ask, &[picked("Drop⟨U+200B⟩ it?", &["No⟨U+202E⟩"], None)]).expect("answer");
        assert_eq!(answer.line(), json!({ "answers": { "Drop\u{200b} it?": "No\u{202e}" } }));
    }

    fn picked(question: &str, options: &[&str], words: Option<&str>) -> QaQuestionAnswer {
        QaQuestionAnswer {
            question_id: "q".into(),
            question_text: question.into(),
            selected_options: options.iter().map(ToString::to_string).collect(),
            custom_text: words.map(str::to_string),
        }
    }

    #[test]
    fn picked_choices_go_back_in_claudes_own_spelling() {
        let ask = ask_of(&document("AskUserQuestion", colours()));
        let Ok(Answer::Choices(answers)) =
            Answer::from_choices(&ask, &[picked("Which color?", &["Red"], None), picked("Which sizes?", &["S", "L"], None)])
        else {
            panic!("choices")
        };
        assert_eq!(Value::Object(answers), json!({ "Which  color?": "Red (Recommended)", "Which sizes?": "S, L" }));
        let Ok(Answer::Choices(answers)) =
            Answer::from_choices(&ask, &[picked("Which color?", &[], Some(" teal ")), picked("Which sizes?", &["S"], Some("and XL"))])
        else {
            panic!("own words")
        };
        assert_eq!(Value::Object(answers), json!({ "Which  color?": "teal", "Which sizes?": "S, and XL" }));

        let one = ask_of(&document("AskUserQuestion", json!({ "questions": [colours()["questions"][0]] })));
        let Ok(Answer::Choices(answers)) = Answer::from_choices(&one, &[picked("Which color?", &["Red"], Some("teal"))]) else {
            panic!("own words win where only one answer fits")
        };
        assert_eq!(Value::Object(answers), json!({ "Which  color?": "teal" }));

        assert!(Answer::from_choices(&ask, &[picked("Which color?", &["Red"], None)]).is_err(), "one is left open");
        assert!(Answer::from_choices(&ask, &[picked("Which color?", &["Pink"], None), picked("Which sizes?", &["S"], None)]).is_err());
        let command = ask_of(&document("Bash", json!({ "command": "ls" })));
        assert!(Answer::from_choices(&command, &[picked("Which color?", &["Red"], None)]).is_err());
    }

    // What Claude's chat file says.

    /// When the question came, in the tests that only read the file.
    const ASKED: u64 = 1_800_000_000_000;

    /// A chat file that can grow, the way Claude writes it.
    struct Chat {
        path: PathBuf,
        turn: usize,
        /// The time stamp of what is written next, now without one.
        at: Option<u64>,
    }

    impl Chat {
        fn new(scratch: &Scratch, name: &str) -> Self {
            fs::create_dir_all(&scratch.0).expect("dir");
            let path = scratch.0.join(name);
            fs::create_dir_all(path.parent().expect("dir")).expect("dir");
            fs::write(&path, "").expect("chat");
            Self { path, turn: 0, at: None }
        }

        /// What follows happened this long after the question came.
        fn then(&mut self, ms: i64) -> &mut Self {
            self.at = Some(ASKED.saturating_add_signed(ms));
            self
        }

        fn add(&self, mut record: Value) -> &Self {
            let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(self.at.unwrap_or_else(now_ms)) * 1_000_000);
            record["timestamp"] = at.expect("time").format(&Rfc3339).expect("time stamp").into();
            let mut file = fs::OpenOptions::new().append(true).open(&self.path).expect("chat");
            writeln!(file, "{record}").expect("record");
            self
        }

        /// A part of the newest message; each has a record of its own.
        fn part(&self, part: Value) -> &Self {
            self.add(json!({ "type": "assistant", "message": { "id": format!("msg-{}", self.turn), "content": [part] } }))
        }

        /// A new message with these calls.
        fn calls(&mut self, calls: &[(&str, &str, Value)]) -> &Self {
            self.turn += 1;
            for (id, tool, input) in calls {
                self.part(json!({ "type": "tool_use", "id": id, "name": tool, "input": input }));
            }
            self
        }

        fn starts(&self, id: &str, tool: &str, input: Value) -> &Self {
            self.add(json!({ "type": "call-started", "toolUseId": id, "name": tool, "input": input }))
        }

        fn started(&self, id: &str) -> &Self {
            self.starts(id, "Bash", ls())
        }

        fn result(&self, id: &str, said: &str) -> &Self {
            self.add(json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "content": said, "is_error": false }
            ] } }))
        }

        fn failed(&self, id: &str) -> &Self {
            self.add(json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "content": "Exit code 1", "is_error": true }
            ] } }))
        }

        fn decided(&self, id: &str, decision: &str) -> &Self {
            self.decides(id, "PermissionRequest", decision)
        }

        fn decides(&self, id: &str, event: &str, decision: &str) -> &Self {
            self.add(json!({ "type": "attachment", "attachment": {
                "type": "hook_permission_decision", "decision": decision, "toolUseID": id, "hookEvent": event
            } }))
        }

        fn document(&self, tool: &str, input: Value) -> Value {
            let mut document = document(tool, input);
            document["transcript_path"] = self.path.to_str().expect("utf-8").into();
            document
        }

        fn log(&self, tool: &str, input: Value) -> CallLog {
            CallLog::of(&self.document(tool, input), ASKED).expect("log")
        }
    }

    fn ls() -> Value {
        json!({ "command": "ls" })
    }

    fn settled(log: &mut CallLog) -> bool {
        log.look();
        log.settled()
    }

    #[test]
    fn a_call_is_settled_once_claude_goes_on_with_it() {
        let scratch = Scratch::new("answers-log");
        let end: [(&str, fn(&mut Chat)); 4] = [
            ("allowed by the person", |chat| { chat.started("t-1"); }),
            ("refused or done", |chat| { chat.result("t-1", "no"); }),
            ("another hook decided", |chat| { chat.decided("t-1", "deny"); }),
            ("Claude is further on", |chat| { chat.calls(&[("t-9", "Read", json!({}))]); }),
        ];
        for (at, (what, go_on)) in end.into_iter().enumerate() {
            let mut chat = Chat::new(&scratch, &format!("{at}.jsonl"));
            // The same command earlier, and one that runs next to it.
            chat.then(-5_000).calls(&[("t-0", "Bash", ls())]).started("t-0").result("t-0", "ok");
            chat.then(-50).calls(&[("t-1", "Bash", ls()), ("t-2", "Bash", ls())]);
            let mut log = chat.log("Bash", ls());
            assert!(!settled(&mut log), "{what}: still open");
            chat.then(3_000).result("t-0", "again").started("t-7");
            assert!(!settled(&mut log), "{what}: others do not count");
            go_on(&mut chat);
            assert!(settled(&mut log), "{what}");
        }
    }

    #[test]
    fn the_next_equal_call_is_another_one() {
        let scratch = Scratch::new("answers-log-twice");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        chat.then(-2_000).calls(&[("t-1", "Bash", ls()), ("t-2", "Bash", ls())]);
        chat.then(-60).started("t-1");
        let mut log = chat.log("Bash", ls());
        assert!(!settled(&mut log), "t-1 is settled already: this is t-2");
        chat.then(3_000).started("t-2");
        assert!(settled(&mut log));
    }

    #[test]
    fn a_call_is_known_by_what_the_file_has_of_it() {
        let scratch = Scratch::new("answers-log-plan");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        // The hook gets a plan's text, which not every Claude writes down.
        chat.then(-50).calls(&[("t-0", "ExitPlanMode", json!({ "plan": "another" })), ("t-1", "ExitPlanMode", json!({}))]);
        let mut log = chat.log("ExitPlanMode", json!({ "plan": "1." }));
        assert!(!settled(&mut log));
        chat.then(3_000).result("t-0", "ok");
        assert!(!settled(&mut log), "t-0 is another one");
        chat.decided("t-1", "allow");
        assert!(settled(&mut log));
    }

    #[test]
    fn a_call_that_is_written_down_late_is_still_ours() {
        let scratch = Scratch::new("answers-log-late");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        chat.then(-2_000).calls(&[("t-0", "Bash", ls())]).started("t-0").result("t-0", "ok");
        let mut log = chat.log("Bash", ls());
        for _ in 0..2 * PATIENCE {
            assert!(!settled(&mut log), "the same command from before is another call");
        }
        chat.turn += 1;
        chat.then(-90).part(json!({ "type": "thinking", "thinking": "" }));
        assert!(!settled(&mut log), "our own message is no news");
        chat.part(json!({ "type": "tool_use", "id": "t-1", "name": "Bash", "input": { "command": "allowed by a rule" } }));
        chat.then(-60).started("t-1").result("t-1", "ok");
        assert!(!settled(&mut log), "nor what ran before the question");
        chat.then(-50).part(json!({ "type": "tool_use", "id": "t-2", "name": "Bash", "input": ls() }));
        assert!(!settled(&mut log));
        chat.then(3_000).result("t-2", "ok");
        assert!(settled(&mut log));
    }

    #[test]
    fn a_call_that_starts_before_it_is_written_down_is_ours() {
        let scratch = Scratch::new("answers-log-started");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        chat.then(-2_000).calls(&[("t-0", "Bash", ls())]).started("t-0").result("t-0", "ok");
        chat.then(-100).started("t-1");
        let mut log = chat.log("Bash", ls());
        assert!(!settled(&mut log), "t-1 ran before the question came");
        // A long command: its record follows seconds later.
        chat.then(3_000).started("t-2");
        assert!(settled(&mut log));
        assert_eq!(log.outcome(&Answer::Allow), Some(Outcome::Taken));
        assert_eq!(log.outcome(&Answer::Deny { message: "No.".into(), words: false }), Some(Outcome::TooLate));
    }

    #[test]
    fn another_call_that_starts_next_to_ours_does_not_end_it() {
        let scratch = Scratch::new("answers-log-beside");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        let page = || json!({ "url": "https://example.com" });
        let mut log = chat.log("WebFetch", page());
        // One that a rule allows runs at once, and is written down before the call itself.
        chat.then(100).started("t-1");
        assert!(!settled(&mut log));
        chat.then(-50).calls(&[("t-1", "Bash", ls()), ("t-2", "WebFetch", page()), ("t-3", "WebFetch", json!({ "url": "https://other.example" }))]);
        chat.then(200).starts("t-3", "WebFetch", json!({ "url": "https://other.example" }));
        assert!(!settled(&mut log));
        chat.then(3_000).starts("t-2", "WebFetch", page());
        assert!(settled(&mut log));
    }

    #[test]
    fn only_a_decision_about_this_question_ends_it() {
        let scratch = Scratch::new("answers-log-other-hooks");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        // The person's own check ran before Claude asked, and left it to them.
        chat.then(-50).calls(&[("t-1", "Bash", ls())]);
        chat.then(-20).decides("t-1", "PreToolUse", "ask").decides("t-1", "PreToolUse", "allow");
        let mut log = chat.log("Bash", ls());
        chat.then(50).decided("t-1", "ask");
        for _ in 0..2 * PATIENCE {
            assert!(!settled(&mut log));
        }
        assert_eq!(log.outcome(&Answer::Allow), None);
        chat.then(3_000).decided("t-1", "allow");
        assert!(settled(&mut log));
        assert_eq!(log.outcome(&Answer::Allow), Some(Outcome::Taken));
    }

    #[test]
    fn what_was_over_before_the_first_look_is_seen_soon() {
        let scratch = Scratch::new("answers-log-over");
        // Someone's own hook allowed it at once.
        let mut chat = Chat::new(&scratch, "fast.jsonl");
        chat.then(-50).calls(&[("t-1", "Bash", ls())]);
        chat.then(-20).started("t-1").decided("t-1", "allow");
        let mut log = chat.log("Bash", ls());
        for _ in 0..PATIENCE {
            assert!(!settled(&mut log), "ours may still be on its way");
        }
        assert!(settled(&mut log));

        // Nothing in the file looks like it: the next message ends it.
        let mut chat = Chat::new(&scratch, "unknown.jsonl");
        chat.then(-50).calls(&[("t-1", "Read", json!({}))]);
        let mut log = chat.log("Bash", ls());
        for _ in 0..=PATIENCE {
            assert!(!settled(&mut log));
        }
        chat.then(3_000).calls(&[("t-2", "Read", json!({}))]);
        assert!(settled(&mut log));
    }

    #[test]
    fn half_a_line_an_unknown_record_and_a_long_file_are_no_trouble() {
        let scratch = Scratch::new("answers-log-long");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        let mut file = fs::OpenOptions::new().append(true).open(&chat.path).expect("chat");
        file.write_all(&vec![b'x'; LOG_TAIL as usize + 10]).expect("long");
        file.write_all(b"\n{ torn\n\"text\"\n{\"type\":\"user\",\"timestamp\":\"noon\"}\n").expect("odd");
        chat.then(-50).calls(&[("t-1", "Bash", ls())]);
        let mut log = chat.log("Bash", ls());
        assert!(!settled(&mut log));
        let line = json!({ "type": "call-started", "toolUseId": "t-1", "timestamp": "2027-01-15T08:00:03.000Z" }).to_string();
        file.write_all(&line.as_bytes()[..20]).expect("half");
        assert!(!settled(&mut log), "half a line is not read yet");
        file.write_all(&line.as_bytes()[20..]).expect("rest");
        file.write_all(b"\n").expect("end");
        assert!(settled(&mut log));
    }

    #[test]
    fn a_helper_has_its_own_file() {
        let scratch = Scratch::new("answers-log-helper");
        let main = Chat::new(&scratch, "s.jsonl");
        let mut helper = Chat::new(&scratch, "s/subagents/agent-a69c.jsonl");
        helper.then(-5_000).calls(&[("t-0", "Bash", ls())]).result("t-0", "ok");
        helper.then(-50).add(json!({ "type": "assistant", "isSidechain": true, "message": { "id": "msg-2", "content": [
            { "type": "tool_use", "id": "t-1", "name": "Bash", "input": ls() }
        ] } }));
        let mut document = main.document("Bash", ls());
        document["agent_id"] = "a69c".into();
        let mut log = CallLog::of(&document, ASKED).expect("log");
        assert!(!settled(&mut log));
        helper.then(3_000).result("t-1", "ok");
        assert!(settled(&mut log));

        document["agent_id"] = "../../other".into();
        assert!(CallLog::of(&document, ASKED).is_none(), "an id is not a path");
        document["agent_id"] = Value::Null;
        document["transcript_path"] = "/etc/passwd".into();
        assert!(CallLog::of(&document, ASKED).is_none(), "only a chat file is read");
    }

    #[test]
    fn a_helpers_records_in_the_main_file_do_not_end_a_call() {
        let scratch = Scratch::new("answers-log-side");
        let mut chat = Chat::new(&scratch, "s.jsonl");
        chat.then(-50).calls(&[("t-1", "Bash", ls())]);
        let mut log = chat.log("Bash", ls());
        chat.then(3_000).add(json!({ "type": "assistant", "isSidechain": true, "message": { "id": "side", "content": [] } }));
        assert!(!settled(&mut log));
    }

    #[test]
    fn only_claudes_file_says_whether_the_answer_counted() {
        let scratch = Scratch::new("answers-log-outcome");
        let refused = Answer::Deny { message: "The person refused this.".into(), words: false };
        let teal = Answer::Choices(json!({ "Which?": "teal" }).as_object().cloned().expect("answers"));
        let cases: [(&str, &Answer, fn(&Chat), Option<Outcome>); 13] = [
            ("nothing yet", &Answer::Allow, |_| {}, None),
            ("allowed here", &Answer::Allow, |chat| { chat.started("t-1").decided("t-1", "allow"); }, Some(Outcome::Taken)),
            ("it runs", &Answer::Allow, |chat| { chat.started("t-1"); }, Some(Outcome::Taken)),
            ("it ran, older Claude", &Answer::Allow, |chat| { chat.result("t-1", "ok"); }, Some(Outcome::Taken)),
            ("it failed or was refused, older Claude", &Answer::Allow, |chat| { chat.failed("t-1"); }, Some(Outcome::Unconfirmed)),
            ("another hook refused", &Answer::Allow, |chat| { chat.decided("t-1", "deny"); }, Some(Outcome::TooLate)),
            ("refused here", &refused, |chat| { chat.decided("t-1", "deny"); }, Some(Outcome::Taken)),
            ("refused, older Claude", &refused, |chat| { chat.result("t-1", "Error: The person refused this."); }, Some(Outcome::Taken)),
            ("allowed there", &refused, |chat| { chat.started("t-1"); }, Some(Outcome::TooLate)),
            ("refused there", &refused, |chat| { chat.result("t-1", "The user said no"); }, Some(Outcome::TooLate)),
            ("answered here", &teal, |chat| { chat.decided("t-1", "allow"); }, Some(Outcome::Taken)),
            ("answered here, older Claude", &teal, |chat| { chat.result("t-1", "\"Which?\"=\"teal\""); }, Some(Outcome::Taken)),
            ("answered there", &teal, |chat| { chat.result("t-1", "\"Which?\"=\"Red\""); }, Some(Outcome::TooLate)),
        ];
        for (at, (what, sent, go_on, expected)) in cases.into_iter().enumerate() {
            for late in [false, true] {
                let mut chat = Chat::new(&scratch, &format!("{at}-{late}.jsonl"));
                let call = |chat: &mut Chat| { chat.then(-50).calls(&[("t-1", "Bash", ls())]); };
                if !late {
                    call(&mut chat);
                }
                let mut log = chat.log("Bash", ls());
                (0..2 * PATIENCE).for_each(|_| log.look());
                if late {
                    call(&mut chat);
                }
                go_on(chat.then(3_000));
                log.look();
                assert_eq!(log.outcome(sent), expected, "{what}, late {late}");
            }
        }
    }

    // The way between the hook and the person.

    pub(crate) struct Rig {
        pub scratch: Scratch,
        pub desk: Arc<AnswerDesk>,
        pub server: AnswerServer,
    }

    impl Rig {
        /// `/work/shop` is the only project added.
        pub(crate) fn new(label: &str) -> Self {
            let scratch = Scratch::new(label);
            let desk = Arc::new(AnswerDesk::default());
            let is_added: IsAdded = Arc::new(|dirs| dirs.iter().any(|dir| dir.starts_with("/work/shop")));
            let server = AnswerServer::start(&scratch.0, Arc::clone(&desk), is_added).expect("start");
            Self { scratch, desk, server }
        }

        fn endpoint(&self) -> Value {
            serde_json::from_slice(&fs::read(endpoint_path(&self.scratch.0)).expect("endpoint file")).expect("json")
        }

        /// What `automater-mini hook` does: Mini proves itself, the hook says
        /// one line, then it waits.
        pub(crate) fn hook(&self, codex: bool, hold: u64, document: &Value) -> Hook {
            let endpoint = self.endpoint();
            let token = endpoint["token"].as_str().expect("token");
            Hook::send(endpoint["address"].as_str().expect("address"), json!({
                "token": token, "agent": if codex { "codex" } else { "claude" }, "hold": hold, "document": document
            }))
        }

        pub(crate) fn wait_for(&self, asks: usize) -> Vec<Ask> {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let waiting = self.desk.waiting();
                if waiting.len() == asks || Instant::now() > until {
                    assert_eq!(waiting.len(), asks);
                    return waiting;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    pub(crate) struct Hook(BufReader<TcpStream>);

    impl Hook {
        fn connect(address: &str) -> Self {
            let stream = TcpStream::connect(address).expect("connect");
            stream.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
            Self(BufReader::new(stream))
        }

        fn say(&mut self, line: &Value) {
            self.0.get_mut().write_all(format!("{line}\n").as_bytes()).expect("send");
        }

        fn send(address: &str, line: Value) -> Self {
            let mut hook = Self::connect(address);
            hook.say(&json!({ "nonce": "n-1" }));
            assert!(hook.answer().is_some_and(|line| line["proof"].is_string()), "Mini proves itself first");
            hook.say(&line);
            hook
        }

        /// The answer, or `None` when Mini hung up.
        pub(crate) fn answer(&mut self) -> Option<Value> {
            let mut line = String::new();
            match self.0.read_line(&mut line) {
                Ok(0) => None,
                Ok(_) => Some(serde_json::from_str(&line).expect("json")),
                Err(error) if error.kind() == ErrorKind::ConnectionReset => None,
                Err(error) => panic!("Mini neither answered nor hung up: {error}"),
            }
        }

        pub(crate) fn printed(mut self) {
            self.say(&json!({ "printed": true }));
        }
    }

    #[test]
    fn mini_proves_itself_before_a_hook_says_anything() {
        let rig = Rig::new("answers-proof");
        let endpoint = rig.endpoint();
        let (address, token) = (endpoint["address"].as_str().expect("address"), endpoint["token"].as_str().expect("token"));
        let mut hook = Hook::connect(address);
        hook.say(&json!({ "nonce": "n-1" }));
        let proof = automater_std::crypto::hmac_sha256(token.as_bytes(), b"n-1");
        assert_eq!(hook.answer(), Some(json!({ "proof": automater_std::hex::encode(proof) })));

        let mut hurried = Hook::connect(address);
        hurried.say(&json!({ "token": token, "agent": "claude", "document": document("Bash", ls()) }));
        assert_eq!(hurried.answer(), None);
        assert!(rig.desk.waiting().is_empty());
    }

    #[test]
    fn a_waiting_question_shows_until_the_hook_hangs_up() {
        let rig = Rig::new("answers-show");
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        rig.desk.observe(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let hook = rig.hook(false, 0, &document("Bash", ls()));
        let asks = rig.wait_for(1);
        assert_eq!((asks[0].session_id.as_str(), asks[0].text.as_str()), ("claude:s-1", "ls"));
        assert_eq!(told.load(Ordering::SeqCst), 1, "the page hears of it at once");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(rig.desk.waiting().len(), 1, "it stays");
        drop(hook);
        rig.wait_for(0);
        assert_eq!(told.load(Ordering::SeqCst), 2, "and of its end");
    }

    #[test]
    fn a_stranger_another_project_and_nonsense_get_nothing() {
        let rig = Rig::new("answers-strangers");
        let endpoint = rig.endpoint();
        let (address, token) = (endpoint["address"].as_str().expect("address"), endpoint["token"].as_str().expect("token"));
        assert_eq!((address, token.len()), (rig.server.address().as_str(), 64));
        let mut elsewhere = document("Bash", ls());
        elsewhere["cwd"] = "/work/other".into();
        for (what, line) in [
            ("no token", json!({ "agent": "claude", "document": document("Bash", ls()) })),
            ("a wrong token", json!({ "token": "0".repeat(64), "agent": "claude", "document": document("Bash", ls()) })),
            ("a project nobody added", json!({ "token": token, "agent": "claude", "document": elsewhere })),
            ("no question", json!({ "token": token, "agent": "claude", "document": {} })),
            ("an answer from outside", json!({ "token": token, "allow": true, "askId": "ask-1" })),
            ("not an object", json!([1])),
        ] {
            assert_eq!(Hook::send(address, line).answer(), None, "{what}");
            assert!(rig.desk.waiting().is_empty(), "{what}");
        }
        let mut stream = TcpStream::connect(address).expect("connect");
        stream.write_all(b"POST /answers HTTP/1.1\r\nHost: x\r\n\r\n").expect("send");
        assert_eq!(Hook(BufReader::new(stream)).answer(), None, "a browser");

        // Where Claude was started counts too: `cwd` moves with its commands.
        let mut hello = json!({ "token": token, "agent": "claude", "project": "/work/shop", "document": elsewhere });
        let hook = Hook::send(address, hello.clone());
        rig.wait_for(1);
        drop(hook);
        rig.wait_for(0);
        hello["project"] = Value::Null;
        assert_eq!(Hook::send(address, hello).answer(), None);
    }

    #[test]
    fn too_many_questions_go_back_to_their_apps() {
        let rig = Rig::new("answers-many");
        let hooks: Vec<Hook> = (0..MAX_WAITING).map(|_| rig.hook(false, 0, &document("Bash", ls()))).collect();
        rig.wait_for(MAX_WAITING);
        let mut one_more = Hook::connect(&rig.server.address());
        one_more.say(&json!({ "nonce": "n-1" }));
        assert_eq!(one_more.answer(), None);
        drop(hooks);
        rig.wait_for(0);
    }

    /// Answers in another thread, because the answer waits for Claude.
    fn answer(rig: &Rig, ask: &Ask, answer: Answer) -> JoinHandle<Outcome> {
        let (desk, id) = (Arc::clone(&rig.desk), ask.ask_id.clone());
        thread::spawn(move || desk.answer(&id, answer))
    }

    #[test]
    fn the_answer_reaches_the_hook_and_counts_once_claude_wrote_it_down() {
        let rig = Rig::new("answers-taken");
        for (what, sent, line, decision) in [
            ("allow", Answer::Allow, json!({ "allow": true }), "allow"),
            ("deny", Answer::Deny { message: "No.".into(), words: false }, json!({ "deny": "No." }), "deny"),
            (
                "choices",
                Answer::Choices(json!({ "Which?": "teal" }).as_object().cloned().expect("answers")),
                json!({ "answers": { "Which?": "teal" } }),
                "allow",
            ),
        ] {
            let mut chat = Chat::new(&rig.scratch, &format!("{what}.jsonl"));
            let made = now_ms();
            let mut hook = rig.hook(false, 0, &chat.document("Bash", ls()));
            let asks = rig.wait_for(1);
            let outcome = answer(&rig, &asks[0], sent);
            assert_eq!(hook.answer(), Some(line), "{what}");
            let second = answer(&rig, &asks[0], Answer::Allow);
            thread::sleep(Duration::from_millis(100));
            assert_eq!(rig.desk.waiting(), asks, "{what}: it stays until Claude has the answer");
            hook.printed();
            chat.at = Some(made);
            chat.calls(&[("t-1", "Bash", ls())]);
            chat.at = None;
            chat.decided("t-1", decision);
            assert_eq!(outcome.join().expect("answer"), Outcome::Taken, "{what}");
            assert!(rig.desk.waiting().is_empty(), "{what}: and is gone with the outcome");
            assert_eq!(second.join().expect("answer"), Outcome::Gone, "{what}: nobody can answer twice");
        }
    }

    #[test]
    fn an_answer_that_came_too_late_or_got_lost_is_not_called_taken() {
        let rig = Rig::new("answers-late");
        let mut chat = Chat::new(&rig.scratch, "late.jsonl");
        chat.calls(&[("t-1", "Bash", ls())]);
        // The person answered in Claude a moment ago.
        let mut hook = rig.hook(false, 0, &chat.document("Bash", ls()));
        let asks = rig.wait_for(1);
        chat.started("t-1");
        let outcome = rig.desk.answer(&asks[0].ask_id, Answer::Allow);
        assert!(matches!(outcome, Outcome::TooLate | Outcome::Gone), "{outcome:?}: Mini may have noticed by itself first");
        assert_eq!(hook.answer(), None, "the hook is told nothing");

        // Claude stopped the hook before it could print.
        chat.calls(&[("t-2", "Bash", ls())]);
        let mut hook = rig.hook(false, 0, &chat.document("Bash", ls()));
        let asks = rig.wait_for(1);
        let outcome = answer(&rig, &asks[0], Answer::Allow);
        assert!(hook.answer().is_some());
        drop(hook);
        assert_eq!(outcome.join().expect("answer"), Outcome::Gone);

        // Printed, but Claude never says what it did with it: it writes a
        // refusal down at once, and nothing of this call.
        let refused = Answer::Deny { message: "No.".into(), words: false };
        for (what, tool, sent) in [("a refusal", "Bash", refused), ("a call the file does not have", "Edit", Answer::Allow)] {
            let mut hook = rig.hook(false, 0, &chat.document(tool, ls()));
            let asks = rig.wait_for(1);
            let outcome = answer(&rig, &asks[0], sent);
            assert!(hook.answer().is_some());
            hook.printed();
            assert_eq!(outcome.join().expect("answer"), Outcome::Unconfirmed, "{what}");
            assert_eq!(rig.desk.answer(&asks[0].ask_id, Answer::Allow), Outcome::Gone, "it is not there any more");
        }
    }

    #[test]
    fn an_allowed_call_counts_when_claude_wrote_no_refusal() {
        // A call that changes nothing, like a slow page, is written down as
        // running only when it is done.
        let rig = Rig::new("answers-quiet");
        let mut chat = Chat::new(&rig.scratch, "quiet.jsonl");
        chat.calls(&[("t-1", "WebFetch", json!({ "url": "https://example.com" }))]);
        let mut hook = rig.hook(false, 0, &chat.document("WebFetch", json!({ "url": "https://example.com" })));
        let asks = rig.wait_for(1);
        let sent = Instant::now();
        let outcome = answer(&rig, &asks[0], Answer::Allow);
        assert!(hook.answer().is_some());
        hook.printed();
        assert_eq!(outcome.join().expect("answer"), Outcome::Taken);
        assert!(sent.elapsed() >= QUIET, "a refusal gets its time");
    }

    #[test]
    fn codex_waits_for_the_hook_so_its_answer_counts() {
        let rig = Rig::new("answers-codex");
        let mut hook = rig.hook(true, 30, &document("Bash", ls()));
        let asks = rig.wait_for(1);
        assert_eq!(asks[0].gives_up_secs, Some(30));
        let outcome = answer(&rig, &asks[0], Answer::Allow);
        assert_eq!(hook.answer(), Some(json!({ "allow": true })));
        hook.printed();
        assert_eq!(outcome.join().expect("answer"), Outcome::Taken);
    }

    #[test]
    fn a_question_answered_in_claude_leaves_mini() {
        let rig = Rig::new("answers-elsewhere");
        let mut chat = Chat::new(&rig.scratch, "s.jsonl");
        chat.calls(&[("t-1", "Bash", ls())]);
        let mut hook = rig.hook(false, 0, &chat.document("Bash", ls()));
        rig.wait_for(1);
        chat.started("t-1");
        rig.wait_for(0);
        assert_eq!(hook.answer(), None, "and the hook ends");
    }

    /// A question on `desk` whose hook says `outcome` to any answer, and
    /// hands that answer back.
    pub(crate) fn sit(desk: &Arc<AnswerDesk>, document: Value, outcome: Outcome) -> JoinHandle<Option<Answer>> {
        let (desk, (ready, sits)) = (Arc::clone(desk), mpsc::channel());
        let hook = thread::spawn(move || {
            let waiting = desk.seat(Vec::new(), |seq| Ask::read(false, 0, &document, seq, now_ms())).expect("ask");
            ready.send(()).expect("ready");
            let (answer, tell) = waiting.answers.recv_timeout(Duration::from_secs(30)).ok()?;
            drop(waiting);
            tell.send(outcome).expect("outcome");
            Some(answer)
        });
        sits.recv().expect("seat");
        hook
    }

    #[test]
    fn a_chats_questions_are_answered_one_after_the_other() {
        let rig = Rig::new("answers-queue");
        let first = rig.hook(false, 0, &document("Bash", json!({ "command": "one" })));
        rig.wait_for(1);
        let _second = rig.hook(false, 0, &document("Bash", json!({ "command": "two" })));
        rig.wait_for(2);
        let texts = || rig.desk.waiting().into_iter().map(|ask| ask.text).collect::<Vec<_>>();
        assert_eq!(texts(), ["one", "two"]);
        drop(first);
        rig.wait_for(1);
        assert_eq!(texts(), ["two"]);
    }

    #[test]
    fn stopping_lets_every_hook_go_and_takes_the_file_away() {
        let mut rig = Rig::new("answers-stop");
        let mut hook = rig.hook(false, 0, &document("Bash", ls()));
        rig.wait_for(1);
        rig.server.stop();
        assert!(!endpoint_path(&rig.scratch.0).exists());
        assert_eq!(hook.answer(), None);
        rig.wait_for(0);
    }

    // What the Monitor shows.

    fn dot(id: &str, state: AgentDotState) -> AgentSessionDot {
        AgentSessionDot {
            session_id: id.into(),
            provider: "claude".into(),
            title: "Fix the cart".into(),
            workspace: Some("/work/shop".into()),
            state,
            prompt: Some("Editing cart.js".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 500,
        }
    }

    #[test]
    fn a_waiting_question_turns_its_chat_to_waiting() {
        let ask = ask_of(&document("Bash", ls()));
        let mut later = ask_of(&document("Bash", json!({ "command": "later" })));
        later.seq += 1;
        let dots = lay_over(vec![dot("claude:other", AgentDotState::Blocked), dot("claude:s-1", AgentDotState::Done)], &[ask, later]);
        assert_eq!(dots.len(), 2);
        let waiting = dots.iter().find(|dot| dot.session_id == "claude:s-1").expect("dot");
        assert_eq!((waiting.state, waiting.title.as_str(), waiting.prompt.as_deref()), (AgentDotState::Waiting, "Fix the cart", Some("ls")));
        assert_eq!((waiting.prompt_kind, waiting.updated_at_ms), (Some(AgentPromptKind::Approval), 1_000));
        assert_eq!(dots[0], dot("claude:other", AgentDotState::Blocked), "the most urgent stays first");
        assert_eq!(lay_over(vec![dot("a", AgentDotState::Done)], &[]), vec![dot("a", AgentDotState::Done)]);
    }

    #[test]
    fn the_list_gets_one_line_the_card_all_of_it() {
        let ask = ask_of(&document("Bash", json!({ "command": format!("one\n  two {}", "x".repeat(500)) })));
        let prompt = lay_over(Vec::new(), &[ask.clone()])[0].prompt.clone().expect("prompt");
        assert!(prompt.starts_with("one two xxx") && prompt.ends_with("x…"), "{prompt}");
        assert_eq!(prompt.chars().count(), PREVIEW_LIMIT + 1);
        assert!(ask.text.len() > 500);
        let ask = ask_of(&document("Sync", json!({})));
        assert_eq!(lay_over(Vec::new(), &[ask])[0].prompt.as_deref(), Some("Sync"));
    }

    #[test]
    fn a_question_from_a_chat_the_monitor_does_not_list_gets_its_own_line() {
        let ask = ask_of(&document("AskUserQuestion", colours()));
        let dots = lay_over(vec![dot("claude:other", AgentDotState::Working)], &[ask]);
        assert_eq!(dots.len(), 2);
        assert_eq!((dots[0].session_id.as_str(), dots[0].title.as_str(), dots[0].state), ("claude:s-1", "shop", AgentDotState::Waiting));
        assert_eq!(dots[0].prompt_kind, Some(AgentPromptKind::Question));
        assert_eq!(dots[0].questions.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn what_mini_says_afterwards_is_what_happened() {
        let command = ask_of(&document("Bash", ls()));
        let plan = ask_of(&document("ExitPlanMode", json!({ "plan": "1." })));
        let no = Answer::Deny { message: "no".into(), words: false };
        let words = Answer::Deny { message: "x".into(), words: true };
        assert_eq!(said(&command, &Answer::Allow, Outcome::Taken), "Approved. Claude goes on.");
        assert_eq!(said(&plan, &Answer::Allow, Outcome::Taken), "Plan approved. Claude goes on.");
        assert_eq!(said(&command, &no, Outcome::Taken), "Denied. Claude knows.");
        assert_eq!(said(&command, &words, Outcome::Taken), "Claude got your words.");
        assert_eq!(said(&command, &Answer::Allow, Outcome::TooLate), "Claude was already answered. Mini changed nothing.");
        assert_eq!(said(&command, &Answer::Allow, Outcome::Unconfirmed), "Claude did not confirm your answer. Look there.");
        assert_eq!(said(&command, &Answer::Allow, Outcome::Gone), "Claude is not waiting for this any more.");
    }
}
