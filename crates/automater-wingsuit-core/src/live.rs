// SPDX-License-Identifier: Apache-2.0
//! Duplex **Live Mode** (always-on realtime voice + screen + tool calls) with
//! client-side barge-in, spoken stop words, 3-tier AX→Decider→Vision `Resolver`,
//! `<5 ms` semantic `@"target"` accessibility grounding, strict 16 px coordinate
//! fence, and full-duplex TLS WebSocket clients for:
//! - **Gemini Live API** (`BidiGenerateContent`, default `gemini-live-1`, native audio+video)
//! - **Gemini Live Interactions API** (`v1beta/interactions/live`, `gemini-live-duplex-1`, full-duplex)
//! - **OpenAI Realtime API** (`wss://api.openai.com/v1/realtime`, default `gpt-realtime-2.1`, audio+pruned vision+tools)
//! - **Automater Direct Voice** (`wss://api.automater.ai/api/hosted-ai/v1/realtime`, Official builds only)

use automater_json::{json, JsonDeserialize, JsonSerialize, Value};
use automater_std::async_rt::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use automater_std::async_rt::sync::mpsc;
use automater_std::base64;
use automater_std::err::{bail, Context, Result};
use automater_std::tls::AsyncTlsStream;
use automater_std::ws::{
    self, Message, MessageAssembler, OpCode, WsError, CLOSE_NORMAL, DEFAULT_MAX_PAYLOAD,
    MAX_HANDSHAKE_BYTES,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::target::{Rect, SemanticElement, SemanticTree};

pub const MAX_GROUNDING_SNAP_PX: i32 = 16;
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-live-1";
pub const DEFAULT_GEMINI_DUPLEX_MODEL: &str = "gemini-live-duplex-1";
pub const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-realtime-2.1";
pub const OPENAI_REALTIME_KEEP_IMAGES: usize = 2;

const GEMINI_INTERACTIONS_WS_URL: &str =
    "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
const GEMINI_DUPLEX_KEEPALIVE_MS: u64 = 100;
/// 100 ms of 16 kHz mono PCM16LE silence = 1600 samples * 2 bytes = 3200 bytes.
const GEMINI_DUPLEX_SILENCE_PCM_BYTES: usize = 3200;

const LIVE_SYSTEM_INSTRUCTION: &str = "\
You are Automater Wingsuit in real-time duplex Live Mode. You see the user's screen live and hear them continuously. \
Keep spoken replies crisp, natural, and direct (1-2 short sentences). \
Reply in English by default; match the user's language only when they clearly speak in another language. \
For quick on-screen actions (click, double-click, right-click, type, press shortcut, scroll, open app, or circle/point to guide), \
call `wingsuit_act` using semantic `@\"Label\"` targets whenever a visible control label exists \
(e.g. `click @\"Send\"`, `type @\"Search\" \"automater\"`, `circle @\"Settings\" 40 \"Here\"`, `press ctrl+t`, `scroll 0 0 0 -5`, `open \"Settings\"`). \
Use `wingsuit_find` to check exact coordinates of a UI element before raw coordinate clicks. \
For multi-step workflows, coding, terminal/file edits, or deep tasks, call `wingsuit_delegate` with a concise task description so the user's configured planner/CLI handles it in the background while you keep talking.";

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum LiveProvider {
    GeminiLive,
    GeminiDuplex,
    #[cfg(feature = "hosted-planner")]
    AutomaterAudio,
    OpenAiRealtime,
    LocalLoop,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum LivePhase {
    #[default]
    Off,
    Connecting,
    Listening,
    Speaking,
    Acting,
    Paused,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct FoundTarget {
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub element_ref: Option<u32>,
    pub resolved_via: String,
}

#[derive(Default)]
pub struct LiveSessionState {
    pub phase: LivePhase,
    pub provider: Option<LiveProvider>,
    pub recent_found: Vec<FoundTarget>,
    pub barge_in_count: u64,
    pub last_status: Option<String>,
}

impl LiveSessionState {
    pub fn start(&mut self, provider: LiveProvider) {
        self.provider = Some(provider);
        self.phase = match provider {
            #[cfg(feature = "hosted-planner")]
            LiveProvider::AutomaterAudio => LivePhase::Connecting,
            LiveProvider::LocalLoop => LivePhase::Listening,
            LiveProvider::GeminiLive | LiveProvider::GeminiDuplex | LiveProvider::OpenAiRealtime => {
                LivePhase::Connecting
            }
        };
        self.last_status = None;
        self.recent_found.clear();
    }

    pub fn mark_connected(&mut self) {
        if self.phase == LivePhase::Connecting {
            self.phase = LivePhase::Listening;
        }
    }

    pub fn stop(&mut self) {
        self.phase = LivePhase::Off;
        self.provider = None;
        self.recent_found.clear();
    }

    /// Client-side barge-in: user voice onset immediately interrupts assistant playback.
    pub fn on_user_speech_onset(&mut self) -> bool {
        if self.phase == LivePhase::Speaking {
            self.phase = LivePhase::Listening;
            self.barge_in_count += 1;
            return true;
        }
        false
    }

    /// Spoken emergency stop phrases interrupt immediately in Live Mode.
    pub fn is_spoken_stop_word(transcript: &str) -> bool {
        let lower = transcript
            .trim()
            .trim_end_matches(['.', '!', '?'])
            .to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "stop" | "wingsuit stop" | "cancel" | "abort" | "halt" | "hands off"
        )
    }

    /// Tier-1 AX fuzzy target resolution (`<5 ms`) before falling back to Decider / Vision grounding.
    pub fn resolve_from_tree(&mut self, query: &str, tree: &SemanticTree) -> Option<FoundTarget> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return None;
        }
        let best: Option<&SemanticElement> = tree
            .elements
            .iter()
            .filter(|e| e.enabled && !e.sensitive)
            .find(|e| e.label.to_ascii_lowercase() == q)
            .or_else(|| {
                tree.elements
                    .iter()
                    .filter(|e| e.enabled && !e.sensitive)
                    .find(|e| e.label.to_ascii_lowercase().starts_with(&q))
            })
            .or_else(|| {
                tree.elements
                    .iter()
                    .filter(|e| e.enabled && !e.sensitive)
                    .find(|e| e.label.to_ascii_lowercase().contains(&q))
            });
        let el = best?;
        let (x, y) = el.bounds.center();
        let found = FoundTarget {
            label: el.label.clone(),
            x,
            y,
            element_ref: Some(el.ref_id),
            resolved_via: "ax_tree".into(),
        };
        self.recent_found.push(found.clone());
        Some(found)
    }

    /// Enforces FreeFall's Live coordinate fence: raw coordinates in Live `act`
    /// are only accepted within [`MAX_GROUNDING_SNAP_PX`] (16 px) of a prior `find` result.
    pub fn coordinate_within_find_fence(&self, x: i32, y: i32) -> bool {
        self.recent_found.iter().any(|f| {
            (f.x - x).abs() <= MAX_GROUNDING_SNAP_PX && (f.y - y).abs() <= MAX_GROUNDING_SNAP_PX
        })
    }

    pub fn record_grounded(
        &mut self,
        label: impl Into<String>,
        bounds: Rect,
        via: impl Into<String>,
    ) {
        let (x, y) = bounds.center();
        self.recent_found.push(FoundTarget {
            label: label.into(),
            x,
            y,
            element_ref: None,
            resolved_via: via.into(),
        });
    }
}

/// Resolves semantic `@"Target Label"` notation inside a Live `wingsuit_act`
/// command line directly against the local accessibility tree (`<5 ms`).
///
/// Supported forms:
/// - `click @"Send"` -> `click 412 220`
/// - `double-click @"README.md"` -> `double-click 300 180`
/// - `right-click @"Row"` -> `right-click 120 260`
/// - `move @"Menu"` -> `move 80 40`
/// - `type @"Search" "automater"` -> `type #12 "automater"` (uses UIA ref when available)
/// - `circle @"Submit" 40 "Here"` -> `circle 412 220 40 "Here"`
/// - `point @"Settings" "Click here"` -> `point 412 220 "Click here"`
///
/// Commands without `@"..."` are returned unchanged.
pub fn resolve_at_target_command(
    command_line: &str,
    tree: &SemanticTree,
    live: &mut LiveSessionState,
) -> std::result::Result<String, String> {
    let trimmed = command_line.trim();
    let Some(at_pos) = trimmed.find("@\"") else {
        return Ok(trimmed.to_string());
    };
    let verb = trimmed[..at_pos].trim();
    if verb.is_empty() {
        return Err("missing command verb before @\"target\"".into());
    }
    let after_open = &trimmed[at_pos + 2..];
    let mut label = String::new();
    let mut chars = after_open.char_indices().peekable();
    let mut closing_end: Option<usize> = None;
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            if let Some((_, escaped)) = chars.next() {
                label.push(escaped);
            }
            continue;
        }
        if ch == '"' {
            closing_end = Some(idx + 1);
            break;
        }
        label.push(ch);
    }
    let Some(end_idx) = closing_end else {
        return Err("unterminated @\"target\" quote".into());
    };
    let tail = after_open[end_idx..].trim();
    let found = live
        .resolve_from_tree(&label, tree)
        .ok_or_else(|| format!("target \"{label}\" was not found in the active accessibility tree"))?;

    let verb_lower = verb.to_ascii_lowercase();
    if verb_lower == "type" {
        if let Some(ref_id) = found.element_ref {
            return Ok(if tail.is_empty() {
                format!("focus #{ref_id}")
            } else {
                format!("type #{ref_id} {tail}")
            });
        }
    }
    if verb_lower == "press-element" || verb_lower == "focus" {
        if let Some(ref_id) = found.element_ref {
            return Ok(format!("{verb_lower} #{ref_id}"));
        }
    }
    let resolved = if tail.is_empty() {
        format!("{verb} {} {}", found.x, found.y)
    } else {
        format!("{verb} {} {} {tail}", found.x, found.y)
    };
    Ok(resolved)
}

/// Outbound messages to an active realtime Live WebSocket stream.
#[derive(Clone, Debug)]
pub enum LiveClientMessage {
    SendText(String),
    SendJpegFrame(Vec<u8>),
    /// Raw 16 kHz mono PCM16LE mic audio bytes.
    SendPcm16Audio(Vec<u8>),
    SendToolResponse {
        id: String,
        name: String,
        ok: bool,
        message: String,
    },
    Stop,
}

/// Inbound events emitted from an active realtime Live WebSocket stream.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveServerEvent {
    Connected,
    Transcript(String),
    UserTranscript(String),
    /// Native 24 kHz mono PCM16LE assistant audio bytes ready for immediate speaker playback.
    AudioPcm24k(Vec<u8>),
    ToolCall {
        id: String,
        name: String,
        args: Value,
    },
    Interrupted,
    TurnComplete,
    /// Server-verified superadmin upstream telemetry delivered on hosted Direct Voice `session.updated`.
    HostedTrace(Value),
    Error(String),
    Closed,
}

/// Linear 16 kHz -> 24 kHz (2:3) upsampler for OpenAI Realtime's 24 kHz PCM16LE input.
pub fn upsample_16k_to_24k_pcm16(pcm16_le: &[u8]) -> Vec<u8> {
    let sample_count = pcm16_le.len() / 2;
    if sample_count == 0 {
        return Vec::new();
    }
    let samples: Vec<i16> = pcm16_le
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let out_len = (sample_count * 3) / 2;
    let mut out = Vec::with_capacity(out_len * 2);
    for i in 0..out_len {
        let src_pos = (i as f32) * (2.0 / 3.0);
        let idx = (src_pos.floor() as usize).min(sample_count - 1);
        let next = (idx + 1).min(sample_count - 1);
        let frac = src_pos - (idx as f32);
        let val = ((samples[idx] as f32) * (1.0 - frac) + (samples[next] as f32) * frac)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}

/// Ordered same-company Gemini `BidiGenerateContent` model fallback chain.
pub fn gemini_live_fallback_models(primary: &str) -> Vec<String> {
    let trimmed = primary.trim().trim_start_matches("models/");
    let mut models = Vec::new();
    let push_unique = |list: &mut Vec<String>, m: &str| {
        if !m.is_empty() && !list.iter().any(|existing| existing.eq_ignore_ascii_case(m)) {
            list.push(m.to_string());
        }
    };
    push_unique(&mut models, trimmed);
    for fallback in [
        DEFAULT_GEMINI_LIVE_MODEL,
        "gemini-4-live",
        "gemini-2.5-flash-native-audio-preview-12-2025",
    ] {
        push_unique(&mut models, fallback);
    }
    models
}

/// Ordered same-company OpenAI Realtime model fallback chain.
pub fn openai_realtime_fallback_models(primary: &str) -> Vec<String> {
    let trimmed = primary.trim();
    let mut models = Vec::new();
    let push_unique = |list: &mut Vec<String>, m: &str| {
        if !m.is_empty() && !list.iter().any(|existing| existing.eq_ignore_ascii_case(m)) {
            list.push(m.to_string());
        }
    };
    push_unique(&mut models, trimmed);
    for fallback in [DEFAULT_OPENAI_REALTIME_MODEL, "gpt-realtime"] {
        push_unique(&mut models, fallback);
    }
    models
}

fn should_try_fallback_model(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("wingsuit_live_auth") || lower.contains("wingsuit_live_quota") {
        return false;
    }
    lower.contains("not found")
        || lower.contains("not supported")
        || lower.contains("does not exist")
        || lower.contains("invalid_model")
        || lower.contains("model_not_found")
        || lower.contains("unknown model")
        || lower.contains("404")
        || lower.contains("unimplemented")
        || lower.contains("invalid argument")
}

fn gemini_live_tool_declarations() -> Value {
    json!([
        {
            "name": "wingsuit_act",
            "description": "Execute one wingsuit.v1 command line on the active desktop or AI fleet. Supports semantic @\"Label\" targets resolved locally in <5ms (e.g. click @\"Send\", type @\"Search\" \"query\", press ctrl+t, scroll 0 0 0 -5, open \"Settings\", circle @\"Submit\" 40 \"Here\").",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "command": { "type": "STRING" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "wingsuit_find",
            "description": "Find an on-screen UI element by visible name/label using the local accessibility tree (<5ms) and return its exact center coordinates and element ref.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "wingsuit_delegate",
            "description": "Delegate a multi-step desktop workflow, coding request, or complex task to the user's configured planner/CLI (e.g. Codex CLI or Claude CLI) in the background while keeping the live voice conversation active.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "task": { "type": "STRING" }
                },
                "required": ["task"]
            }
        }
    ])
}

fn standard_function_tools() -> Value {
    json!([
        {
            "type": "function",
            "name": "wingsuit_act",
            "description": "Execute a single wingsuit.v1 command line on the desktop or AI fleet. Supports semantic @\"Label\" targets resolved locally in <5ms (e.g. click @\"Send\", type @\"Search\" \"query\", press ctrl+t, scroll 0 0 0 -5, open \"Settings\").",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }
        },
        {
            "type": "function",
            "name": "wingsuit_find",
            "description": "Find an on-screen UI element by visible name/label via the local accessibility tree (<5ms) and return its coordinates and ref ID.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }
        },
        {
            "type": "function",
            "name": "wingsuit_delegate",
            "description": "Delegate a multi-step desktop workflow or coding task to the user's configured planner/CLI in the background while live voice continues.",
            "parameters": {
                "type": "object",
                "properties": {
                    "task": { "type": "string" }
                },
                "required": ["task"]
            }
        }
    ])
}

/// Builds the Gemini Live `BidiGenerateContent` initial handshake JSON payload
/// with native AUDIO output, `MEDIA_RESOLUTION_LOW`, 300 ms VAD silence,
/// session resumption, sliding-window compression, barge-in, and Wingsuit tools.
pub fn build_gemini_live_setup_json(model: &str) -> Value {
    let model_ref = if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };
    json!({
        "setup": {
            "model": model_ref,
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "mediaResolution": "MEDIA_RESOLUTION_LOW"
            },
            "outputAudioTranscription": {},
            "inputAudioTranscription": {},
            "contextWindowCompression": {
                "slidingWindow": {}
            },
            "sessionResumption": {},
            "realtimeInputConfig": {
                "activityHandling": "START_OF_ACTIVITY_INTERRUPTS",
                "automaticActivityDetection": {
                    "startOfSpeechSensitivity": "START_SENSITIVITY_LOW",
                    "endOfSpeechSensitivity": "END_SENSITIVITY_LOW",
                    "prefixPaddingMs": 300,
                    "silenceDurationMs": 550
                }
            },
            "systemInstruction": {
                "parts": [{
                    "text": LIVE_SYSTEM_INSTRUCTION
                }]
            },
            "tools": [{
                "functionDeclarations": gemini_live_tool_declarations()
            }]
        }
    })
}

/// Builds the Gemini Live Interactions API (`v1beta/interactions/live`)
/// `interaction.create` setup frame for full-duplex `gemini-live-duplex-1`.
pub fn build_gemini_interactions_create_json(model: &str) -> Value {
    let clean = model.trim().trim_start_matches("models/");
    json!({
        "event_type": "interaction.create",
        "model": clean,
        "store": false,
        "system_instruction": LIVE_SYSTEM_INSTRUCTION,
        "generation_config": {
            "audio_config": {
                "input_stream": "audio/pcm;rate=16000"
            },
            "thinking_level": "low"
        },
        "tools": standard_function_tools()
    })
}

/// Stateful decoder for Gemini Live Interactions API (`gemini-live-duplex-1`) frames.
#[derive(Default)]
pub struct GeminiInteractionsParserState {
    pub interaction_id: Option<String>,
    pub full_duplex: bool,
    sources: HashMap<String, String>,
    user_said: HashMap<String, String>,
}

impl GeminiInteractionsParserState {
    pub fn new(model: &str) -> Self {
        let clean = model.trim().trim_start_matches("models/");
        Self {
            full_duplex: !clean.starts_with("gemini-live-1"),
            ..Default::default()
        }
    }
}

fn classify_gemini_error(reason: &str) -> &'static str {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("quota")
        || lower.contains("resource_exhausted")
        || lower.contains("prepayment")
        || lower.contains("depleted")
    {
        "wingsuit_live_quota"
    } else if lower.contains("api key")
        || lower.contains("unauthenticated")
        || lower.contains("permission")
    {
        "wingsuit_live_auth"
    } else {
        "wingsuit_live_failed"
    }
}

/// Parses one JSON message (single event or `{ "events": [...] }` batch) from the
/// Gemini Live Interactions API (`wss://generativelanguage.googleapis.com/v1beta/interactions/live`).
pub fn parse_gemini_interactions_events(
    raw: &str,
    state: &mut GeminiInteractionsParserState,
) -> Vec<LiveServerEvent> {
    let Ok(v) = automater_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let batch: Vec<&Value> = match v.get("events").and_then(Value::as_array) {
        Some(arr) => arr.iter().collect(),
        None => vec![&v],
    };
    let mut out = Vec::new();
    for ev in batch {
        let Some(kind) = ev.get("event_type").and_then(Value::as_str) else {
            continue;
        };
        match kind {
            "interaction.created" | "interaction.connected" => {
                if let Some(id) = ev.get("interaction_id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        state.interaction_id = Some(id.to_string());
                    }
                }
                out.push(LiveServerEvent::Connected);
            }
            "output.audio.append" => {
                if let Some(b64) = ev.get("data").and_then(Value::as_str) {
                    if let Ok(pcm) = base64::decode_standard(b64) {
                        if !pcm.is_empty() {
                            out.push(LiveServerEvent::AudioPcm24k(pcm));
                        }
                    }
                }
            }
            "function_call" => {
                if let Some(name) = ev.get("name").and_then(Value::as_str) {
                    let id = ev
                        .get("call_id")
                        .or_else(|| ev.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call-0")
                        .to_string();
                    let args = match ev.get("arguments") {
                        Some(Value::String(s)) => {
                            automater_json::from_str::<Value>(s).unwrap_or(Value::Null)
                        }
                        Some(other) => other.clone(),
                        None => Value::Null,
                    };
                    out.push(LiveServerEvent::ToolCall {
                        id,
                        name: name.to_string(),
                        args,
                    });
                }
            }
            "step.start" => {
                if let Some(step) = ev.get("step") {
                    if step.get("type").and_then(Value::as_str) == Some("function_call") {
                        if let Some(name) = step.get("name").and_then(Value::as_str) {
                            let id = step
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("call-0")
                                .to_string();
                            let args = step.get("arguments").cloned().unwrap_or(Value::Null);
                            out.push(LiveServerEvent::ToolCall {
                                id,
                                name: name.to_string(),
                                args,
                            });
                        }
                    }
                }
            }
            "output.transcript.start" => {
                let tid = ev
                    .get("transcript_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let src = ev
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_user = src == "user";
                state.sources.insert(tid, src);
                // Full-duplex models emit no `output.interrupted`; user speech start is barge-in.
                if is_user && state.full_duplex {
                    out.push(LiveServerEvent::Interrupted);
                }
            }
            "output.transcript.delta" => {
                if ev.get("transcription_type").and_then(Value::as_str) == Some("interim") {
                    continue;
                }
                let tid = ev
                    .get("transcript_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let src = ev
                    .get("source")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| state.sources.get(&tid).cloned())
                    .unwrap_or_default();
                let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                if src == "user" {
                    state.user_said.entry(tid).or_default().push_str(text);
                } else if !text.trim().is_empty() {
                    out.push(LiveServerEvent::Transcript(text.trim().to_string()));
                }
            }
            "output.transcript.stop" => {
                let tid = ev
                    .get("transcript_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let src = state
                    .sources
                    .remove(&tid)
                    .or_else(|| ev.get("source").and_then(Value::as_str).map(ToOwned::to_owned))
                    .unwrap_or_default();
                if src == "user" {
                    if let Some(said) = state.user_said.remove(&tid) {
                        let trimmed = said.trim();
                        if !trimmed.is_empty() {
                            out.push(LiveServerEvent::UserTranscript(trimmed.to_string()));
                        }
                    }
                } else {
                    out.push(LiveServerEvent::TurnComplete);
                }
            }
            "output.interrupted" => {
                out.push(LiveServerEvent::Interrupted);
            }
            "interaction.completed" | "interaction.cancelled" | "interaction.canceled" => {
                out.push(LiveServerEvent::Closed);
            }
            "error" => {
                let err_code = ev
                    .pointer("/error/code")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let msg = ev
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Gemini Live Interactions error");
                let raw_detail = if err_code.is_empty() {
                    msg.to_string()
                } else {
                    format!("{err_code}: {msg}")
                };
                let code = classify_gemini_error(&raw_detail);
                out.push(LiveServerEvent::Error(format!("{code}: {raw_detail}")));
            }
            _ => {}
        }
    }
    out
}

/// Parses one JSON frame from Gemini Live `BidiGenerateContent` into [`LiveServerEvent`]s.
pub fn parse_gemini_live_events(raw: &str) -> Vec<LiveServerEvent> {
    let Ok(v) = automater_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if v.get("setupComplete").is_some() {
        events.push(LiveServerEvent::Connected);
        return events;
    }
    if let Some(err) = v.get("error") {
        let msg = err
            .get("message")
            .or_else(|| err.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("Gemini Live error");
        let code = classify_gemini_error(msg);
        events.push(LiveServerEvent::Error(format!("{code}: {msg}")));
        return events;
    }
    if let Some(calls) = v.pointer("/toolCall/functionCalls").and_then(Value::as_array) {
        for call in calls {
            if let Some(name) = call.get("name").and_then(Value::as_str) {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("call-0")
                    .to_string();
                let args = call.get("args").cloned().unwrap_or(Value::Null);
                events.push(LiveServerEvent::ToolCall {
                    id,
                    name: name.to_string(),
                    args,
                });
            }
        }
    }
    if let Some(sc) = v.get("serverContent") {
        let interrupted = sc
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if interrupted {
            events.push(LiveServerEvent::Interrupted);
        }
        if let Some(in_txt) = sc.pointer("/inputTranscription/text").and_then(Value::as_str) {
            if !in_txt.trim().is_empty() {
                events.push(LiveServerEvent::UserTranscript(in_txt.trim().to_string()));
            }
        }
        if !interrupted {
            if let Some(out_txt) = sc.pointer("/outputTranscription/text").and_then(Value::as_str) {
                if !out_txt.trim().is_empty() {
                    events.push(LiveServerEvent::Transcript(out_txt.trim().to_string()));
                }
            }
        }
        if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(Value::as_array) {
            for part in parts {
                if part.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                if let Some(call) = part.get("functionCall") {
                    if let Some(name) = call.get("name").and_then(Value::as_str) {
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("call-0")
                            .to_string();
                        events.push(LiveServerEvent::ToolCall {
                            id,
                            name: name.to_string(),
                            args: call.get("args").cloned().unwrap_or(Value::Null),
                        });
                    }
                }
                if let Some(b64) = part.pointer("/inlineData/data").and_then(Value::as_str) {
                    let mime = part
                        .pointer("/inlineData/mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if mime.starts_with("audio/pcm") {
                        if let Ok(pcm) = base64::decode_standard(b64) {
                            if !pcm.is_empty() {
                                events.push(LiveServerEvent::AudioPcm24k(pcm));
                            }
                        }
                    }
                }
                if !interrupted {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            events.push(LiveServerEvent::Transcript(trimmed.to_string()));
                        }
                    }
                }
            }
        }
        if sc.get("turnComplete").and_then(Value::as_bool).unwrap_or(false)
            && sc.get("interactionStatus").and_then(Value::as_str) != Some("IN_PROGRESS")
        {
            events.push(LiveServerEvent::TurnComplete);
        }
    }
    events
}

/// Backwards-compatible single-event parser wrapper for Gemini Live tests.
pub fn parse_gemini_live_message(raw: &str) -> Option<LiveServerEvent> {
    parse_gemini_live_events(raw).into_iter().next()
}

/// Builds the OpenAI Realtime GA `session.update` payload (native 24 kHz audio,
/// far-field noise reduction, ambient-resistant server VAD with barge-in, and Wingsuit tools).
pub fn build_openai_realtime_session_json() -> Value {
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "instructions": LIVE_SYSTEM_INSTRUCTION,
            "output_modalities": ["audio"],
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "noise_reduction": { "type": "far_field" },
                    "transcription": { "model": "gpt-4o-mini-transcribe" },
                    "turn_detection": {
                        "type": "server_vad",
                        "threshold": 0.72,
                        "prefix_padding_ms": 300,
                        "silence_duration_ms": 550,
                        "create_response": true,
                        "interrupt_response": true
                    }
                },
                "output": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "voice": "marin"
                }
            },
            "tools": standard_function_tools(),
            "tool_choice": "auto"
        }
    })
}

/// Extracts server-verified superadmin upstream telemetry (`automater_trace`)
/// attached to hosted Direct Voice `session.updated` frames (absent for non-superadmins).
pub fn parse_openai_realtime_hosted_trace(raw: &str) -> Option<Value> {
    let v: Value = automater_json::from_str(raw).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("session.updated") {
        return None;
    }
    let trace = v.get("automater_trace")?;
    trace.is_object().then(|| trace.clone())
}

/// Parses one JSON frame from OpenAI Realtime API into a [`LiveServerEvent`].
pub fn parse_openai_realtime_message(raw: &str) -> Option<LiveServerEvent> {
    let v: Value = automater_json::from_str(raw).ok()?;
    let kind = v.get("type").and_then(Value::as_str)?;
    match kind {
        "session.created" | "session.updated" => Some(LiveServerEvent::Connected),
        "input_audio_buffer.speech_started" => Some(LiveServerEvent::Interrupted),
        "conversation.item.input_audio_transcription.completed" => {
            let t = v.get("transcript")?.as_str()?.trim();
            (!t.is_empty()).then(|| LiveServerEvent::UserTranscript(t.to_string()))
        }
        "response.audio.delta" | "response.output_audio.delta" => {
            let b64 = v.get("delta")?.as_str()?;
            let pcm = base64::decode_standard(b64).ok()?;
            (!pcm.is_empty()).then_some(LiveServerEvent::AudioPcm24k(pcm))
        }
        "response.audio_transcript.done"
        | "response.output_audio_transcript.done"
        | "response.text.done" => {
            let t = v
                .get("transcript")
                .or_else(|| v.get("text"))?
                .as_str()?
                .trim();
            (!t.is_empty()).then(|| LiveServerEvent::Transcript(t.to_string()))
        }
        "response.output_item.done" => {
            let item = v.get("item")?;
            if item.get("type").and_then(Value::as_str) != Some("function_call")
                || item.get("status").and_then(Value::as_str) != Some("completed")
            {
                return None;
            }
            let id = item
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("call-0")
                .to_string();
            let name = item.get("name")?.as_str()?.to_string();
            let args_str = item.get("arguments").and_then(Value::as_str).unwrap_or("{}");
            let args = automater_json::from_str::<Value>(args_str).unwrap_or(Value::Null);
            Some(LiveServerEvent::ToolCall { id, name, args })
        }
        "response.function_call_arguments.done" => {
            let id = v
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("call-0")
                .to_string();
            let name = v.get("name")?.as_str()?.to_string();
            let args_str = v.get("arguments").and_then(Value::as_str).unwrap_or("{}");
            let args = automater_json::from_str::<Value>(args_str).unwrap_or(Value::Null);
            Some(LiveServerEvent::ToolCall { id, name, args })
        }
        "response.done" => {
            if v.pointer("/response/status").and_then(Value::as_str) == Some("cancelled") {
                Some(LiveServerEvent::Interrupted)
            } else {
                Some(LiveServerEvent::TurnComplete)
            }
        }
        "error" => {
            let err_type = v
                .pointer("/error/type")
                .and_then(Value::as_str)
                .unwrap_or("");
            let err_code = v
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let msg = v
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("OpenAI Realtime error");
            let detail = if err_type == "insufficient_quota"
                || err_code == "credit_balance_exhausted"
            {
                format!("wingsuit_live_quota: {msg}")
            } else if err_type == "invalid_api_key" || err_code == "invalid_api_key" {
                format!("wingsuit_live_auth: {msg}")
            } else {
                format!("wingsuit_live_failed: {msg}")
            };
            Some(LiveServerEvent::Error(detail))
        }
        _ => None,
    }
}

struct AsyncWsWriter {
    writer: WriteHalf<AsyncTlsStream>,
}

impl AsyncWsWriter {
    async fn send_frame(&mut self, opcode: OpCode, payload: &[u8]) -> Result<(), WsError> {
        let frame = ws::encode_frame(true, opcode, payload, Some(ws::random_bytes::<4>()));
        self.writer.write_all(&frame).await?;
        self.writer.flush().await?;
        Ok(())
    }

    async fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(OpCode::Text, text.as_bytes()).await
    }

    async fn send_pong(&mut self, payload: &[u8]) -> Result<(), WsError> {
        self.send_frame(OpCode::Pong, payload).await
    }

    async fn send_close(&mut self) -> Result<(), WsError> {
        self.send_frame(OpCode::Close, &[]).await
    }
}

struct AsyncWsReader {
    reader: ReadHalf<AsyncTlsStream>,
    buf: Vec<u8>,
    assembler: MessageAssembler,
}

impl AsyncWsReader {
    async fn next_message(&mut self) -> Option<Result<Message, WsError>> {
        let mut tmp = [0u8; 4096];
        loop {
            match ws::decode_frame_from_buf_for_role(
                &mut self.buf,
                DEFAULT_MAX_PAYLOAD,
                ws::WsRole::Client,
            ) {
                Ok(Some(frame)) => match self.assembler.push_frame(frame) {
                    Ok(Some(msg)) => return Some(Ok(msg)),
                    Ok(None) => continue,
                    Err(err) => return Some(Err(err)),
                },
                Ok(None) => {}
                Err(err) => return Some(Err(err)),
            }
            match self.reader.read(&mut tmp).await {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(err) => return Some(Err(WsError::Io(err))),
            }
        }
    }
}

async fn connect_tls_ws(
    url: &str,
    extra_headers: &[(&str, &str)],
) -> Result<(AsyncWsWriter, AsyncWsReader), WsError> {
    let parsed = ws::parse_ws_url(url)?;
    if !parsed.tls {
        return Err(WsError::InvalidUrl(
            "expected wss:// URL for live realtime stream".to_string(),
        ));
    }
    let mut stream = automater_std::tls::connect_async(&parsed.host, parsed.port).await?;

    let ws_key = ws::generate_ws_key();
    let req = ws::try_build_client_handshake(
        &parsed.host_header,
        &parsed.path_and_query,
        extra_headers,
        &ws_key,
    )?;
    stream.write_all(&req).await?;
    stream.flush().await?;

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(end) = ws::find_header_end(&buf) {
            break end;
        }
        if buf.len() >= MAX_HANDSHAKE_BYTES {
            return Err(WsError::Handshake("handshake response too large".to_string()));
        }
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(WsError::Handshake(
                "EOF while reading handshake response".to_string(),
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    ws::parse_server_handshake(&buf[..header_end], &ws_key)?;
    let leftover = buf.split_off(header_end);
    let (reader, writer) = automater_std::async_rt::io::split(stream);
    Ok((
        AsyncWsWriter { writer },
        AsyncWsReader {
            reader,
            buf: leftover,
            assembler: MessageAssembler::new(DEFAULT_MAX_PAYLOAD),
        },
    ))
}

enum SessionLoopOutcome {
    Done,
    FallbackModel,
}

async fn run_gemini_bidi_session(
    api_key: &str,
    model: &str,
    allow_fallback: bool,
    rx: &mut mpsc::Receiver<LiveClientMessage>,
    on_event: &(impl Fn(LiveServerEvent) + Send + Sync + 'static),
) -> SessionLoopOutcome {
    let url = format!(
        "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={}",
        api_key.trim()
    );
    let conn = connect_tls_ws(&url, &[])
        .await
        .context("connecting to Gemini Live WebSocket");
    let (mut write, mut read) = match conn {
        Ok(pair) => pair,
        Err(err) => {
            let msg = format!("wingsuit_live_failed: {err}");
            if allow_fallback && should_try_fallback_model(&msg) {
                return SessionLoopOutcome::FallbackModel;
            }
            eprintln!("[wingsuit-live] gemini connect error: {msg}");
            on_event(LiveServerEvent::Error(msg));
            return SessionLoopOutcome::Done;
        }
    };
    let setup = build_gemini_live_setup_json(model).to_string();
    if let Err(err) = write.send_text(&setup).await {
        on_event(LiveServerEvent::Error(format!("setup send failed: {err}")));
        return SessionLoopOutcome::Done;
    }

    let mut connected = false;
    loop {
        automater_std::async_rt::select! {
            maybe_out = rx.recv() => {
                match maybe_out {
                    Some(LiveClientMessage::Stop) | None => {
                        let _ = write.send_close().await;
                        break;
                    }
                    Some(LiveClientMessage::SendText(text)) => {
                        let payload = json!({
                            "clientContent": {
                                "turns": [{ "role": "user", "parts": [{ "text": text }] }],
                                "turnComplete": true
                            }
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendJpegFrame(bytes)) => {
                        let b64 = base64::encode_standard(&bytes);
                        let payload = json!({
                            "realtimeInput": {
                                "mediaChunks": [{ "mimeType": "image/jpeg", "data": b64 }]
                            }
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendPcm16Audio(pcm)) => {
                        let b64 = base64::encode_standard(&pcm);
                        let payload = json!({
                            "realtimeInput": {
                                "mediaChunks": [{ "mimeType": "audio/pcm;rate=16000", "data": b64 }]
                            }
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendToolResponse { id, name, ok, message }) => {
                        let payload = json!({
                            "toolResponse": {
                                "functionResponses": [{
                                    "id": id,
                                    "name": name,
                                    "response": { "ok": ok, "result": message }
                                }]
                            }
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                }
            }
            maybe_in = read.next_message() => {
                match maybe_in {
                    Some(Ok(Message::Text(txt))) => {
                        for ev in parse_gemini_live_events(txt.as_str()) {
                            match &ev {
                                LiveServerEvent::Connected => {
                                    connected = true;
                                }
                                LiveServerEvent::Error(detail)
                                    if !connected && allow_fallback && should_try_fallback_model(detail) =>
                                {
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                _ => {}
                            }
                            on_event(ev);
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if let Ok(txt) = std::str::from_utf8(&bin) {
                            for ev in parse_gemini_live_events(txt) {
                                match &ev {
                                    LiveServerEvent::Connected => {
                                        connected = true;
                                    }
                                    LiveServerEvent::Error(detail)
                                        if !connected && allow_fallback && should_try_fallback_model(detail) =>
                                    {
                                        return SessionLoopOutcome::FallbackModel;
                                    }
                                    _ => {}
                                }
                                on_event(ev);
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = write.send_pong(&payload).await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        if let Some(cf) = frame {
                            let reason = cf.reason;
                            if !reason.is_empty() && cf.code != CLOSE_NORMAL {
                                let code = classify_gemini_error(&reason);
                                let detail = format!("{code}: {reason}");
                                if !connected && allow_fallback && should_try_fallback_model(&detail) {
                                    eprintln!("[wingsuit-live] gemini model {model} unavailable ({reason}), trying fallback");
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                eprintln!("[wingsuit-live] gemini closed ({}): {reason}", cf.code);
                                on_event(LiveServerEvent::Error(detail));
                            }
                        }
                        break;
                    }
                    None => break,
                    Some(Err(err)) => {
                        on_event(LiveServerEvent::Error(format!("ws read error: {err}")));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    SessionLoopOutcome::Done
}

async fn run_gemini_interactions_session(
    api_key: &str,
    model: &str,
    allow_fallback: bool,
    rx: &mut mpsc::Receiver<LiveClientMessage>,
    on_event: &(impl Fn(LiveServerEvent) + Send + Sync + 'static),
) -> SessionLoopOutcome {
    let conn = connect_tls_ws(
        GEMINI_INTERACTIONS_WS_URL,
        &[("x-goog-api-key", api_key.trim())],
    )
    .await
    .context("connecting to Gemini Live Interactions WebSocket");
    let (mut write, mut read) = match conn {
        Ok(pair) => pair,
        Err(err) => {
            let msg = format!("wingsuit_live_failed: {err}");
            if allow_fallback {
                eprintln!("[wingsuit-live] gemini duplex connect failed ({msg}), falling back to gemini-live-1");
                return SessionLoopOutcome::FallbackModel;
            }
            on_event(LiveServerEvent::Error(msg));
            return SessionLoopOutcome::Done;
        }
    };

    let setup = build_gemini_interactions_create_json(model).to_string();
    if let Err(err) = write.send_text(&setup).await {
        let msg = format!("wingsuit_live_failed: interaction.create failed: {err}");
        if allow_fallback {
            return SessionLoopOutcome::FallbackModel;
        }
        on_event(LiveServerEvent::Error(msg));
        return SessionLoopOutcome::Done;
    }

    let mut parser_state = GeminiInteractionsParserState::new(model);
    let silence_b64 = base64::encode_standard(&vec![0u8; GEMINI_DUPLEX_SILENCE_PCM_BYTES]);
    let mut keepalive =
        automater_std::async_rt::time::interval(Duration::from_millis(GEMINI_DUPLEX_KEEPALIVE_MS));
    let mut last_audio_sent = Instant::now() - Duration::from_secs(1);
    let mut connected = false;

    loop {
        automater_std::async_rt::select! {
            _ = keepalive.tick() => {
                if connected && last_audio_sent.elapsed() >= Duration::from_millis(GEMINI_DUPLEX_KEEPALIVE_MS) {
                    let payload = json!({
                        "event_type": "input.audio.append",
                        "data": silence_b64
                    });
                    if write.send_text(&payload.to_string()).await.is_err() {
                        break;
                    }
                    last_audio_sent = Instant::now();
                }
            }
            maybe_out = rx.recv() => {
                match maybe_out {
                    Some(LiveClientMessage::Stop) | None => {
                        let _ = write.send_text(&json!({ "event_type": "interaction.complete" }).to_string()).await;
                        let _ = write.send_close().await;
                        break;
                    }
                    Some(LiveClientMessage::SendText(text)) => {
                        if !parser_state.full_duplex && !text.is_empty() {
                            let payload = json!({
                                "event_type": "input",
                                "content": [{ "type": "text", "text": text }]
                            });
                            if write.send_text(&payload.to_string()).await.is_err() {
                                break;
                            }
                        }
                    }
                    Some(LiveClientMessage::SendJpegFrame(bytes)) => {
                        let b64 = base64::encode_standard(&bytes);
                        let payload = json!({
                            "event_type": "input.video.append",
                            "mime_type": "image/jpeg",
                            "stream_id": "screen",
                            "data": b64
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendPcm16Audio(pcm)) => {
                        if !pcm.is_empty() {
                            let b64 = base64::encode_standard(&pcm);
                            let payload = json!({
                                "event_type": "input.audio.append",
                                "data": b64
                            });
                            if write.send_text(&payload.to_string()).await.is_err() {
                                break;
                            }
                            last_audio_sent = Instant::now();
                        }
                    }
                    Some(LiveClientMessage::SendToolResponse { id, name, ok, message }) => {
                        let mut payload = json!({
                            "event_type": "function_result",
                            "call_id": id,
                            "name": name,
                            "result": { "ok": ok, "result": message }
                        });
                        if !ok {
                            payload["is_error"] = json!(true);
                        }
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                }
            }
            maybe_in = read.next_message() => {
                match maybe_in {
                    Some(Ok(Message::Text(txt))) => {
                        let mut should_break = false;
                        for ev in parse_gemini_interactions_events(txt.as_str(), &mut parser_state) {
                            match &ev {
                                LiveServerEvent::Connected => connected = true,
                                LiveServerEvent::Closed => {
                                    should_break = true;
                                }
                                LiveServerEvent::Error(detail)
                                    if !connected && allow_fallback && should_try_fallback_model(detail) =>
                                {
                                    eprintln!("[wingsuit-live] gemini duplex error ({detail}), falling back to gemini-live-1");
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                _ => {}
                            }
                            if !matches!(ev, LiveServerEvent::Closed) {
                                on_event(ev);
                            }
                        }
                        if should_break {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        if let Ok(txt) = std::str::from_utf8(&bin) {
                            let mut should_break = false;
                            for ev in parse_gemini_interactions_events(txt, &mut parser_state) {
                                match &ev {
                                    LiveServerEvent::Connected => connected = true,
                                    LiveServerEvent::Closed => should_break = true,
                                    LiveServerEvent::Error(detail)
                                        if !connected && allow_fallback && should_try_fallback_model(detail) =>
                                    {
                                        return SessionLoopOutcome::FallbackModel;
                                    }
                                    _ => {}
                                }
                                if !matches!(ev, LiveServerEvent::Closed) {
                                    on_event(ev);
                                }
                            }
                            if should_break {
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = write.send_pong(&payload).await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        if let Some(cf) = frame {
                            let reason = cf.reason;
                            if !reason.is_empty() && cf.code != CLOSE_NORMAL {
                                let code = classify_gemini_error(&reason);
                                let detail = format!("{code}: {reason}");
                                if !connected && allow_fallback && !detail.starts_with("wingsuit_live_auth") && !detail.starts_with("wingsuit_live_quota") {
                                    eprintln!("[wingsuit-live] gemini duplex closed ({reason}), falling back to gemini-live-1");
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                on_event(LiveServerEvent::Error(detail));
                            }
                        }
                        break;
                    }
                    None => break,
                    Some(Err(err)) => {
                        on_event(LiveServerEvent::Error(format!("ws read error: {err}")));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    SessionLoopOutcome::Done
}

/// Handle to a running realtime TLS WebSocket session (Gemini Live, Gemini Duplex,
/// OpenAI Realtime, or Official Automater Direct Voice).
pub struct LiveStreamHandle {
    tx: mpsc::Sender<LiveClientMessage>,
}

impl LiveStreamHandle {
    /// Opens a real TLS WebSocket to Gemini Live (`BidiGenerateContent`, default `gemini-live-1`)
    /// with automatic same-company fallback (`gemini-live-1` -> `gemini-4-live` ->
    /// `gemini-2.5-flash-native-audio-preview-12-2025`) if the primary model isn't enabled on the key.
    pub fn start_gemini_live(
        api_key: String,
        model: String,
        on_event: impl Fn(LiveServerEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        if api_key.trim().is_empty() {
            bail!("missing GEMINI_API_KEY for Gemini Live WebSocket");
        }
        let (tx, mut rx) = mpsc::channel::<LiveClientMessage>(64);
        let candidates = gemini_live_fallback_models(&model);
        automater_std::async_rt::spawn(async move {
            let total = candidates.len();
            for (idx, candidate) in candidates.iter().enumerate() {
                let allow_fallback = idx + 1 < total;
                match run_gemini_bidi_session(&api_key, candidate, allow_fallback, &mut rx, &on_event)
                    .await
                {
                    SessionLoopOutcome::Done => break,
                    SessionLoopOutcome::FallbackModel => continue,
                }
            }
            on_event(LiveServerEvent::Closed);
        });
        Ok(Self { tx })
    }

    /// Opens a real full-duplex TLS WebSocket to the Gemini Live Interactions API
    /// (`wss://generativelanguage.googleapis.com/v1beta/interactions/live`, default
    /// `gemini-live-duplex-1`), automatically falling back to `gemini-live-1` over
    /// `BidiGenerateContent` if the user's key doesn't yet have Interactions preview access.
    pub fn start_gemini_duplex(
        api_key: String,
        model: String,
        on_event: impl Fn(LiveServerEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        if api_key.trim().is_empty() {
            bail!("missing GEMINI_API_KEY for Gemini Live Duplex WebSocket");
        }
        let (tx, mut rx) = mpsc::channel::<LiveClientMessage>(64);
        let primary = if model.trim().is_empty() {
            DEFAULT_GEMINI_DUPLEX_MODEL.to_string()
        } else {
            model.trim().to_string()
        };
        let bidi_fallbacks = gemini_live_fallback_models(DEFAULT_GEMINI_LIVE_MODEL);
        automater_std::async_rt::spawn(async move {
            match run_gemini_interactions_session(&api_key, &primary, true, &mut rx, &on_event).await
            {
                SessionLoopOutcome::Done => {}
                SessionLoopOutcome::FallbackModel => {
                    let total = bidi_fallbacks.len();
                    for (idx, candidate) in bidi_fallbacks.iter().enumerate() {
                        let allow_fallback = idx + 1 < total;
                        match run_gemini_bidi_session(
                            &api_key,
                            candidate,
                            allow_fallback,
                            &mut rx,
                            &on_event,
                        )
                        .await
                        {
                            SessionLoopOutcome::Done => break,
                            SessionLoopOutcome::FallbackModel => continue,
                        }
                    }
                }
            }
            on_event(LiveServerEvent::Closed);
        });
        Ok(Self { tx })
    }

    /// Opens a real TLS WebSocket to OpenAI Realtime API (`wss://api.openai.com/v1/realtime`,
    /// default `gpt-realtime-2.1`) with native 24 kHz audio streaming, 300 ms server VAD,
    /// rolling pruned `input_image` screen frames (`keep_images = 2`), barge-in, and tools.
    pub fn start_openai_realtime(
        api_key: String,
        model: String,
        on_event: impl Fn(LiveServerEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        if api_key.trim().is_empty() {
            bail!("missing OPENAI_API_KEY for OpenAI Realtime WebSocket");
        }
        let candidates = openai_realtime_fallback_models(&model);
        let urls: Vec<String> = candidates
            .into_iter()
            .map(|m| format!("wss://api.openai.com/v1/realtime?model={m}"))
            .collect();
        Self::start_duplex_candidates(api_key, urls, false, on_event)
    }

    /// Mini's account bearer only goes to the fixed Automater origin. The
    /// server owns the session setup, model selection, budget and VAD.
    #[cfg(feature = "hosted-planner")]
    pub fn start_automater_audio(
        bearer: String,
        on_event: impl Fn(LiveServerEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        if bearer.trim().is_empty() {
            bail!("mini_hosted_signin");
        }
        Self::start_duplex_candidates(
            bearer,
            vec!["wss://api.automater.ai/api/hosted-ai/v1/realtime".into()],
            true,
            on_event,
        )
    }

    fn start_duplex_candidates(
        api_key: String,
        urls: Vec<String>,
        metered: bool,
        on_event: impl Fn(LiveServerEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let (tx, mut rx) = mpsc::channel::<LiveClientMessage>(64);
        automater_std::async_rt::spawn(async move {
            let total = urls.len();
            for (idx, url) in urls.iter().enumerate() {
                let allow_fallback = !metered && idx + 1 < total;
                let outcome =
                    run_openai_duplex_session(&api_key, url, metered, allow_fallback, &mut rx, &on_event)
                        .await;
                match outcome {
                    SessionLoopOutcome::Done => break,
                    SessionLoopOutcome::FallbackModel => continue,
                }
            }
            on_event(LiveServerEvent::Closed);
        });
        Ok(Self { tx })
    }

    pub fn try_send(&self, msg: LiveClientMessage) {
        let _ = self.tx.try_send(msg);
    }

    pub fn stop(&self) {
        let _ = self.tx.try_send(LiveClientMessage::Stop);
    }
}

async fn run_openai_duplex_session(
    api_key: &str,
    url: &str,
    metered: bool,
    allow_fallback: bool,
    rx: &mut mpsc::Receiver<LiveClientMessage>,
    on_event: &(impl Fn(LiveServerEvent) + Send + Sync + 'static),
) -> SessionLoopOutcome {
    let auth = format!("Bearer {}", api_key.trim());
    let (mut write, mut read) = match connect_tls_ws(url, &[("Authorization", auth.as_str())]).await
    {
        Ok(pair) => pair,
        Err(err) => {
            let s = err.to_string();
            let lower = s.to_ascii_lowercase();
            let code = if lower.contains("429") || lower.contains("quota") {
                "wingsuit_live_quota"
            } else if lower.contains("401") || lower.contains("403") {
                "wingsuit_live_auth"
            } else {
                "wingsuit_live_failed"
            };
            if metered {
                on_event(LiveServerEvent::Error(code.to_string()));
                return SessionLoopOutcome::Done;
            }
            let detail = format!("{code}: {s}");
            if allow_fallback && should_try_fallback_model(&detail) {
                eprintln!("[wingsuit-live] openai realtime connect failed ({s}), trying fallback model");
                return SessionLoopOutcome::FallbackModel;
            }
            eprintln!("[wingsuit-live] openai realtime connect error: {s}");
            on_event(LiveServerEvent::Error(detail));
            return SessionLoopOutcome::Done;
        }
    };

    if !metered {
        let setup = build_openai_realtime_session_json().to_string();
        if let Err(err) = write.send_text(&setup).await {
            on_event(LiveServerEvent::Error(format!("session.update failed: {err}")));
            return SessionLoopOutcome::Done;
        }
    }

    let mut connected = false;
    let mut image_seq: u64 = 0;
    let mut image_ids: VecDeque<String> = VecDeque::new();
    let mut seen_tool_calls: HashSet<String> = HashSet::new();

    loop {
        automater_std::async_rt::select! {
            maybe_out = rx.recv() => {
                match maybe_out {
                    Some(LiveClientMessage::Stop) | None => {
                        let _ = write.send_close().await;
                        break;
                    }
                    Some(
                        LiveClientMessage::SendText(_)
                        | LiveClientMessage::SendJpegFrame(_)
                        | LiveClientMessage::SendToolResponse { .. },
                    ) if metered => continue,
                    Some(LiveClientMessage::SendText(text)) => {
                        let item = json!({
                            "type": "conversation.item.create",
                            "item": {
                                "type": "message",
                                "role": "user",
                                "content": [{ "type": "input_text", "text": text }]
                            }
                        });
                        let create = json!({ "type": "response.create" });
                        if write.send_text(&item.to_string()).await.is_err()
                            || write.send_text(&create.to_string()).await.is_err()
                        {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendJpegFrame(bytes)) => {
                        image_seq += 1;
                        let item_id = format!("img_{image_seq:06}");
                        let b64 = base64::encode_standard(&bytes);
                        let item = json!({
                            "type": "conversation.item.create",
                            "item": {
                                "id": item_id,
                                "type": "message",
                                "role": "user",
                                "content": [{
                                    "type": "input_image",
                                    "image_url": format!("data:image/jpeg;base64,{b64}")
                                }]
                            }
                        });
                        if write.send_text(&item.to_string()).await.is_err() {
                            break;
                        }
                        while image_ids.len() >= OPENAI_REALTIME_KEEP_IMAGES {
                            if let Some(old_id) = image_ids.pop_front() {
                                let del = json!({
                                    "type": "conversation.item.delete",
                                    "item_id": old_id
                                });
                                if write.send_text(&del.to_string()).await.is_err() {
                                    return SessionLoopOutcome::Done;
                                }
                            }
                        }
                        image_ids.push_back(item_id);
                    }
                    Some(LiveClientMessage::SendPcm16Audio(pcm16k)) => {
                        let pcm24k = upsample_16k_to_24k_pcm16(&pcm16k);
                        let b64 = base64::encode_standard(&pcm24k);
                        let payload = json!({
                            "type": "input_audio_buffer.append",
                            "audio": b64
                        });
                        if write.send_text(&payload.to_string()).await.is_err() {
                            break;
                        }
                    }
                    Some(LiveClientMessage::SendToolResponse { id, ok, message, .. }) => {
                        let item = json!({
                            "type": "conversation.item.create",
                            "item": {
                                "type": "function_call_output",
                                "call_id": id,
                                "output": json!({ "ok": ok, "result": message }).to_string()
                            }
                        });
                        let create = json!({ "type": "response.create" });
                        if write.send_text(&item.to_string()).await.is_err()
                            || write.send_text(&create.to_string()).await.is_err()
                        {
                            break;
                        }
                    }
                }
            }
            maybe_in = read.next_message() => {
                match maybe_in {
                    Some(Ok(Message::Text(txt))) => {
                        if metered {
                            if let Some(trace) = parse_openai_realtime_hosted_trace(txt.as_str()) {
                                on_event(LiveServerEvent::HostedTrace(trace));
                            }
                        }
                        if let Some(ev) = parse_openai_realtime_message(txt.as_str()) {
                            match &ev {
                                LiveServerEvent::Connected => connected = true,
                                LiveServerEvent::ToolCall { id, .. } => {
                                    if metered || !seen_tool_calls.insert(id.clone()) {
                                        continue;
                                    }
                                }
                                LiveServerEvent::Error(detail)
                                    if !connected && allow_fallback && should_try_fallback_model(detail) =>
                                {
                                    eprintln!("[wingsuit-live] openai realtime model error ({detail}), trying fallback");
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                _ => {}
                            }
                            on_event(ev);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = write.send_pong(&payload).await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        if let Some(cf) = frame {
                            let reason = cf.reason;
                            if !reason.is_empty() && cf.code != CLOSE_NORMAL {
                                let lower = reason.to_ascii_lowercase();
                                let code = if lower.contains("quota") || lower.contains("credit") {
                                    "wingsuit_live_quota"
                                } else if lower.contains("auth") || lower.contains("invalid_api_key") {
                                    "wingsuit_live_auth"
                                } else {
                                    "wingsuit_live_failed"
                                };
                                if metered {
                                    let safe = match reason.as_str() {
                                        "mini_hosted_credits" | "mini_hosted_rate" => reason.as_str(),
                                        _ => "mini_hosted_unavailable",
                                    };
                                    on_event(LiveServerEvent::Error(safe.into()));
                                    break;
                                }
                                let detail = format!("{code}: {reason}");
                                if !connected && allow_fallback && should_try_fallback_model(&detail) {
                                    return SessionLoopOutcome::FallbackModel;
                                }
                                eprintln!("[wingsuit-live] openai realtime closed ({}): {reason}", cf.code);
                                on_event(LiveServerEvent::Error(detail));
                            }
                        }
                        break;
                    }
                    None => break,
                    Some(Err(err)) => {
                        on_event(LiveServerEvent::Error(format!("ws read error: {err}")));
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    SessionLoopOutcome::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_barge_in_stop_words_and_16px_coordinate_fence() {
        let mut live = LiveSessionState::default();
        live.start(LiveProvider::GeminiLive);
        assert_eq!(live.phase, LivePhase::Connecting);
        live.mark_connected();
        live.phase = LivePhase::Speaking;
        assert!(live.on_user_speech_onset());
        assert_eq!(live.phase, LivePhase::Listening);
        assert!(LiveSessionState::is_spoken_stop_word("Wingsuit stop!"));

        live.record_grounded(
            "Submit",
            Rect {
                x: 100,
                y: 200,
                width: 80,
                height: 40,
            },
            "vision",
        );
        assert!(live.coordinate_within_find_fence(145, 215));
        assert!(!live.coordinate_within_find_fence(300, 300));
    }

    #[test]
    fn resolves_semantic_at_target_commands_against_accessibility_tree() {
        let tree = SemanticTree {
            observation: None,
            target_app: Some("Settings".into()),
            unchanged: false,
            app_is_black: false,
            elements: vec![
                SemanticElement {
                    ref_id: 4,
                    role: "button".into(),
                    label: "Send Email".into(),
                    bounds: Rect {
                        x: 400,
                        y: 200,
                        width: 80,
                        height: 40,
                    },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 9,
                    role: "textbox".into(),
                    label: "Search".into(),
                    bounds: Rect {
                        x: 100,
                        y: 50,
                        width: 200,
                        height: 30,
                    },
                    enabled: true,
                    focused: false,
                    sensitive: false,
                    value_preview: None,
                },
                SemanticElement {
                    ref_id: 12,
                    role: "textbox".into(),
                    label: "Password".into(),
                    bounds: Rect {
                        x: 100,
                        y: 120,
                        width: 200,
                        height: 30,
                    },
                    enabled: true,
                    focused: false,
                    sensitive: true,
                    value_preview: None,
                },
            ],
        };
        let mut live = LiveSessionState::default();
        assert_eq!(
            resolve_at_target_command(r#"click @"Send Email""#, &tree, &mut live).unwrap(),
            "click 440 220"
        );
        assert_eq!(
            resolve_at_target_command(r#"type @"Search" "hello world""#, &tree, &mut live).unwrap(),
            r#"type #9 "hello world""#
        );
        assert_eq!(
            resolve_at_target_command(r#"circle @"Send" 40 "Here""#, &tree, &mut live).unwrap(),
            r#"circle 440 220 40 "Here""#
        );
        // Sensitive password inputs must NEVER be matched.
        assert!(resolve_at_target_command(r#"click @"Password""#, &tree, &mut live).is_err());
        // Commands without @"..." pass straight through.
        assert_eq!(
            resolve_at_target_command("press ctrl+t", &tree, &mut live).unwrap(),
            "press ctrl+t"
        );
    }

    #[test]
    fn builds_and_parses_gemini_live_duplex_and_openai_realtime_frames() {
        let setup = build_gemini_live_setup_json(DEFAULT_GEMINI_LIVE_MODEL);
        assert_eq!(setup["setup"]["model"], "models/gemini-live-1");
        assert_eq!(
            setup["setup"]["generationConfig"]["responseModalities"][0],
            "AUDIO"
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["mediaResolution"],
            "MEDIA_RESOLUTION_LOW"
        );
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            550
        );
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["startOfSpeechSensitivity"],
            "START_SENSITIVITY_LOW"
        );
        assert_eq!(
            setup["setup"]["tools"][0]["functionDeclarations"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            parse_gemini_live_message(r#"{"setupComplete":{}}"#),
            Some(LiveServerEvent::Connected)
        );
        assert_eq!(
            parse_gemini_live_message(
                r#"{"serverContent":{"outputTranscription":{"text":"Ready on screen."}}}"#
            ),
            Some(LiveServerEvent::Transcript("Ready on screen.".into()))
        );
        // Interrupted tail text must be suppressed.
        assert_eq!(
            parse_gemini_live_events(
                r#"{"serverContent":{"interrupted":true,"outputTranscription":{"text":"cut off"}}}"#
            ),
            vec![LiveServerEvent::Interrupted]
        );
        assert_eq!(
            parse_gemini_live_message(
                r#"{"toolCall":{"functionCalls":[{"id":"c1","name":"wingsuit_delegate","args":{"task":"run cargo test"}}]}}"#
            ),
            Some(LiveServerEvent::ToolCall {
                id: "c1".into(),
                name: "wingsuit_delegate".into(),
                args: json!({"task": "run cargo test"}),
            })
        );

        // Gemini Live Interactions (gemini-live-duplex-1)
        let create = build_gemini_interactions_create_json(DEFAULT_GEMINI_DUPLEX_MODEL);
        assert_eq!(create["event_type"], "interaction.create");
        assert_eq!(create["model"], "gemini-live-duplex-1");
        assert_eq!(create["store"], false);
        assert_eq!(create["generation_config"]["thinking_level"], "low");

        let mut pstate = GeminiInteractionsParserState::new(DEFAULT_GEMINI_DUPLEX_MODEL);
        assert!(pstate.full_duplex);
        assert_eq!(
            parse_gemini_interactions_events(
                r#"{"event_type":"interaction.created","interaction_id":"ix_42"}"#,
                &mut pstate
            ),
            vec![LiveServerEvent::Connected]
        );
        assert_eq!(pstate.interaction_id.as_deref(), Some("ix_42"));
        assert_eq!(
            parse_gemini_interactions_events(
                r#"{"events":[{"event_type":"output.transcript.start","transcript_id":"t1","source":"user"},{"event_type":"output.transcript.delta","transcript_id":"t1","text":"open "},{"event_type":"output.transcript.delta","transcript_id":"t1","text":"settings"},{"event_type":"output.transcript.stop","transcript_id":"t1"}]}"#,
                &mut pstate
            ),
            vec![
                LiveServerEvent::Interrupted,
                LiveServerEvent::UserTranscript("open settings".into()),
            ]
        );
        assert_eq!(
            parse_gemini_interactions_events(
                r#"{"event_type":"function_call","call_id":"fc9","name":"wingsuit_find","arguments":{"query":"Submit"}}"#,
                &mut pstate
            ),
            vec![LiveServerEvent::ToolCall {
                id: "fc9".into(),
                name: "wingsuit_find".into(),
                args: json!({"query": "Submit"}),
            }]
        );

        // OpenAI Realtime (gpt-realtime-2.1)
        let rt = build_openai_realtime_session_json();
        assert_eq!(rt["type"], "session.update");
        assert_eq!(
            rt["session"]["audio"]["input"]["turn_detection"]["silence_duration_ms"],
            550
        );
        assert_eq!(
            rt["session"]["audio"]["input"]["noise_reduction"]["type"],
            "far_field"
        );
        assert_eq!(rt["session"]["tools"].as_array().unwrap().len(), 3);
        assert_eq!(
            parse_openai_realtime_message(r#"{"type":"session.created"}"#),
            Some(LiveServerEvent::Connected)
        );
        assert_eq!(
            parse_openai_realtime_message(
                r#"{"type":"response.output_item.done","item":{"type":"function_call","status":"completed","call_id":"fc2","name":"wingsuit_act","arguments":"{\"command\":\"click @\\\"Send\\\"\"}"}}"#
            ),
            Some(LiveServerEvent::ToolCall {
                id: "fc2".into(),
                name: "wingsuit_act".into(),
                args: json!({"command": "click @\"Send\""}),
            })
        );
        assert_eq!(
            parse_openai_realtime_message(r#"{"type":"response.done","response":{"status":"cancelled"}}"#),
            Some(LiveServerEvent::Interrupted)
        );
        assert_eq!(upsample_16k_to_24k_pcm16(&[0, 0, 10, 0]).len(), 6);
        assert_eq!(
            gemini_live_fallback_models("gemini-live-1"),
            vec![
                "gemini-live-1",
                "gemini-4-live",
                "gemini-2.5-flash-native-audio-preview-12-2025"
            ]
        );
        assert_eq!(
            openai_realtime_fallback_models("gpt-realtime-2.1"),
            vec!["gpt-realtime-2.1", "gpt-realtime"]
        );
    }
}
