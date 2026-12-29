// SPDX-License-Identifier: MPL-2.0
//! Standalone in-process **Automater Wingsuit** runtime for Automater Mini.
//!
//! Zero Python, zero Automater account, zero telemetry, zero closed Core deps.
//! Supports BOTH:
//! - **Tier 1 (zero API keys):** Persistent warm locked-down `codex app-server`
//!   (all heavy features + MCP servers disabled, `effort: "low"`), pre-warmed
//!   local STT (`streaming-zipformer` + `parakeet`), Kokoro spoken replies,
//!   real Windows `IUIAutomation` + GPU-scaled hot frame cache, and multi-step loop.
//! - **Tier 2 (BYOK API keys):** Full-duplex **Gemini Live** / **OpenAI Realtime**
//!   voice+vision WebSocket + line-by-line SSE streaming for OpenAI, Anthropic,
//!   Gemini, and OpenRouter.

use crate::{
    answers::{lay_over, said, Answer, AnswerDesk, Ask, AskKind, Outcome},
    own_hand::OwnHand,
    jev::{
        resolve_endpoint, JevClient, JevDecision, JevTestResult, RouteChoice, VetoOutcome,
        JEV_DIRECT_MODEL,
    },
    wingsuit_voice::{WingsuitVoicePhase, WingsuitVoiceSnapshot},
};
use automater_hotkey::{EscapeAction, EscapeKillSwitch};
use automater_os_control::{
    probe_live_readiness, process_identity, LocalDesktopTarget, NativePlatformDriver, ProcessIdentity,
    ReadinessReport, APP_OUT_OF_REACH, MAC_INPUT_NOT_ALLOWED, MINI_IN_THE_WAY, PICTURE_HELD,
};
#[cfg(test)]
use automater_wingsuit_core::FakeTarget;
use automater_wingsuit_core::{
    build_planner_with_key, detect_configured_api_providers, detect_installed_clis,
    poll_local_ai_sessions, resolve_at_target_command, safety::{SILENT, UNSEEN}, session::Lease, AgentDotState, AgentSessionDot,
    BossActionPolicy, BossVerb, BoxFuture, CaptureScope, Command, CoordScale, DeciderAnswer,
    DeciderBackend, DeciderQuestion, ExecutionMode, HostPlatform, InstantContext, LineParser,
    LivePhase, LiveProvider, LiveSessionState, LocalHeuristicDecider, MouseButton, ProviderSpec, Routine,
    RoutineStep, SafetyContext, SafetyVerdict, SixClocks, StepOutcome, SupervisorPolicy,
    TargetKind, TaskReport, WingsuitEngine, WingsuitOwner, WingsuitSeatArbiter, WingsuitTarget,
    DEFAULT_GEMINI_DUPLEX_MODEL, DEFAULT_GEMINI_LIVE_MODEL, DEFAULT_OPENAI_REALTIME_MODEL,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod background;
mod one_app;
use background::Background;
pub use background::is_quiet;
use one_app::{Choosing, Front, LastApps, OneApp, Reach};

const MAX_RECENT_TASKS: usize = 25;
// One line in the Control drawer holds about 46 characters.
const GUIDE_ONLY_SHOWS: &str = "Pick Background or Drive, then ask again.";
const NOTHING_DONE: &str = "Mini could not do that.";
const APP_CHANGED: &str = "The app changed. Please ask again.";
const MODE_CHANGED: &str = "The mode changed. Please ask again.";
const NO_APP_YET: &str = "wingsuit_no_app_yet";
/// What a model cannot know when Control works in one app.
const APP_HINT: &str = "Control works in one app. The screenshot shows only this app, with black around it. \
    What you open takes its place. A click outside of it is refused and ends the request.";
pub const MAX_RECEIPTS: usize = 3;
const PROVIDER_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
#[cfg_attr(test, allow(dead_code))]
const WINGSUIT_KEYRING_SERVICE: &str = "ai.automater.lite.provider-credential";
const WINGSUIT_VENDORS: &[&str] = &["gemini", "openai", "anthropic", "openrouter", "typesafe"];

/// Persistence abstraction for Wingsuit BYOK API keys.
pub trait WingsuitKeyStore: Send + Sync {
    fn load_key(&self, vendor: &str) -> Result<Option<String>, String>;
    fn store_key(&self, vendor: &str, value: &str) -> Result<(), String>;
    fn delete_key(&self, vendor: &str) -> Result<(), String>;
}

/// OS keyring-backed store for Wingsuit API keys.
///
/// Uses service `ai.automater.lite.provider-credential` and account
/// `wingsuit:{vendor}` (matching Core's `ai.automater.` macOS Keychain broker
/// prefix & `LEGACY_LITE_SERVICES`).
#[cfg_attr(test, allow(dead_code))]
#[derive(Debug, Default)]
pub struct KeyringWingsuitStore;

#[cfg_attr(test, allow(dead_code))]
impl KeyringWingsuitStore {
    fn entry(vendor: &str) -> Result<automater_std::keyring::Entry, String> {
        automater_std::keyring::Entry::new(WINGSUIT_KEYRING_SERVICE, &format!("wingsuit:{vendor}"))
            .map_err(|e| format!("wingsuit_keyring_error: {e}"))
    }
}

impl WingsuitKeyStore for KeyringWingsuitStore {
    fn load_key(&self, vendor: &str) -> Result<Option<String>, String> {
        let entry = Self::entry(vendor)?;
        match entry.get_password() {
            Ok(val) => {
                let trimmed = val.trim().to_string();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed))
                }
            }
            Err(automater_std::keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("wingsuit_keyring_error: {e}")),
        }
    }

    fn store_key(&self, vendor: &str, value: &str) -> Result<(), String> {
        let entry = Self::entry(vendor)?;
        entry
            .set_password(value)
            .map_err(|e| format!("wingsuit_keyring_error: {e}"))
    }

    fn delete_key(&self, vendor: &str) -> Result<(), String> {
        let entry = Self::entry(vendor)?;
        match entry.delete_password() {
            Ok(()) | Err(automater_std::keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("wingsuit_keyring_error: {e}")),
        }
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
pub struct InMemoryWingsuitStore {
    keys: Mutex<BTreeMap<String, String>>,
}

#[cfg(test)]
impl WingsuitKeyStore for InMemoryWingsuitStore {
    fn load_key(&self, vendor: &str) -> Result<Option<String>, String> {
        Ok(lock(&self.keys).get(vendor).cloned())
    }

    fn store_key(&self, vendor: &str, value: &str) -> Result<(), String> {
        lock(&self.keys).insert(vendor.to_string(), value.to_string());
        Ok(())
    }

    fn delete_key(&self, vendor: &str) -> Result<(), String> {
        lock(&self.keys).remove(vendor);
        Ok(())
    }
}

fn normalize_vendor(vendor: &str) -> Option<&'static str> {
    match vendor.trim().to_ascii_lowercase().as_str() {
        "gemini" | "google" => Some("gemini"),
        "openai" => Some("openai"),
        "anthropic" => Some("anthropic"),
        "openrouter" => Some("openrouter"),
        "typesafe" | "jev" => Some("typesafe"),
        _ => None,
    }
}

fn load_and_migrate_keys(
    legacy_keys_path: &Path,
    key_store: &dyn WingsuitKeyStore,
) -> BTreeMap<String, String> {
    let mut saved_keys = BTreeMap::new();
    for &vendor in WINGSUIT_VENDORS {
        if let Ok(Some(val)) = key_store.load_key(vendor) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                saved_keys.insert(vendor.to_string(), trimmed.to_string());
            }
        }
    }

    if legacy_keys_path.exists() {
        if let Some(legacy) = fs::read_to_string(legacy_keys_path)
            .ok()
            .and_then(|s| serde_json::from_str::<PersistedApiKeys>(&s).ok())
        {
            let mut all_migrated = true;
            for (raw_vendor, raw_val) in legacy.keys {
                let trimmed = raw_val.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(vendor) = normalize_vendor(&raw_vendor) else {
                    all_migrated = false;
                    continue;
                };
                if saved_keys.contains_key(vendor) {
                    continue;
                }
                match key_store.store_key(vendor, trimmed) {
                    Ok(()) => {
                        saved_keys.insert(vendor.to_string(), trimmed.to_string());
                    }
                    Err(err) => {
                        eprintln!(
                            "[mini-wingsuit] failed migrating legacy API key for {vendor} to OS keyring: {err}"
                        );
                        saved_keys.insert(vendor.to_string(), trimmed.to_string());
                        all_migrated = false;
                    }
                }
            }
            if all_migrated {
                let _ = fs::remove_file(legacy_keys_path);
            }
        }
    }

    saved_keys
}

pub type WingsuitAgentDot = AgentSessionDot;

fn default_true() -> bool {
    true
}

/// Concise action receipt recorded after every local-fast, fleet triage,
/// Jev-routed, or planner task (3-item ring exposed on `WingsuitState.receipts`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WingsuitReceipt {
    pub id: String,
    pub summary: String,
    pub target_app: Option<String>,
    pub at_ms: u64,
    pub reversible: bool,
    pub route: String,
    pub jev_latency_ms: Option<u64>,
    pub jev_vetoed: bool,
}

/// Deterministic `<1 ms` zero-LLM local action matched by [`match_local_fast_path`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalFastAction {
    FleetStatus { summary: String },
    Undo,
    PanicStop,
    Scroll { dy: i32, label: &'static str },
}

/// Formats a concise human-readable summary of Watchtower `boss_dots` with zero LLM calls.
pub fn format_fleet_status_summary(boss_dots: &[WingsuitAgentDot]) -> String {
    if boss_dots.is_empty() {
        return "No active AI sessions in Watchtower right now.".to_string();
    }
    let attention: Vec<&WingsuitAgentDot> = boss_dots
        .iter()
        .filter(|d| d.state.needs_attention())
        .collect();
    if !attention.is_empty() {
        let count = attention.len();
        let noun = if count == 1 { "agent needs" } else { "agents need" };
        let preview: Vec<String> = attention
            .iter()
            .take(3)
            .map(|d| {
                let state_tag = match d.state {
                    AgentDotState::Blocked => "blocked",
                    AgentDotState::Waiting => "waiting",
                    _ => "attention",
                };
                match d.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                    Some(prompt) => format!("{} ({state_tag}: {})", d.title, compact_summary(prompt, 56)),
                    None => format!("{} ({state_tag})", d.title),
                }
            })
            .collect();
        let suffix = if count > 3 {
            format!(" (+{} more)", count - 3)
        } else {
            String::new()
        };
        return format!("{count} {noun} you: {}{suffix}.", preview.join(", "));
    }
    let working: Vec<&WingsuitAgentDot> = boss_dots
        .iter()
        .filter(|d| d.state == AgentDotState::Working)
        .collect();
    if !working.is_empty() {
        let names: Vec<&str> = working.iter().take(3).map(|d| d.title.as_str()).collect();
        let noun = if working.len() == 1 { "agent" } else { "agents" };
        return format!(
            "All clear — {} {noun} working ({}), 0 waiting.",
            working.len(),
            names.join(", ")
        );
    }
    let total = boss_dots.len();
    let noun = if total == 1 { "session" } else { "sessions" };
    format!("All clear — {total} recent AI {noun}, 0 waiting.")
}

fn compact_summary(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Pure `<1 ms` deterministic local fast-path router.
///
/// Recognizes strictly unambiguous single-intent commands (fleet status, undo,
/// panic stop, simple viewport scroll) and NEVER fires on multi-clause or
/// ambiguous sentences (falling straight through to Jev router / planner).
pub fn match_local_fast_path(
    utterance: &str,
    _active_app: Option<&str>,
    boss_dots: &[WingsuitAgentDot],
) -> Option<LocalFastAction> {
    let trimmed = utterance.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    // Never fire on multi-clause sentences with punctuation separators.
    if trimmed.contains(',') || trimmed.contains(';') || trimmed.contains('\n') {
        return None;
    }
    let stripped = trimmed
        .trim_end_matches(|c| matches!(c, '.' | '!' | '?'))
        .trim();
    if stripped.is_empty() {
        return None;
    }
    let collapsed = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if collapsed.len() > 48 || collapsed.split_whitespace().count() > 6 {
        return None;
    }
    // Reject multi-clause connectors unconditionally.
    for connector in [
        " and ", " then ", " but ", " or ", " after ", " before ", " while ", " because ", " if ",
        " when ", " until ",
    ] {
        if collapsed.contains(connector) {
            return None;
        }
    }
    let core = collapsed
        .strip_prefix("please ")
        .unwrap_or(&collapsed)
        .strip_suffix(" please")
        .unwrap_or(collapsed.strip_prefix("please ").unwrap_or(&collapsed))
        .trim();

    match core {
        "check my ais"
        | "check my ai"
        | "check agents"
        | "check my agents"
        | "agent status"
        | "ai status"
        | "who needs me"
        | "which ais need me"
        | "watchtower status"
        | "watchtower"
        | "fleet status"
        | "list agents"
        | "show agents" => Some(LocalFastAction::FleetStatus {
            summary: format_fleet_status_summary(boss_dots),
        }),
        "undo" | "undo last" | "undo that" | "undo last action" => Some(LocalFastAction::Undo),
        "stop" | "cancel" | "abort" | "stop wingsuit" | "panic stop" => {
            Some(LocalFastAction::PanicStop)
        }
        "scroll down" => Some(LocalFastAction::Scroll {
            dy: 360,
            label: "Scrolled down",
        }),
        "scroll up" => Some(LocalFastAction::Scroll {
            dy: -360,
            label: "Scrolled up",
        }),
        "page down" => Some(LocalFastAction::Scroll {
            dy: 960,
            label: "Paged down",
        }),
        "page up" => Some(LocalFastAction::Scroll {
            dy: -960,
            label: "Paged up",
        }),
        _ => None,
    }
}

/// Deterministic 0 ms wake-word detector for Smart Voice Routing.
///
/// Matches a leading `"wingsuit"`, `"hey wingsuit"`, `"ok wingsuit"`,
/// `"okay wingsuit"`, `"wingman"`, `"hey wingman"`, `"ok wingman"`, or
/// `"okay wingman"` followed by whitespace/punctuation and a non-empty command.
/// Mid-sentence mentions (e.g. `"I love using Wingsuit"`) and longer words
/// (e.g. `"Wingsuiting is cool"`) return `None`.
pub fn extract_wingsuit_wake_command(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "hey wingsuit",
        "okay wingsuit",
        "ok wingsuit",
        "wingsuit",
        "hey wingman",
        "okay wingman",
        "ok wingman",
        "wingman",
    ];
    for prefix in PREFIXES {
        if lower.starts_with(prefix) {
            let rest = &trimmed[prefix.len()..];
            // Must end at a separator, never mid-word (e.g. "wingsuiting").
            let first = rest.chars().next()?;
            if first.is_alphanumeric() {
                continue;
            }
            let cleaned = rest
                .trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '—' | '.' | '!')
                })
                .trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
            return None;
        }
    }
    None
}

/// Conservative offline command heuristic used ONLY when `SmartVoiceRouting::AutoJev`
/// is enabled without a configured TypeSafe Jev key (or if Jev times out).
pub fn looks_like_explicit_os_command(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return false;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() < 2 || words.len() > 14 {
        return false;
    }
    let lower = words.join(" ").to_ascii_lowercase();
    // Never intercept multi-sentence prose or conversational greetings.
    if lower.contains(". ") || lower.contains("? ") || lower.contains("! ") {
        return false;
    }
    for prose_prefix in ["hi ", "hey ", "hello ", "dear ", "thanks ", "thank you "] {
        if lower.starts_with(prose_prefix) {
            return false;
        }
    }
    const IMPERATIVE_PREFIXES: &[&str] = &[
        "open ",
        "launch ",
        "switch to ",
        "focus ",
        "close this ",
        "close the ",
        "minimize ",
        "maximize ",
        "scroll down",
        "scroll up",
        "page down",
        "page up",
        "click ",
        "check my ai",
        "check agents",
        "check my agents",
        "watchtower",
        "reply to claude",
        "reply to codex",
        "approve ",
        "deny ",
        "stop wingsuit",
        "undo last action",
    ];
    IMPERATIVE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
}

/// Fast zero-network predicate identifying whether an utterance plausibly asks
/// about AI sessions / Watchtower fleet so Jev Seat 1 (`classify_route`) does NOT
/// add a 300–1,200 ms serial HTTPS hop before normal desktop screen commands.
pub fn utterance_mentions_ai_fleet(utterance: &str) -> bool {
    let lower = utterance.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "agent",
        "agents",
        "assistant",
        "assistants",
        "watchtower",
        "fleet",
        "claude",
        "codex",
        "grok",
        "kimi",
        "session",
        "sessions",
        "worker",
        "workers",
        "stuck",
        "waiting on me",
        "needs me",
        "need me",
        "blocked",
        "my ai",
        "my ais",
        "coding ai",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// ASCII word-boundary match so benign words ("display", "dropdown", "gmail",
/// "form", "wireless") never false-trigger on short sensitive roots ("pay", "drop",
/// "mail", "rm", "wire").
fn contains_whole_word(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let nlen = needle_lower.len();
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(needle_lower) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let end = abs + nlen;
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Fast zero-network predicate identifying whether a Drive utterance plausibly
/// requests a destructive, external, or sensitive action so benign commands
/// ("open Settings", "move mouse to the right display", "click dropdown")
/// skip remote Jev Seat 2 HTTPS calls and never suffer false-positive vetoes.
pub fn utterance_looks_sensitive_or_destructive(utterance: &str) -> bool {
    let lower = utterance.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "delete",
        "remove",
        "erase",
        "wipe",
        "format",
        "destroy",
        "purge",
        "uninstall",
        "overwrite",
        "factory reset",
        "drop",
        "rm",
        "send",
        "email",
        "submit",
        "publish",
        "tweet",
        "pay",
        "buy",
        "purchase",
        "checkout",
        "transfer",
        "wire",
        "merge",
        "git push",
        "deploy",
        "sudo",
        "shutdown",
        "restart",
        "reboot",
        "kill",
        "terminate",
        "grant",
        "approve",
        "password",
        "token",
        "secret",
        "credential",
        "bank",
        "credit card",
    ];
    KEYWORDS.iter().any(|kw| contains_whole_word(&lower, kw))
}

/// True only when either the user's utterance OR the proposed planner command
/// itself looks genuinely destructive, external, or sensitive. Ordinary local
/// desktop navigation (`Move`, `Scroll`, benign `Click`/`Open`/`Type`/`Press`)
/// stays on the `<0.1 ms` deterministic safety + local heuristic path instead of
/// hitting remote fail-closed Jev Seat 2.
pub fn command_looks_sensitive_or_destructive(utterance: &str, cmd: Option<&Command>) -> bool {
    if utterance_looks_sensitive_or_destructive(utterance) {
        return true;
    }
    let Some(cmd) = cmd else {
        return false;
    };
    match cmd {
        Command::Boss(BossVerb::ApproveAgent { .. }) => true,
        Command::Boss(
            BossVerb::SendAgent { prompt, .. } | BossVerb::Handoff { context: prompt, .. },
        ) => utterance_looks_sensitive_or_destructive(prompt),
        Command::Type { text } | Command::TypeElement { text, .. } => {
            utterance_looks_sensitive_or_destructive(text)
        }
        Command::Press { chord } => {
            let norm = chord.to_ascii_lowercase().replace(' ', "");
            norm.contains("delete")
                || matches!(
                    norm.as_str(),
                    "cmd+q"
                        | "alt+f4"
                        | "cmd+w"
                        | "ctrl+w"
                        | "ctrl+f4"
                        | "cmd+shift+w"
                        | "ctrl+shift+w"
                        | "cmd+return"
                        | "ctrl+return"
                        | "cmd+enter"
                        | "ctrl+enter"
                )
        }
        Command::Dom(
            automater_wingsuit_core::DomVerb::Click { selector }
            | automater_wingsuit_core::DomVerb::Fill { selector, .. },
        ) => {
            utterance_looks_sensitive_or_destructive(selector)
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetScopeKind {
    #[default]
    Screen,
    PrivateApp,
    AiFleet,
}

/// User-selectable Live Mode voice engine.
///
/// - `Auto`: uses matching Gemini/OpenAI key for that brain, or explicitly saved
///   Gemini (`gemini-live-1`) / OpenAI (`gpt-realtime-2.1`) key alongside CLI planners
///   (`cli:codex`, `cli:claude`) with `wingsuit_delegate`, falling back to `HandsFree`.
/// - `GeminiLive`: Gemini Live `BidiGenerateContent` (`gemini-live-1`).
/// - `GeminiDuplex`: Gemini Live Interactions full-duplex (`gemini-live-duplex-1`).
/// - `OpenAiRealtime`: OpenAI Realtime (`gpt-realtime-2.1`, audio + pruned vision).
/// - `HandsFree`: local Zipformer STT + selected planner/CLI + Kokoro TTS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LiveVoiceMode {
    #[default]
    Auto,
    GeminiLive,
    GeminiDuplex,
    #[serde(rename = "openai-realtime")]
    OpenAiRealtime,
    HandsFree,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiProviderOption {
    pub spec: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WingsuitTaskItem {
    pub id: String,
    pub utterance: String,
    #[serde(
        serialize_with = "crate::ipc_json::serialize_json",
        deserialize_with = "crate::ipc_json::deserialize_json"
    )]
    pub mode: ExecutionMode,
    pub used_instant: bool,
    pub used_routine: Option<String>,
    pub step_count: usize,
    pub total_ms: f64,
    pub answer: Option<String>,
    pub awaiting_confirm: Option<String>,
    pub completed: bool,
    pub created_at_ms: u64,
    pub reversible: bool,
}

/// Validated external window/process identity bound when `target_scope == PrivateApp`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundPrivateApp {
    pub app_name: String,
    pub pid: u32,
    pub window: isize,
    /// When its program started: the system gives the same number to a later one.
    pub start_time_ns: u64,
}

impl BoundPrivateApp {
    pub fn new(app_name: String, app: crate::paste::Target) -> Self {
        let start_time_ns = started_at(app.process_id);
        Self { app_name, pid: app.process_id, window: app.window, start_time_ns }
    }

    /// With the name of its program.
    fn seen(app: crate::paste::Target) -> Self {
        Self::new(crate::paste::foreground_process_name(app).unwrap_or_else(|| "App".into()), app)
    }

    fn at(&self) -> crate::paste::Target {
        crate::paste::Target { window: self.window, process_id: self.pid }
    }

    /// Whether both are the same. A Mac tells apps apart by their program alone.
    fn is(&self, other: &Self) -> bool {
        (self.pid, self.start_time_ns) == (other.pid, other.start_time_ns)
            && (cfg!(target_os = "macos") || self.window == other.window)
    }

    pub fn scope(&self) -> CaptureScope {
        CaptureScope::PrivateApp { pid: self.pid, start_time_ns: self.start_time_ns, app_name: self.app_name.clone() }
    }

    /// Sees this app and acts in it, and in no other.
    pub fn target(&self, seat: Arc<WingsuitSeatArbiter>) -> LocalDesktopTarget<NativePlatformDriver> {
        let process = ProcessIdentity { pid: self.pid, start_time_ns: self.start_time_ns };
        LocalDesktopTarget::new("mini-app", NativePlatformDriver::for_app(seat, self.window as u64, process))
    }
}

/// 0 if the system does not tell.
fn started_at(pid: u32) -> u64 {
    process_identity(pid).map_or(0, |process| process.start_time_ns)
}

/// Host-owned resolution for starting Wingsuit Live Mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EffectiveLiveMode {
    CloudRealtime {
        provider: LiveProvider,
        api_key: String,
        model: String,
        from_saved_key: bool,
    },
    HandsFreeLoop,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WingsuitSnapshot {
    pub protocol: String,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub mode: ExecutionMode,
    pub target_scope: TargetScopeKind,
    pub private_app: Option<String>,
    /// The same by the name that people know.
    pub private_app_label: Option<String>,
    /// Tells two windows of one program apart.
    pub private_app_window: Option<i64>,
    /// "Change": Control takes the next window that the person uses.
    pub choosing_app: bool,
    pub provider_spec: String,
    pub provider_label: String,
    #[cfg(feature = "hosted-optin")]
    pub hosted: crate::hosted::Wallet,
    pub egress_recipient: String,
    pub local_only: bool,
    pub disclosure_accepted: bool,
    pub speak_replies: bool,
    pub run_stage: Option<String>,
    pub voice_phase: WingsuitVoicePhase,
    pub voice_transcript: String,
    pub voice_level: f32,
    pub voice_elapsed_ms: u64,
    pub voice_error: Option<String>,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub live_phase: LivePhase,
    pub live_voice_mode: LiveVoiceMode,
    pub live_effective_label: String,
    pub live_ready_vendors: Vec<String>,
    pub live_provider_label: Option<String>,
    pub live_error: Option<String>,
    pub has_live_key: bool,
    pub saved_key_vendors: Vec<String>,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub owner: WingsuitOwner,
    pub owner_label: Option<String>,
    pub can_take_over: bool,
    pub detected_clis: BTreeMap<String, bool>,
    pub configured_api_providers: Vec<ApiProviderOption>,
    pub attention_agents: usize,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub boss_dots: Vec<AgentSessionDot>,
    /// What waits for the person and can be answered here, oldest first.
    pub asks: Vec<Ask>,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub supervisor_policy: SupervisorPolicy,
    pub recent_tasks: Vec<WingsuitTaskItem>,
    #[serde(serialize_with = "crate::ipc_json::serialize_json")]
    pub routines: Vec<Routine>,
    pub pending_confirm: Option<String>,
    /// Only while the open question is about an app that shows no buttons: whether the desktop
    /// lets apps show them. Off: the person can turn it on. On: the app has to start again.
    pub accessibility_on: Option<bool>,
    pub undo_depth: usize,
    pub receipts: Vec<WingsuitReceipt>,
    pub has_jev_key: bool,
    pub jev_enabled: bool,
    pub jev_model: String,
    pub jev_last_decision: Option<JevDecision>,
    pub ready: bool,
    pub readiness_problems: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedWingsuitConfig {
    #[serde(
        serialize_with = "crate::ipc_json::serialize_json",
        deserialize_with = "crate::ipc_json::deserialize_json"
    )]
    mode: ExecutionMode,
    target_scope: TargetScopeKind,
    provider_spec: String,
    disclosure_accepted: bool,
    #[serde(default = "default_true")]
    speak_replies: bool,
    #[serde(default)]
    live_voice_mode: LiveVoiceMode,
    #[serde(
        serialize_with = "crate::ipc_json::serialize_json",
        deserialize_with = "crate::ipc_json::deserialize_json"
    )]
    supervisor_policy: SupervisorPolicy,
    #[serde(
        serialize_with = "crate::ipc_json::serialize_json",
        deserialize_with = "crate::ipc_json::deserialize_json"
    )]
    routines: Vec<Routine>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct PersistedApiKeys {
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
enum PendingConfirm {
    Command {
        command: Command,
        reason: String,
    },
    TriageReply {
        session_id: String,
        title: String,
        reply: String,
        reason: String,
    },
    DriveUtterance {
        utterance: String,
        reason: String,
    },
}

impl PendingConfirm {
    fn display_reason(&self) -> String {
        match self {
            Self::Command { reason, .. }
            | Self::TriageReply { reason, .. }
            | Self::DriveUtterance { reason, .. } => reason.clone(),
        }
    }
}

/// The step Mini asks about, worded for the person who answers Deny or Allow.
/// Typed text and targets stay complete: the answer covers exactly this step.
fn pending_label(command: &Command, reason: &str) -> String {
    let step = match command {
        Command::Press { chord } => {
            let keys = chord.split('+').map(|key| {
                let (first, rest) = key.split_at(key.chars().next().map_or(0, char::len_utf8));
                first.to_uppercase() + rest
            });
            format!("Press {}", keys.collect::<Vec<_>>().join("+"))
        }
        Command::Type { text } | Command::TypeElement { text, .. } => format!("Type “{text}”"),
        Command::Open { target } => format!("Open {target}"),
        Command::Click { x, y, button, count } => {
            let verb = match (button, count) {
                (MouseButton::Right, _) => "Right-click",
                (MouseButton::Middle, _) => "Middle-click",
                (MouseButton::Left, 2..) => "Double-click",
                (MouseButton::Left, _) => "Click",
            };
            format!("{verb} at {x}, {y}")
        }
        Command::Drag { x1, y1, x2, y2 } => format!("Drag from {x1}, {y1} to {x2}, {y2}"),
        // The command only knows the element's number; the safety check quotes its name.
        Command::PressElement { .. } => {
            match reason.split_once('`').and_then(|(_, rest)| rest.rsplit_once('`')) {
                Some((name, _)) => format!("Press “{name}”"),
                None => format!("{command:?}"),
            }
        }
        _ => format!("{command:?}"),
    };
    // Nobody but the person can look now.
    match reason {
        _ if reason.starts_with(UNSEEN) => format!("{step} (cannot read the screen)"),
        _ if reason.starts_with(SILENT) => format!("{step} ({SILENT})"),
        _ => step,
    }
}

struct Inner {
    mode: ExecutionMode,
    target_scope: TargetScopeKind,
    /// The app that Control works in. In Background always there, even if no app is open.
    one_app: Option<Arc<OneApp>>,
    choosing: Option<Choosing>,
    provider_spec: String,
    disclosure_accepted: bool,
    speak_replies: bool,
    live_voice_mode: LiveVoiceMode,
    run_stage: Option<String>,
    live: LiveSessionState,
    live_error: Option<String>,
    live_frame_scale: Option<CoordScale>,
    kill_switch: EscapeKillSwitch,
    supervisor_policy: SupervisorPolicy,
    recent_tasks: Vec<WingsuitTaskItem>,
    receipts: Vec<WingsuitReceipt>,
    next_receipt_id: u64,
    routines: Vec<Routine>,
    boss_dots: Vec<AgentSessionDot>,
    attention_agents: usize,
    undo_depth: usize,
    pending_confirm: Option<PendingConfirm>,
    /// Where the step of the open question would go, and the app there. Only there a yes counts.
    asked_at: Option<(Arc<dyn WingsuitTarget>, Option<BoundPrivateApp>)>,
    /// `WingsuitSnapshot::accessibility_on`, for the last question about a step.
    accessibility_on: Option<bool>,
    next_task_id: u64,
    manual_takeover: bool,
    owns_seat: bool,
    shutting_down: bool,
    readiness: ReadinessReport,
    detected_clis: BTreeMap<String, bool>,
    configured_api_providers: Vec<ApiProviderOption>,
    last_provider_refresh: Instant,
    api_keys: BTreeMap<String, String>,
    jev_enabled: bool,
    jev_last_decision: Option<JevDecision>,
    /// Short post-submit grace window (`session_id -> (submitted_at, prev_updated_at_ms, summary)`)
    /// so a Watchtower poll before Claude/Codex flushes `tool_result` to disk never bounces the
    /// just-answered Q&A card back up.
    recently_answered_qa: BTreeMap<String, (Instant, u64, String)>,
}

pub struct MiniWingsuit {
    #[cfg(feature = "hosted-optin")]
    pub hosted: Arc<crate::hosted::Account>,
    config_path: PathBuf,
    key_store: Arc<dyn WingsuitKeyStore>,
    seat: Arc<WingsuitSeatArbiter>,
    /// What Control does to the screen; none of it answers an AI.
    hand: Arc<OwnHand>,
    /// Lightweight UI/config state — never held during slow CLI/API planner I/O.
    inner: Mutex<Inner>,
    /// Execution engine mutex — only held while executing a task or updating Watchtower.
    engine: Mutex<WingsuitEngine>,
    /// Shared local desktop target so its hot 450 ms frame cache stays warm across turns.
    local_target: Arc<dyn WingsuitTarget>,
    /// Background's own way of acting, on systems that have one.
    background: Option<Background>,
    /// What is in front, and how to act in one app (injectable in tests).
    front: Front,
    reach: Reach,
    last_apps: LastApps,
    /// The target that works right now, or did last. Only changed while the engine is locked.
    worked_in: Mutex<Option<Arc<dyn WingsuitTarget>>>,
    /// Prevents stacking duplicate speculative frame pre-capture threads.
    prewarming_frame: Arc<AtomicBool>,
    /// Shared cancellation flag checked between streamed commands and multi-step turns.
    /// Ends the order that has the engine.
    cancel_flag: Arc<AtomicBool>,
    /// How often the person stopped everything. An order from before a stop ends, also while
    /// it waits for the engine.
    stops: AtomicU64,
    /// Every order, step of live voice, yes and undo has a copy until it has ended.
    at_work: Arc<()>,
    /// Liveness predicate for bound `PrivateApp` targets (injectable in tests).
    target_alive: Box<dyn Fn(&BoundPrivateApp) -> bool + Send + Sync>,
    /// Whether the system lets Mini read names and press things (injectable in tests).
    input_allowed: fn() -> bool,
    /// Asks Core for the screen, if Core runs (injectable in tests). It gives that to one at a
    /// time, and whoever has it already is refused as well.
    take_turn: TakeTurn,
    /// Whether the desktop lets apps show their buttons, and how to turn that on (injectable in tests).
    accessibility: (fn() -> Option<bool>, fn() -> automater_std::err::Result<()>),
    /// Opt-in BYOK TypeSafe Jev micro-decision client (offline transport during `cargo test`).
    jev: Arc<JevClient>,
    /// What Claude and Codex wait with. It stays on this computer: the page
    /// shows it, while Jev and a cloud voice never get its text.
    pub answers: Arc<AnswerDesk>,
}

type TakeTurn = Box<dyn Fn() -> Result<Option<Lease>, String> + Send + Sync>;

fn default_bound_target_alive(bound: &BoundPrivateApp) -> bool {
    started_at(bound.pid) == bound.start_time_ns && crate::paste::is_target_live(bound.at())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs an async future synchronously without EVER panicking if the caller happens
/// to be on an active Tokio runtime worker thread.
fn block_on_safe<F>(fut: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if automater_std::async_rt::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| tauri::async_runtime::block_on(fut))
                .join()
                .expect("wingsuit blocking helper thread")
        })
    } else {
        tauri::async_runtime::block_on(fut)
    }
}

/// The code for a step that failed. What the person can put right gets its own, so that Mini
/// can say what to do.
fn step_error(err: &automater_std::err::Error, otherwise: &str) -> String {
    let said = format!("{err:#}");
    let code = if said.contains(MAC_INPUT_NOT_ALLOWED) {
        "wingsuit_needs_accessibility"
    } else if said.contains(APP_OUT_OF_REACH) {
        "wingsuit_app_out_of_reach"
    } else if said.contains(MINI_IN_THE_WAY) {
        "wingsuit_mini_in_the_way"
    } else if said.contains(PICTURE_HELD) {
        "wingsuit_picture_held"
    } else {
        otherwise
    };
    code.to_string()
}

/// The whole screen. Drive reaches what Mini hides on it, so there the picture shows that.
fn whole_screen(mode: ExecutionMode) -> CaptureScope {
    match mode {
        ExecutionMode::Drive => CaptureScope::OtherApps { display_index: 0 },
        _ => CaptureScope::WholeDisplay { display_index: 0 },
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn build_local_target(kind: TargetKind, seat: Arc<WingsuitSeatArbiter>, hand: &Arc<OwnHand>) -> Arc<dyn WingsuitTarget> {
    #[cfg(test)]
    {
        let _ = seat;
        hand.on(FakeTarget::new("mini-local", kind))
    }
    #[cfg(not(test))]
    {
        let _ = kind;
        hand.on(Arc::new(LocalDesktopTarget::new(
            "mini-local",
            NativePlatformDriver::for_other_apps(seat),
        )))
    }
}

fn front_of_this_system() -> Front {
    #[cfg(test)]
    return Arc::new(|| crate::paste::ForegroundObservation::Unavailable);
    #[cfg(not(test))]
    Arc::new(crate::paste::observe_foreground)
}

fn reach_on_this_system(seat: Arc<WingsuitSeatArbiter>, hand: Arc<OwnHand>) -> Reach {
    #[cfg(test)]
    return Arc::new(move |_| {
        let _ = &seat;
        hand.on(FakeTarget::new("mini-app", TargetKind::LocalDesktop))
    });
    #[cfg(not(test))]
    Arc::new(move |app| hand.on(Arc::new(app.target(Arc::clone(&seat)))))
}

fn merge_api_providers(
    detected: Vec<(String, String)>,
    saved_keys: &BTreeMap<String, String>,
) -> Vec<ApiProviderOption> {
    let mut out: Vec<ApiProviderOption> = Vec::with_capacity(detected.len() + 4);
    // Preserve every detected provider (including local GPU `ollama:*` models) in order.
    for (spec, label) in detected {
        if !out.iter().any(|o| o.spec == spec) {
            out.push(ApiProviderOption { spec, label });
        }
    }
    let extra = [
        ("gemini", "gemini:gemini-3.1-flash-lite", "Gemini · 3.1 Flash Lite (Fast)"),
        ("gemini", "gemini:gemini-2.5-flash", "Gemini · 2.5 Flash"),
        ("openai", "openai:gpt-6-luna", "OpenAI · GPT-6 Luna (Fast)"),
        ("openai", "openai:gpt-4o", "OpenAI · gpt-4o"),
        ("anthropic", "anthropic:claude-haiku-5.5", "Anthropic · Haiku 5.5 (Fast)"),
        ("anthropic", "anthropic:claude-sonnet-4-20250514", "Anthropic · Claude Sonnet"),
        ("openrouter", "openrouter:anthropic/claude-haiku-5.5", "OpenRouter · Haiku 5.5 (Fast)"),
    ];
    for (vendor, spec, label) in extra {
        if saved_keys.get(vendor).is_some_and(|v| !v.trim().is_empty())
            && !out.iter().any(|o| o.spec == spec)
        {
            out.push(ApiProviderOption {
                spec: spec.to_string(),
                label: label.to_string(),
            });
        }
    }
    out
}

fn compute_api_providers(saved_keys: &BTreeMap<String, String>) -> Vec<ApiProviderOption> {
    merge_api_providers(detect_configured_api_providers(), saved_keys)
}

/// Non-blocking background pre-warm that tells a local Ollama daemon to keep
/// `model` loaded in VRAM (`keep_alive: "30m"`) so the first vision turn runs
/// at warm GPU latency instead of cold-loading from disk.
#[cfg(not(test))]
fn prewarm_ollama_model(spec: &str) {
    let Some(model) = spec
        .strip_prefix("ollama:")
        .map(str::trim)
        .filter(|m| !m.is_empty())
    else {
        return;
    };
    let model = model.to_string();
    let base = std::env::var("OLLAMA_HOST")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with("http://") || s.starts_with("https://") {
                s
            } else {
                format!("http://{s}")
            }
        })
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());
    let url = format!("{base}/api/chat");
    let body = serde_json::json!({
        "model": model,
        "messages": [],
        "keep_alive": "30m",
    })
    .to_string();
    let _ = std::thread::Builder::new()
        .name("mini-wingsuit-ollama-warm".into())
        .spawn(move || {
            if let Ok(client) = automater_std::http::blocking::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
            {
                let _ = client
                    .post(&url)
                    .header("content-type", "application/json")
                    .body(body)
                    .send();
            }
        });
}

#[cfg(test)]
fn prewarm_ollama_model(_spec: &str) {}

#[cfg(not(test))]
fn prewarm_codex_for_mode(spec: &str, mode: ExecutionMode) {
    if !spec.trim().to_ascii_lowercase().starts_with("cli:codex") {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let _ = automater_wingsuit_core::warm_codex_app_server_for_mode(mode).await;
    });
}

#[cfg(test)]
fn prewarm_codex_for_mode(_spec: &str, _mode: ExecutionMode) {}

fn is_fast(spec: &str) -> bool {
    #[cfg(feature = "hosted-optin")]
    return matches!(ProviderSpec::parse(spec), Ok(ProviderSpec::AutomaterFast));
    #[cfg(not(feature = "hosted-optin"))]
    { let _ = spec; false }
}

impl MiniWingsuit {
    pub fn new(app_data_dir: &Path, shared_write_dir: &Path) -> Self {
        #[cfg(test)]
        let key_store: Arc<dyn WingsuitKeyStore> = Arc::new(InMemoryWingsuitStore::default());
        #[cfg(not(test))]
        let key_store: Arc<dyn WingsuitKeyStore> = Arc::new(KeyringWingsuitStore);
        Self::new_in_dir_with_store(app_data_dir, shared_write_dir, key_store)
    }

    pub fn new_in_dir_with_store(
        app_data_dir: &Path,
        shared_write_dir: &Path,
        key_store: Arc<dyn WingsuitKeyStore>,
    ) -> Self {
        let config_path = app_data_dir.join("wingsuit-config.json");
        let legacy_keys_path = app_data_dir.join("wingsuit-keys.json");
        let saved_keys = load_and_migrate_keys(&legacy_keys_path, key_store.as_ref());

        let detected_clis = detect_installed_clis();
        let configured_api_providers = compute_api_providers(&saved_keys);

        let saved: PersistedWingsuitConfig = fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| {
                let default_provider = {
                    #[cfg(test)]
                    {
                        "fake:demo".to_string()
                    }
                    #[cfg(not(test))]
                    {
                        // Identical neutral local-first defaults in both Official & Community builds.
                        // Automater Fast stays dormant/opt-in until the user explicitly chooses it.
                        if detected_clis.get("codex").copied().unwrap_or(false) {
                            "cli:codex".to_string()
                        } else if let Some(opt) = configured_api_providers.first() {
                            opt.spec.clone()
                        } else if detected_clis.get("claude").copied().unwrap_or(false) {
                            "cli:claude".to_string()
                        } else {
                            "fake:demo".into()
                        }
                    }
                };
                PersistedWingsuitConfig {
                    mode: ExecutionMode::Background,
                    target_scope: TargetScopeKind::Screen,
                    provider_spec: default_provider,
                    disclosure_accepted: false,
                    speak_replies: true,
                    live_voice_mode: LiveVoiceMode::Auto,
                    supervisor_policy: SupervisorPolicy::NotifyAndAsk,
                    routines: Vec::new(),
                }
            });

        let mut engine = WingsuitEngine::default();
        engine.routines = saved.routines.clone();
        engine.watchtower = automater_wingsuit_core::Watchtower::new(saved.supervisor_policy);

        let seat = Arc::new(WingsuitSeatArbiter::new(
            shared_write_dir,
            "ai.automater.mini",
            "Automater Mini",
            1,
            std::process::id(),
        ));
        let owns_seat = seat.try_claim(now_ms(), false).unwrap_or(false);

        let hand = Arc::new(OwnHand::default());

        let readiness = probe_live_readiness();
        let active_provider_spec = if saved.provider_spec.is_empty() || ProviderSpec::parse(&saved.provider_spec).is_err() {
            "fake:demo".to_string()
        } else {
            saved.provider_spec
        };
        prewarm_ollama_model(&active_provider_spec);

        let mini = Self {
            #[cfg(feature = "hosted-optin")]
            hosted: Arc::default(),
            config_path,
            key_store,
            seat: Arc::clone(&seat),
            inner: Mutex::new(Inner {
                mode: saved.mode,
                // Nobody knows by now which app that was.
                target_scope: match saved.target_scope {
                    TargetScopeKind::PrivateApp => TargetScopeKind::Screen,
                    scope => scope,
                },
                one_app: None,
                choosing: None,
                provider_spec: active_provider_spec,
                disclosure_accepted: saved.disclosure_accepted,
                speak_replies: saved.speak_replies,
                live_voice_mode: saved.live_voice_mode,
                run_stage: None,
                live: LiveSessionState::default(),
                live_error: None,
                live_frame_scale: None,
                kill_switch: EscapeKillSwitch::default(),
                supervisor_policy: saved.supervisor_policy,
                recent_tasks: Vec::new(),
                receipts: Vec::new(),
                next_receipt_id: 0,
                routines: saved.routines,
                boss_dots: Vec::new(),
                attention_agents: 0,
                undo_depth: 0,
                pending_confirm: None,
                asked_at: None,
                accessibility_on: None,
                next_task_id: 1,
                manual_takeover: false,
                owns_seat,
                shutting_down: false,
                readiness,
                detected_clis,
                configured_api_providers,
                last_provider_refresh: Instant::now(),
                api_keys: saved_keys,
                jev_enabled: false,
                jev_last_decision: None,
                recently_answered_qa: BTreeMap::new(),
            }),
            engine: Mutex::new(engine),
            background: Background::of_this_system(&seat, &hand),
            front: front_of_this_system(),
            reach: reach_on_this_system(Arc::clone(&seat), Arc::clone(&hand)),
            last_apps: Arc::default(),
            worked_in: Mutex::default(),
            local_target: build_local_target(TargetKind::LocalDesktop, seat, &hand),
            hand,
            prewarming_frame: Arc::new(AtomicBool::new(false)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            stops: AtomicU64::new(0),
            at_work: Arc::default(),
            target_alive: Box::new(default_bound_target_alive),
            input_allowed: automater_os_control::input_allowed,
            take_turn: Box::new(automater_wingsuit_core::session::wingsuit),
            accessibility: (automater_os_control::accessibility_on, automater_os_control::turn_on_accessibility),
            jev: Arc::new(JevClient::default_for_runtime()),
            answers: Arc::default(),
        };
        if saved.mode == ExecutionMode::Background {
            mini.follow_the_mode(&mut lock(&mini.inner), saved.mode);
        }
        mini
    }

    pub fn disclosure_accepted(&self) -> bool {
        lock(&self.inner).disclosure_accepted
    }

    pub fn target_scope(&self) -> TargetScopeKind {
        lock(&self.inner).target_scope
    }

    pub fn set_jev_enabled(&self, enabled: bool) {
        lock(&self.inner).jev_enabled = enabled;
    }

    #[cfg(test)]
    pub fn set_jev_transport(&self, transport: Arc<dyn crate::jev::JevTransport>) {
        self.jev.set_transport(transport);
    }

    fn resolve_jev_key_locked(g: &Inner) -> Option<String> {
        // A sponsored request must not also send context to a separate BYOK classifier.
        if is_fast(&g.provider_spec) { return None; }
        #[cfg(test)]
        {
            g.api_keys
                .get("typesafe")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        }
        #[cfg(not(test))]
        {
            crate::jev::resolve_api_key(&g.api_keys)
        }
    }

    fn push_receipt_locked(
        g: &mut Inner,
        summary: String,
        target_app: Option<String>,
        reversible: bool,
        route: &str,
        jev_latency_ms: Option<u64>,
        jev_vetoed: bool,
    ) {
        g.next_receipt_id += 1;
        g.receipts.insert(
            0,
            WingsuitReceipt {
                id: format!("rcpt-{}", g.next_receipt_id),
                summary: compact_summary(&summary, 120),
                target_app,
                at_ms: now_ms(),
                reversible,
                route: route.to_string(),
                jev_latency_ms,
                jev_vetoed,
            },
        );
        g.receipts.truncate(MAX_RECEIPTS);
    }

    /// Connectivity test for `mini_jev_test` (never touches network during `cargo test`).
    pub fn test_jev(&self) -> JevTestResult {
        let key = {
            let g = lock(&self.inner);
            Self::resolve_jev_key_locked(&g)
        };
        self.jev.test_connection(key.as_deref())
    }

    pub fn seat(&self) -> Arc<WingsuitSeatArbiter> {
        Arc::clone(&self.seat)
    }

    /// True while a Wingsuit run, Live session, or pending confirmation is active. The stage
    /// alone does not tell: whatever ends first clears it, also for those that still run.
    pub fn is_active(&self) -> bool {
        let g = lock(&self.inner);
        Arc::strong_count(&self.at_work) > 1
            || g.run_stage.is_some()
            || g.live.phase != LivePhase::Off
            || g.pending_confirm.is_some()
    }

    /// True when the active Wingsuit provider is strictly local-only (Demo, Ollama,
    /// LM Studio, or local OpenAI-compatible server).
    pub fn is_local_only(&self) -> bool {
        let g = lock(&self.inner);
        ProviderSpec::parse(&g.provider_spec)
            .unwrap_or(ProviderSpec::Demo)
            .is_local_only()
    }

    /// True only when hosted opt-in is compiled in AND the user explicitly opted
    /// into Automater Fast (selected `automater:fast` or has an active hosted session).
    pub fn is_hosted_opted_in(&self) -> bool {
        #[cfg(feature = "hosted-optin")]
        {
            let g = lock(&self.inner);
            is_fast(&g.provider_spec) || self.hosted.snapshot().connected
        }
        #[cfg(not(feature = "hosted-optin"))]
        {
            false
        }
    }

    /// True only when the user's active Wingsuit provider is explicitly Codex CLI.
    pub fn is_codex_provider_selected(&self) -> bool {
        let g = lock(&self.inner);
        matches!(
            ProviderSpec::parse(&g.provider_spec),
            Ok(ProviderSpec::LocalCli { ref cli, .. }) if cli.eq_ignore_ascii_case("codex")
        )
    }

    /// Clears recent Wingsuit task projections, action receipts, Jev telemetry,
    /// and resets the undo journal/depth.
    pub fn clear_recent_activity(&self) {
        {
            let mut g = lock(&self.inner);
            g.recent_tasks.clear();
            g.receipts.clear();
            g.undo_depth = 0;
            g.pending_confirm = None;
            g.jev_last_decision = None;
        }
        if let Ok(mut eng) = self.engine.try_lock() {
            while eng.undo.pop_latest().is_some() {}
        }
    }

    pub fn shutdown(&self) {
        self.stop_orders();
        self.stop_control();
        let mut g = lock(&self.inner);
        g.shutting_down = true;
        g.live.stop();
        let _ = self.seat.release(now_ms());
    }

    pub fn has_codex_cli(&self) -> bool {
        lock(&self.inner)
            .detected_clis
            .get("codex")
            .copied()
            .unwrap_or(false)
    }

    /// Renew independently of dictation. Only an ownership change needs a UI update.
    pub fn poll_seat_changed(&self) -> bool {
        let mut g = lock(&self.inner);
        if g.shutting_down {
            return false;
        }
        let owns = self
            .seat
            .try_claim(now_ms(), g.manual_takeover)
            .unwrap_or(false);
        std::mem::replace(&mut g.owns_seat, owns) != owns
    }

    /// Current count of Watchtower sessions needing human attention, besides
    /// the chats of these questions.
    pub fn attention_count(&self, besides: &[Ask]) -> usize {
        let asks = |dot: &AgentSessionDot| besides.iter().any(|ask| ask.session_id == dot.session_id);
        lock(&self.inner).boss_dots.iter().filter(|dot| dot.state.needs_attention() && !asks(dot)).count()
    }

    /// Non-blocking Watchtower poll: skips engine sync if a Wingsuit planner
    /// currently holds `self.engine`, so background ticks never stall.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn poll_watchtower(&self) -> bool {
        let jev_enabled = lock(&self.inner).jev_enabled;
        self.poll_watchtower_with_jev(jev_enabled, false)
    }

    /// Like [`MiniWingsuit::poll_watchtower`], applying opt-in Jev Seat 3
    /// (`filter_watchtower_needs_you`) to noisy `blocked` dots when enabled.
    pub fn poll_watchtower_with_jev(&self, jev_enabled: bool, force: bool) -> bool {
        // Fast probe without holding `self.engine` across filesystem I/O: if a planner
        // currently holds the engine mutex, skip immediately without stalling.
        if self.engine.try_lock().is_err() {
            return false;
        }
        let mut scanned = poll_local_ai_sessions(now_ms(), force);
        {
            let mut g = lock(&self.inner);
            // Longer than the longest pause between two looks at a Linux system (30 s).
            g.recently_answered_qa
                .retain(|_, (at, _, _)| at.elapsed() < Duration::from_secs(45));
            if !g.recently_answered_qa.is_empty() {
                let mut expired = Vec::new();
                for dot in &mut scanned {
                    if let Some((_, prev_ts, msg)) = g.recently_answered_qa.get(&dot.session_id) {
                        if dot.updated_at_ms > *prev_ts {
                            expired.push(dot.session_id.clone());
                        } else if dot.state.needs_attention() {
                            dot.state = AgentDotState::Working;
                            dot.prompt_kind = None;
                            dot.questions = None;
                            dot.prompt = Some(msg.clone());
                        }
                    }
                }
                for sid in expired {
                    g.recently_answered_qa.remove(&sid);
                }
            }
        }
        let dots_changed = if let Ok(mut eng) = self.engine.try_lock() {
            let changed = eng.watchtower.sync_scanned(scanned);
            let mut dots = eng.watchtower.list(None);
            drop(eng);
            let filter_changed = self.apply_jev_watchtower_filter_to_dots(&mut dots, jev_enabled);
            let attention = dots.iter().filter(|d| d.state.needs_attention()).count();
            let mut g = lock(&self.inner);
            let ui_changed = g.boss_dots != dots || g.attention_agents != attention;
            g.boss_dots = dots;
            g.attention_agents = attention;
            changed || filter_changed || ui_changed
        } else {
            false
        };
        let should_refresh_providers =
            lock(&self.inner).last_provider_refresh.elapsed() >= PROVIDER_REFRESH_INTERVAL;
        let providers_changed = if should_refresh_providers {
            self.refresh_providers()
        } else {
            false
        };
        dots_changed || providers_changed
    }

    /// Runs Seat 3 (`filter_watchtower_needs_you`) over any `Blocked` dots when
    /// Jev is enabled, active, and non-local. Fail-safe on errors.
    fn apply_jev_watchtower_filter_to_dots(
        &self,
        dots: &mut [AgentSessionDot],
        jev_enabled: bool,
    ) -> bool {
        if !jev_enabled {
            return false;
        }
        let jev_key = {
            let g = lock(&self.inner);
            let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
            if spec.is_local_only() {
                None
            } else {
                Self::resolve_jev_key_locked(&g)
            }
        };
        let Some(key) = jev_key else {
            return false;
        };
        let mut changed = false;
        let mut latest_decision = None;
        for dot in dots.iter_mut() {
            if dot.state != AgentDotState::Blocked {
                continue;
            }
            let outcome = self.jev.filter_watchtower_needs_you(
                &key,
                &dot.session_id,
                dot.updated_at_ms,
                &dot.provider,
                &dot.title,
                dot.prompt.as_deref(),
            );
            if !outcome.keep_blocked {
                dot.state = AgentDotState::Waiting;
                changed = true;
            }
            if let Some(decision) = outcome.decision {
                latest_decision = Some(decision);
            }
        }
        if let Some(dec) = latest_decision {
            lock(&self.inner).jev_last_decision = Some(dec);
        }
        changed
    }

    #[cfg(test)]
    pub fn apply_jev_watchtower_filter_now(&self, jev_enabled: bool) -> bool {
        let mut dots = lock(&self.inner).boss_dots.clone();
        let changed = self.apply_jev_watchtower_filter_to_dots(&mut dots, jev_enabled);
        let attention = dots.iter().filter(|d| d.state.needs_attention()).count();
        let mut g = lock(&self.inner);
        g.boss_dots = dots;
        g.attention_agents = attention;
        changed
    }

    /// Re-probes configured API & local GPU Ollama providers off-lock so newly
    /// started Ollama models appear cleanly without restarting Mini.
    pub fn refresh_providers(&self) -> bool {
        let saved_keys = lock(&self.inner).api_keys.clone();
        let next = compute_api_providers(&saved_keys);
        let has_ollama = next.iter().any(|p| p.spec.starts_with("ollama:"));
        let mut g = lock(&self.inner);
        g.last_provider_refresh = Instant::now();
        let mut changed = false;
        if g.configured_api_providers != next {
            g.configured_api_providers = next;
            changed = true;
        }
        if has_ollama && !g.detected_clis.get("ollama").copied().unwrap_or(false) {
            g.detected_clis.insert("ollama".to_string(), true);
            changed = true;
        }
        changed
    }

    /// Single host-owned scope resolver applied identically to prewarming,
    /// ordinary execution, and Live Mode. Refuses `PrivateApp` whenever the
    /// bound external window/process is missing, stale, or points to Mini itself.
    /// `NO_APP_YET`: Background has none to work in, but can open one.
    fn resolve_capture_scope_locked(&self, g: &Inner) -> Result<CaptureScope, String> {
        match g.target_scope {
            TargetScopeKind::Screen => Ok(whole_screen(g.mode)),
            TargetScopeKind::AiFleet => Ok(CaptureScope::AiFleetOnly),
            TargetScopeKind::PrivateApp => {
                let app = g.app();
                if app.is_none() && g.mode == ExecutionMode::Background {
                    return Err(NO_APP_YET.into());
                }
                app.filter(|app| crate::paste::is_usable(&app.at()) && (self.target_alive)(app))
                    .map(|app| app.scope())
                    .ok_or_else(|| "wingsuit_app_target_unavailable".into())
            }
        }
    }

    /// Speculatively captures the latest screen frame on a background thread so
    /// `LocalDesktopTarget`'s 450 ms `hot_frame` cache is already warm when an
    /// early-transcribed voice utterance lands (0 ms capture wait).
    /// Enforces disclosure consent. Only a picture of the whole screen is kept in that cache.
    pub fn prewarm_frame(&self) {
        let (scope, target) = {
            let g = lock(&self.inner);
            match self.resolve_capture_scope_locked(&g) {
                Ok(scope @ (CaptureScope::WholeDisplay { .. } | CaptureScope::OtherApps { .. }))
                    if g.disclosure_accepted =>
                {
                    (scope, self.target_in(&g))
                }
                _ => return,
            }
        };
        if self.prewarming_frame.swap(true, Ordering::SeqCst) {
            return;
        }
        let flag = Arc::clone(&self.prewarming_frame);
        let spawned = std::thread::Builder::new()
            .name("mini-wingsuit-prewarm-frame".into())
            .spawn(move || {
                let _ = block_on_safe(target.capture_latest_frame(&scope));
                flag.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.prewarming_frame.store(false, Ordering::SeqCst);
        }
    }

    pub fn take_over_seat(&self) -> Result<(), String> {
        let mut g = lock(&self.inner);
        if g.shutting_down || !self.seat.try_claim(now_ms(), true).unwrap_or(false) {
            return Err("wingsuit_seat_failed".into());
        }
        g.manual_takeover = true;
        g.owns_seat = true;
        Ok(())
    }

    /// Configures whether Mini persistently holds the Wingsuit seat over Lite/Desktop
    /// (`manualTakeover: true` on `wingsuit-owner.lock`), immediately claiming it when
    /// enabled so running Lite instances stand aside without needing a restart.
    pub fn set_always_own_seat(&self, always: bool) {
        let mut g = lock(&self.inner);
        g.manual_takeover = always;
        if always && !g.shutting_down {
            if let Ok(claimed) = self.seat.try_claim(now_ms(), true) {
                g.owns_seat = claimed;
            }
        }
    }

    pub fn set_mode(&self, mode: ExecutionMode) -> Result<(), String> {
        self.look_in_front(mode);
        let (saved, spec) = {
            let mut g = lock(&self.inner);
            let (before, target) = (std::mem::replace(&mut g.mode, mode), self.target_in(&g));
            self.follow_the_mode(&mut g, before);
            // What was done somewhere else cannot be undone from here.
            if !Arc::ptr_eq(&target, &self.target_in(&g)) {
                g.undo_depth = 0;
            }
            (self.save_locked(&g), g.provider_spec.clone())
        };
        if saved.is_ok() {
            prewarm_codex_for_mode(&spec, mode);
        }
        saved
    }

    pub fn current_mode(&self) -> ExecutionMode {
        lock(&self.inner).mode
    }

    /// Sets Wingsuit's target scope, for the older looks: in the others the mode decides it.
    /// For `TargetScopeKind::PrivateApp`, binds strictly to a validated external window/process
    /// (never Mini's own PID) and rejects missing/stale targets with
    /// `"wingsuit_app_target_unavailable"`.
    pub fn set_target(
        &self,
        scope: TargetScopeKind,
        private_app: Option<String>,
        external_target: Option<crate::paste::Target>,
    ) -> Result<(), String> {
        let mut g = lock(&self.inner);
        let in_background = g.mode == ExecutionMode::Background;
        let app = match scope {
            TargetScopeKind::PrivateApp => {
                let Some(target) = external_target.filter(crate::paste::is_usable) else {
                    return Err("wingsuit_app_target_unavailable".into());
                };
                let app_name = private_app
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| crate::paste::foreground_process_name(target));
                let Some(app_name) = app_name else {
                    return Err("wingsuit_app_target_unavailable".into());
                };
                let bound = BoundPrivateApp::new(app_name, target);
                if !(self.target_alive)(&bound) {
                    return Err("wingsuit_app_target_unavailable".into());
                }
                Some(bound)
            }
            // It works in one app whatever it looks at.
            TargetScopeKind::Screen | TargetScopeKind::AiFleet if in_background => self.app_used_last(),
            TargetScopeKind::Screen | TargetScopeKind::AiFleet => None,
        };
        g.choosing = None;
        g.target_scope = match scope {
            TargetScopeKind::Screen if in_background => TargetScopeKind::PrivateApp,
            scope => scope,
        };
        self.change_app(&mut g, app);
        self.save_locked(&g)
    }

    /// The whole screen as this mode sees it.
    pub fn whole_screen(&self) -> CaptureScope {
        whole_screen(lock(&self.inner).mode)
    }

    /// The app that Control works in, if it is one app. An error if that is gone.
    pub fn picked_app(&self) -> Result<Option<BoundPrivateApp>, String> {
        let g = lock(&self.inner);
        self.resolve_capture_scope_locked(&g)?;
        Ok(g.app())
    }

    pub fn set_provider(&self, spec: String) -> Result<(), String> {
        ProviderSpec::parse(&spec).map_err(|_| "wingsuit_invalid_provider".to_string())?;
        let (saved, mode) = {
            let mut g = lock(&self.inner);
            if g.live.phase != LivePhase::Off || g.run_stage.is_some() {
                return Err("wingsuit_busy".into());
            }
            // Permission for a local model or another provider does not authorize account usage.
            if g.provider_spec != spec && (is_fast(&g.provider_spec) || is_fast(&spec)) {
                g.disclosure_accepted = false;
                g.pending_confirm = None;
            }
            g.provider_spec = spec.clone();
            (self.save_locked(&g), g.mode)
        };
        if saved.is_ok() {
            prewarm_ollama_model(&spec);
            prewarm_codex_for_mode(&spec, mode);
        }
        saved
    }

    pub fn set_live_voice_mode(&self, mode: LiveVoiceMode) -> Result<(), String> {
        let mut g = lock(&self.inner);
        if g.live.phase != LivePhase::Off {
            return Err("wingsuit_busy".into());
        }
        g.live_voice_mode = mode;
        g.live_error = None;
        self.save_locked(&g)
    }

    pub fn accept_disclosure(&self) -> Result<(), String> {
        let mut g = lock(&self.inner);
        g.disclosure_accepted = true;
        self.save_locked(&g)
    }

    pub fn set_speak_replies(&self, enabled: bool) -> Result<(), String> {
        let mut g = lock(&self.inner);
        g.speak_replies = enabled;
        self.save_locked(&g)
    }

    pub fn speak_replies_enabled(&self) -> bool {
        lock(&self.inner).speak_replies
    }

    /// Saves or clears a user-provided BYOK API key (`gemini`, `openai`, `anthropic`, `openrouter`, `typesafe`).
    /// Keys are stored in the OS keyring (`ai.automater.lite.provider-credential`), never written
    /// to plaintext disk, and never echoed back in snapshots or logs.
    pub fn set_api_key(&self, vendor: &str, api_key: &str) -> Result<(), String> {
        let key_name =
            normalize_vendor(vendor).ok_or_else(|| "wingsuit_invalid_provider".to_string())?;
        let trimmed = api_key.trim();
        automater_std::keyring::ask_to_unlock_again();
        if trimmed.is_empty() {
            self.key_store.delete_key(key_name)?;
        } else {
            self.key_store.store_key(key_name, trimmed)?;
        }
        let mut g = lock(&self.inner);
        if trimmed.is_empty() {
            g.api_keys.remove(key_name);
        } else {
            g.api_keys.insert(key_name.to_string(), trimmed.to_string());
        }
        g.configured_api_providers = compute_api_providers(&g.api_keys);
        g.live_error = None;
        Ok(())
    }

    /// True when a saved TypeSafe key or the configured environment key is available.
    pub fn has_jev_key(&self) -> bool {
        let g = lock(&self.inner);
        Self::resolve_jev_key_locked(&g).is_some()
    }

    /// Resolves whether a spoken dictation utterance should bypass pasting and
    /// route directly to Wingsuit according to `settings.smart_voice_routing`.
    pub fn resolve_smart_voice_command(
        &self,
        text: &str,
        routing: crate::settings::SmartVoiceRouting,
        active_app: Option<&str>,
    ) -> Option<String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        match routing {
            crate::settings::SmartVoiceRouting::Off => None,
            crate::settings::SmartVoiceRouting::WakeWord => extract_wingsuit_wake_command(trimmed),
            crate::settings::SmartVoiceRouting::AutoJev => {
                if let Some(cmd) = extract_wingsuit_wake_command(trimmed) {
                    return Some(cmd);
                }
                let jev_key = {
                    let g = lock(&self.inner);
                    let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
                    if !g.jev_enabled || spec.is_local_only() {
                        None
                    } else {
                        Self::resolve_jev_key_locked(&g)
                    }
                };
                if let Some(key) = jev_key {
                    match self.jev.classify_voice_intent(&key, trimmed, active_app) {
                        Ok(true) => Some(trimmed.to_string()),
                        Ok(false) => None,
                        Err(_) => {
                            looks_like_explicit_os_command(trimmed).then(|| trimmed.to_string())
                        }
                    }
                } else {
                    looks_like_explicit_os_command(trimmed).then(|| trimmed.to_string())
                }
            }
        }
    }

    fn resolve_api_key_locked(g: &Inner, spec: &ProviderSpec) -> Option<String> {
        let vendor = match spec {
            ProviderSpec::Gemini { .. } => Some("gemini"),
            ProviderSpec::OpenAi { .. } => Some("openai"),
            ProviderSpec::Anthropic { .. } => Some("anthropic"),
            ProviderSpec::OpenRouter { .. } => Some("openrouter"),
            _ => None,
        };
        if let Some(v) = vendor {
            if let Some(saved) = g.api_keys.get(v).filter(|s| !s.trim().is_empty()) {
                return Some(saved.clone());
            }
        }
        automater_wingsuit_core::resolve_env_api_key(spec)
    }

    fn lookup_gemini_key_locked(g: &Inner, allow_env: bool) -> Option<(String, bool)> {
        if let Some(key) = g.api_keys.get("gemini").filter(|v| !v.trim().is_empty()) {
            return Some((key.clone(), true));
        }
        if !allow_env {
            return None;
        }
        std::env::var("GEMINI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("GOOGLE_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .map(|key| (key, false))
    }

    fn lookup_openai_key_locked(g: &Inner, allow_env: bool) -> Option<(String, bool)> {
        if let Some(key) = g.api_keys.get("openai").filter(|v| !v.trim().is_empty()) {
            return Some((key.clone(), true));
        }
        if !allow_env {
            return None;
        }
        std::env::var("OPENAI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|key| (key, false))
    }

    /// Resolves the effective Live Mode engine for a non-local brain (`spec`),
    /// respecting `g.live_voice_mode` and Official `automater:fast` boundaries:
    /// - Local-only brains NEVER reach this helper (`live_requires_cloud_provider`).
    /// - `automater:fast` in `Auto`/`HandsFree` runs Hybrid (`HandsFreeLoop`);
    ///   Direct voice (`AutomaterAudio`) is explicitly triggered with `direct == Some(true)`.
    /// - CLI / Anthropic / OpenRouter brains in `Auto` mode automatically pair with an
    ///   **explicitly user-saved** Gemini (`gemini-live-1`) or OpenAI (`gpt-realtime-2.1`)
    ///   key so the Live model handles instant voice+vision while delegating multi-step
    ///   or coding tasks back to the user's selected CLI via `wingsuit_delegate`!
    fn resolve_live_engine_locked(
        g: &Inner,
        spec: &ProviderSpec,
    ) -> Result<EffectiveLiveMode, String> {
        if is_fast(&g.provider_spec) {
            return match g.live_voice_mode {
                LiveVoiceMode::Auto | LiveVoiceMode::HandsFree => Ok(EffectiveLiveMode::HandsFreeLoop),
                LiveVoiceMode::GeminiLive => {
                    let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, true) else {
                        return Err("wingsuit_live_needs_key".into());
                    };
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::GeminiLive,
                        api_key,
                        model: DEFAULT_GEMINI_LIVE_MODEL.to_string(),
                        from_saved_key,
                    })
                }
                LiveVoiceMode::GeminiDuplex => {
                    let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, true) else {
                        return Err("wingsuit_live_needs_key".into());
                    };
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::GeminiDuplex,
                        api_key,
                        model: DEFAULT_GEMINI_DUPLEX_MODEL.to_string(),
                        from_saved_key,
                    })
                }
                LiveVoiceMode::OpenAiRealtime => {
                    let Some((api_key, from_saved_key)) = Self::lookup_openai_key_locked(g, true) else {
                        return Err("wingsuit_live_needs_key".into());
                    };
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::OpenAiRealtime,
                        api_key,
                        model: DEFAULT_OPENAI_REALTIME_MODEL.to_string(),
                        from_saved_key,
                    })
                }
            };
        }

        match g.live_voice_mode {
            LiveVoiceMode::HandsFree => Ok(EffectiveLiveMode::HandsFreeLoop),
            LiveVoiceMode::GeminiLive => {
                let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, true) else {
                    return Err("wingsuit_live_needs_key".into());
                };
                Ok(EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::GeminiLive,
                    api_key,
                    model: DEFAULT_GEMINI_LIVE_MODEL.to_string(),
                    from_saved_key,
                })
            }
            LiveVoiceMode::GeminiDuplex => {
                let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, true) else {
                    return Err("wingsuit_live_needs_key".into());
                };
                Ok(EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::GeminiDuplex,
                    api_key,
                    model: DEFAULT_GEMINI_DUPLEX_MODEL.to_string(),
                    from_saved_key,
                })
            }
            LiveVoiceMode::OpenAiRealtime => {
                let Some((api_key, from_saved_key)) = Self::lookup_openai_key_locked(g, true) else {
                    return Err("wingsuit_live_needs_key".into());
                };
                Ok(EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::OpenAiRealtime,
                    api_key,
                    model: DEFAULT_OPENAI_REALTIME_MODEL.to_string(),
                    from_saved_key,
                })
            }
            LiveVoiceMode::Auto => match spec {
                ProviderSpec::Gemini { .. } => {
                    let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, true) else {
                        return Err("wingsuit_live_needs_key".into());
                    };
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::GeminiLive,
                        api_key,
                        model: DEFAULT_GEMINI_LIVE_MODEL.to_string(),
                        from_saved_key,
                    })
                }
                ProviderSpec::OpenAi { .. } => {
                    let Some((api_key, from_saved_key)) = Self::lookup_openai_key_locked(g, true) else {
                        return Err("wingsuit_live_needs_key".into());
                    };
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::OpenAiRealtime,
                        api_key,
                        model: DEFAULT_OPENAI_REALTIME_MODEL.to_string(),
                        from_saved_key,
                    })
                }
                _ => {
                    // For CLI / Anthropic / OpenRouter brains, only pair with an EXPLICITLY
                    // user-saved Gemini or OpenAI key (never a stray ambient env var), so users
                    // get sub-second Live voice+vision + background CLI delegation seamlessly.
                    if let Some((api_key, from_saved_key)) = Self::lookup_gemini_key_locked(g, false) {
                        return Ok(EffectiveLiveMode::CloudRealtime {
                            provider: LiveProvider::GeminiLive,
                            api_key,
                            model: DEFAULT_GEMINI_LIVE_MODEL.to_string(),
                            from_saved_key,
                        });
                    }
                    if let Some((api_key, from_saved_key)) = Self::lookup_openai_key_locked(g, false) {
                        return Ok(EffectiveLiveMode::CloudRealtime {
                            provider: LiveProvider::OpenAiRealtime,
                            api_key,
                            model: DEFAULT_OPENAI_REALTIME_MODEL.to_string(),
                            from_saved_key,
                        });
                    }
                    Ok(EffectiveLiveMode::HandsFreeLoop)
                }
            },
        }
    }

    fn compute_live_effective_label_locked(g: &Inner, spec: &ProviderSpec) -> String {
        if spec.is_local_only() {
            return "Local only (cloud Live off)".into();
        }
        let cli_suffix = match spec {
            ProviderSpec::LocalCli { cli, .. } => format!(" + {cli}"),
            _ => String::new(),
        };
        if is_fast(&g.provider_spec) {
            return match g.live_voice_mode {
                LiveVoiceMode::Auto => "Automater Fast · Direct Voice".into(),
                LiveVoiceMode::HandsFree => "Automater Fast · Hands-Free".into(),
                _ => match Self::resolve_live_engine_locked(g, spec) {
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::GeminiLive,
                        ..
                    }) => "Gemini Live 1".into(),
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::GeminiDuplex,
                        ..
                    }) => "Gemini Duplex".into(),
                    Ok(EffectiveLiveMode::CloudRealtime {
                        provider: LiveProvider::OpenAiRealtime,
                        ..
                    }) => "GPT Realtime 2.1".into(),
                    _ => match g.live_voice_mode {
                        LiveVoiceMode::GeminiLive => "Gemini Live 1 (add Gemini key)".into(),
                        LiveVoiceMode::GeminiDuplex => "Gemini Duplex (add Gemini key)".into(),
                        LiveVoiceMode::OpenAiRealtime => "GPT Realtime 2.1 (add OpenAI key)".into(),
                        _ => "Automater Fast · Direct Voice".into(),
                    },
                },
            };
        }
        match Self::resolve_live_engine_locked(g, spec) {
            Ok(EffectiveLiveMode::CloudRealtime {
                provider: LiveProvider::GeminiLive,
                ..
            }) => format!("Gemini Live 1{cli_suffix}"),
            Ok(EffectiveLiveMode::CloudRealtime {
                provider: LiveProvider::GeminiDuplex,
                ..
            }) => format!("Gemini Duplex{cli_suffix}"),
            Ok(EffectiveLiveMode::CloudRealtime {
                provider: LiveProvider::OpenAiRealtime,
                ..
            }) => format!("GPT Realtime 2.1{cli_suffix}"),
            Ok(EffectiveLiveMode::HandsFreeLoop) => {
                format!("Hands-Free ({})", spec.display_label())
            }
            _ => match g.live_voice_mode {
                LiveVoiceMode::GeminiLive => "Gemini Live 1 (add Gemini key)".into(),
                LiveVoiceMode::GeminiDuplex => "Gemini Duplex (add Gemini key)".into(),
                LiveVoiceMode::OpenAiRealtime => "GPT Realtime 2.1 (add OpenAI key)".into(),
                _ => format!("Hands-Free ({})", spec.display_label()),
            },
        }
    }

    /// Single host-owned effective-provider & consent resolver for Live Mode.
    ///
    /// Rules:
    /// 1. Requires `disclosure_accepted == true` (`"wingsuit_disclosure_required"`).
    /// 2. Validates capture scope (`PrivateApp` requires live bound external target).
    /// 3. When the selected brain is local-only (`Ollama`, `LM Studio`,
    ///    `OpenAiCompatible`, `Offline Demo`), ALWAYS refuses starting Live with
    ///    `"live_requires_cloud_provider"` — even if a Gemini/OpenAI key is saved!
    /// 4. Honors `live_voice_mode` (`Auto`, `GeminiLive`, `GeminiDuplex`,
    ///    `OpenAiRealtime`, `HandsFree`) cleanly across BYOK, CLI, and Official `automater:fast`.
    pub fn resolve_live_mode(&self) -> Result<(EffectiveLiveMode, CaptureScope), String> {
        let g = lock(&self.inner);
        if !g.disclosure_accepted {
            return Err("wingsuit_disclosure_required".into());
        }
        let scope = self.resolve_capture_scope_locked(&g)?;
        let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
        if spec.is_local_only() {
            return Err("live_requires_cloud_provider".into());
        }
        let mode = Self::resolve_live_engine_locked(&g, &spec)?;
        Ok((mode, scope))
    }

    /// What live voice looks at right now, with the target that sees it if that is one app.
    pub fn view(&self) -> Option<(CaptureScope, Option<Arc<dyn WingsuitTarget>>)> {
        let g = lock(&self.inner);
        let scope = self.resolve_capture_scope_locked(&g).ok()?;
        let app = matches!(scope, CaptureScope::PrivateApp { .. }).then(|| self.target_in(&g));
        Some((scope, app))
    }

    /// Live voice carries out its steps one by one, so what one of them holds down stays down
    /// after it. Whatever ends live voice lets go. An order that runs does that itself.
    fn let_go(&self) {
        if let Ok(mut eng) = self.engine.try_lock() {
            let _ = block_on_safe(eng.let_go(self.local_target.as_ref()));
        }
    }

    /// Ends the order that runs and those that wait for it.
    fn stop_orders(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// `stops`: how often that had happened when the order was given.
    fn stopped_since(&self, stops: u64) -> bool {
        self.stops.load(Ordering::SeqCst) != stops
    }

    /// Ends what Control does, right now. While an order has the engine, only the target can
    /// do that: it stops in the middle of a step and lets go of everything.
    fn stop_control(&self) {
        let _ = match self.engine.try_lock() {
            Ok(mut eng) => {
                eng.safety.stop_and_reset();
                block_on_safe(eng.let_go(self.local_target.as_ref()))
            }
            Err(_) => block_on_safe(self.busy_target().stop_all()),
        };
    }

    pub fn set_live_state(
        &self,
        provider: Option<LiveProvider>,
        phase: LivePhase,
        err: Option<String>,
    ) {
        let mut g = lock(&self.inner);
        if phase == LivePhase::Off {
            g.live.stop();
            g.live_frame_scale = None;
            g.run_stage = None;
        } else {
            if let Some(p) = provider {
                g.live.provider = Some(p);
            }
            g.live.phase = phase;
        }
        if err.is_some() {
            g.live_error = err;
        } else if phase == LivePhase::Connecting {
            g.live_error = None;
        } else if phase == LivePhase::Off
            && g.live_error.as_deref() == Some("wingsuit_live_quota_fallback")
        {
            g.live_error = None;
        }
        drop(g);
        if phase == LivePhase::Off {
            self.let_go();
        }
    }

    pub fn set_live_notice(&self, notice: Option<String>) {
        lock(&self.inner).live_error = notice;
    }

    pub fn record_live_transcript(&self, text: String, from_user: bool) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut g = lock(&self.inner);
        if from_user {
            g.run_stage = Some(format!("Heard: “{trimmed}”"));
        } else {
            g.run_stage = None;
            g.next_task_id += 1;
            let id = format!("ws-live-{}", g.next_task_id);
            let mode = g.mode;
            g.recent_tasks.insert(
                0,
                WingsuitTaskItem {
                    id,
                    utterance: "Live voice".into(),
                    mode,
                    used_instant: false,
                    used_routine: None,
                    step_count: 1,
                    total_ms: 0.0,
                    answer: Some(trimmed.to_string()),
                    awaiting_confirm: None,
                    completed: true,
                    created_at_ms: now_ms(),
                    reversible: false,
                },
            );
            g.recent_tasks.truncate(MAX_RECENT_TASKS);
        }
    }

    pub fn set_live_frame_scale(&self, width: u32, height: u32, scale: f32) {
        if width > 0 && height > 0 {
            lock(&self.inner).live_frame_scale =
                Some(CoordScale::from_frame(width, height, scale, false));
        }
    }

    /// Executes one tool command emitted by Gemini Live / Gemini Duplex / OpenAI Realtime
    /// through `<5 ms` `@"Label"` accessibility grounding + `SafetyGate` + local heuristic
    /// clearance for benign Tier-4 actions (`click`, `type`, `open`, `press`, `drag`).
    pub fn execute_live_command(&self, command_line: &str) -> (bool, String, Option<StepOutcome>) {
        let _at_work = Arc::clone(&self.at_work);
        let done = self.live_step(command_line);
        // Live voice may have ended in the meantime, and then nobody else lets go. So wait for
        // whoever got the engine by now.
        if lock(&self.inner).live.phase == LivePhase::Off {
            let _ = block_on_safe(lock(&self.engine).let_go(self.local_target.as_ref()));
        }
        done
    }

    fn live_step(&self, command_line: &str) -> (bool, String, Option<StepOutcome>) {
        let stops = self.stops.load(Ordering::SeqCst);
        let _turn = match (self.take_turn)() {
            Ok(turn) => turn,
            Err(reason) => return (false, reason, None),
        };
        if self.stopped_since(stops) {
            return (false, "Stopped.".into(), None);
        }
        self.look_in_front(self.current_mode());
        let (mode, frame_scale, manual_takeover, target) = {
            let g = lock(&self.inner);
            if !g.disclosure_accepted {
                return (false, "wingsuit_disclosure_required".into(), None);
            }
            // Without any app, a step can still open one.
            if let Some(err) = self.resolve_capture_scope_locked(&g).err().filter(|err| err != NO_APP_YET) {
                return (false, err, None);
            }
            // Together: nothing that began in Background gets the real mouse after a switch.
            (g.mode, g.live_frame_scale, g.manual_takeover, self.target_in(&g))
        };
        if manual_takeover {
            let _ = self.seat.try_claim(now_ms(), true);
        }
        // Waits for an order that runs, and only then looks at the controls.
        let mut eng = self.engine_for(&target);
        let used_at_target = command_line.contains("@\"");
        let mut names = None;
        let resolved_line = if used_at_target {
            match self.names_from(|| block_on_safe(target.query_semantic_tree())) {
                Ok(tree) => {
                    let mut g = lock(&self.inner);
                    let resolved = match resolve_at_target_command(command_line, &tree, &mut g.live) {
                        Ok(resolved) => resolved,
                        Err(err) => return (false, err, None),
                    };
                    names = Some(tree);
                    resolved
                }
                Err(err) => return (false, err, None),
            }
        } else {
            command_line.to_string()
        };
        let parse_scale = if used_at_target {
            CoordScale::default()
        } else {
            frame_scale.unwrap_or_default()
        };
        let Ok(cmd) = LineParser::parse_line(&resolved_line, parse_scale) else {
            return (false, format!("unrecognized command: {resolved_line}"), None);
        };
        // What a click hits decides whether it may go out, not only the words of the order.
        let clicks = matches!(
            cmd,
            Command::Click { .. }
                | Command::Drag { .. }
                | Command::HoldMouse { .. }
                | Command::PressElement { .. }
                | Command::FocusElement { .. }
                | Command::TypeElement { .. }
        );
        if clicks && names.is_none() {
            names = block_on_safe(target.query_semantic_tree()).ok();
        }
        let mut sctx = SafetyContext {
            mode,
            tree: names,
            ..Default::default()
        };
        if let Err(err) = block_on_safe(eng.prepare(&cmd, mode, target.as_ref(), &mut sctx)) {
            return (false, format!("{err}"), None);
        }
        let mut decision = eng.safety.assess(&cmd, &sctx);
        if decision.requires_decider {
            if let Ok(ans) = block_on_safe(LocalHeuristicDecider.decide(
                DeciderQuestion::ActionRisk,
                command_line,
                Some(&cmd),
            )) {
                decision = eng.safety.second_opinion(&cmd, mode, ans.probability);
            }
        }
        if decision.verdict == SafetyVerdict::Confirm {
            // A typed order would ask now, and it lets go before that.
            let _ = block_on_safe(eng.let_go(target.as_ref()));
        }
        if decision.verdict != SafetyVerdict::Allow {
            let msg = decision.reason.clone();
            let outcome = StepOutcome {
                command: cmd,
                decision,
                result: None,
            };
            return (false, msg, Some(outcome));
        }
        let mut spoken = Vec::new();
        let res = if self.stopped_since(stops) {
            Err(automater_std::err::anyhow!("Stopped."))
        } else {
            block_on_safe(eng.maybe_execute(
                &cmd,
                &decision,
                mode,
                target.as_ref(),
                &mut spoken,
            ))
        };
        match res {
            Ok(Some(ar)) => {
                let ok = ar.ok;
                let msg = ar.message.clone();
                let outcome = StepOutcome {
                    command: cmd,
                    decision,
                    result: Some(ar),
                };
                (ok, msg, Some(outcome))
            }
            Ok(None) => {
                let msg = spoken
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "done".into());
                let outcome = StepOutcome {
                    command: cmd,
                    decision,
                    result: None,
                };
                (true, msg, Some(outcome))
            }
            Err(err) => (false, format!("{err}"), None),
        }
    }

    /// Instant `<5 ms` accessibility tree element finder for Live Mode `wingsuit_find`.
    pub fn find_live_target(&self, query: &str) -> (bool, String) {
        self.look_in_front(self.current_mode());
        let (mode, target) = {
            let g = lock(&self.inner);
            if !g.disclosure_accepted {
                return (false, "wingsuit_disclosure_required".into());
            }
            if let Err(err) = self.resolve_capture_scope_locked(&g) {
                return (false, err);
            }
            (g.mode, self.target_in(&g))
        };
        let tree = self.names_from(|| match self.quiet(mode) {
            Some(background) => self.look(background, &target),
            None => block_on_safe(target.query_semantic_tree()),
        });
        match tree {
            Ok(tree) => {
                let mut g = lock(&self.inner);
                if let Some(found) = g.live.resolve_from_tree(query, &tree) {
                    let ref_txt = found
                        .element_ref
                        .map(|r| format!(" ref #{r}"))
                        .unwrap_or_default();
                    (
                        true,
                        format!(
                            "Found \"{}\" at ({}, {}){ref_txt} via {}",
                            found.label, found.x, found.y, found.resolved_via
                        ),
                    )
                } else {
                    (
                        false,
                        format!("No enabled visible element matching \"{query}\" found on screen."),
                    )
                }
            }
            Err(err) => (false, err),
        }
    }

    /// For a step that names what it wants. Without the permission no name is found at all, so
    /// the person has to hear what to allow, and not that the name is missing.
    fn names_from(
        &self,
        look: impl FnOnce() -> automater_std::err::Result<automater_wingsuit_core::SemanticTree>,
    ) -> Result<automater_wingsuit_core::SemanticTree, String> {
        if !(self.input_allowed)() {
            return Err(MAC_INPUT_NOT_ALLOWED.into());
        }
        look().map_err(|err| format!("accessibility tree unavailable: {err}"))
    }

    pub fn add_app_note(&self, app_name: &str, text: &str) -> Result<(), String> {
        lock(&self.engine).app_notes.add(app_name, text)
    }

    #[allow(dead_code)]
    pub fn save_routine(&self, name: &str, target_app: &str, steps: Vec<RoutineStep>) -> Result<(), String> {
        let routines = {
            let mut eng = lock(&self.engine);
            eng.routines.retain(|r| !r.name.eq_ignore_ascii_case(name));
            eng.routines.push(Routine {
                name: name.trim().to_string(),
                target_app: target_app.trim().to_string(),
                steps,
            });
            eng.routines.clone()
        };
        let mut g = lock(&self.inner);
        g.routines = routines;
        self.save_locked(&g)
    }

    #[allow(dead_code)]
    pub fn upsert_boss_dot(&self, dot: AgentSessionDot) {
        let (dots, attention) = {
            let mut eng = lock(&self.engine);
            eng.watchtower.upsert_dot(dot);
            (eng.watchtower.list(None), eng.watchtower.attention_count())
        };
        let mut g = lock(&self.inner);
        g.boss_dots = dots;
        g.attention_agents = attention;
    }

    #[allow(dead_code)]
    pub fn evaluate_boss_dot(&self, session_id: &str) -> BossActionPolicy {
        lock(&self.engine)
            .watchtower
            .evaluate_waiting_prompt(session_id)
    }

    pub fn on_escape(&self, injected: bool) -> Option<EscapeAction> {
        let action = {
            let mut g = lock(&self.inner);
            let act = g.kill_switch.on_escape(now_ms(), injected);
            if act == Some(EscapeAction::PanicKillAll) {
                self.stop_orders();
                g.live.stop();
                g.pending_confirm = None;
                g.run_stage = None;
            }
            act
        };
        if action == Some(EscapeAction::PanicKillAll) {
            self.stop_control();
        }
        action
    }

    pub fn panic_stop(&self) {
        self.stop_orders();
        {
            let mut g = lock(&self.inner);
            g.live.stop();
            g.pending_confirm = None;
            g.run_stage = None;
        }
        self.stop_control();
    }

    /// Answers what a chat's hook waits with, by button or in words.
    /// `ask_id` names the question the person had in front of them; another
    /// one is never answered in its place. `None`: nothing waits here, and
    /// the caller goes the way without a hook.
    pub fn answer_ask(&self, session_id: &str, ask_id: Option<&str>, reply: &str) -> Option<WingsuitTaskItem> {
        let started = Instant::now();
        let (taken, said, title) = self.hand_over(session_id, ask_id, |ask| Answer::from_reply(ask, reply))?;
        let mut g = lock(&self.inner);
        g.next_task_id += 1;
        let item = WingsuitTaskItem {
            id: format!("ws-{}", g.next_task_id),
            utterance: format!("Reply to {title}: {}", compact_summary(reply, 64)),
            mode: g.mode,
            used_instant: true,
            used_routine: None,
            step_count: usize::from(taken),
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            answer: Some(said),
            awaiting_confirm: None,
            completed: taken,
            created_at_ms: now_ms(),
            reversible: false,
        };
        if taken {
            g.recent_tasks.insert(0, item.clone());
            g.recent_tasks.truncate(MAX_RECENT_TASKS);
        }
        Some(item)
    }

    /// The same for what was picked in the question card.
    pub fn answer_ask_questions(
        &self,
        session_id: &str,
        ask_id: Option<&str>,
        answers: &[crate::qa_deliver::QaQuestionAnswer],
    ) -> Option<crate::qa_deliver::QaAnswerDeliveryResult> {
        let (delivered, message, _) = self.hand_over(session_id, ask_id, |ask| Answer::from_choices(ask, answers))?;
        let answered_count = if delivered { answers.len() } else { 0 };
        Some(crate::qa_deliver::QaAnswerDeliveryResult { delivered, method: "hook".into(), message, answered_count })
    }

    /// Whether the AI goes by the answer, what the person reads about it, and
    /// the chat's title. Waits until the AI says so, so nothing is locked.
    fn hand_over(
        &self,
        session_id: &str,
        ask_id: Option<&str>,
        read: impl FnOnce(&Ask) -> Result<Answer, String>,
    ) -> Option<(bool, String, String)> {
        let asks: Vec<Ask> = self.answers.waiting().into_iter().filter(|ask| ask.session_id == session_id).collect();
        if asks.is_empty() && ask_id.is_none() {
            return None;
        }
        let ai = crate::qa_deliver::provider_display_name(session_id.split(':').next().unwrap_or_default());
        let dots = lay_over(lock(&self.inner).boss_dots.clone(), &asks);
        let title = dots.into_iter().find(|dot| dot.session_id == session_id).map_or_else(|| ai.clone(), |dot| dot.title);
        let Some(ask) = asks.iter().find(|ask| ask_id == Some(ask.ask_id.as_str())) else {
            let knew_one = ask_id.is_some_and(|ask_id| !ask_id.is_empty());
            let said = if knew_one { "is not waiting for this any more." } else { "asks something else now. Read it first." };
            return Some((false, format!("{ai} {said}"), title));
        };
        if self.hand.may_have_pressed(Instant::now()) {
            return Some((false, "Mini’s own Control was at work just now, so this did not count. Press it again.".into(), title));
        }
        let answer = match read(ask) {
            Ok(answer) => answer,
            Err(missing) => return Some((false, missing, title)),
        };
        let outcome = self.answers.answer(&ask.ask_id, answer.clone());
        let said = said(ask, &answer, outcome);
        if outcome == Outcome::Taken {
            self.settle(ask, &said, &title);
        }
        Some((outcome == Outcome::Taken, said, title))
    }

    /// Notes an answer that counted, without what was asked.
    fn settle(&self, ask: &Ask, said: &str, title: &str) {
        let mut g = lock(&self.inner);
        let g = &mut *g;
        // The chat files say "waiting" until the next look. A command is not
        // in them, and a helper's question is not what the chat waits with.
        if ask.kind != AskKind::Command && !ask.helper {
            let waiting = |dot: &&mut AgentSessionDot| dot.session_id == ask.session_id && dot.state.needs_attention();
            if let Some(dot) = g.boss_dots.iter_mut().find(waiting) {
                g.recently_answered_qa.insert(dot.session_id.clone(), (Instant::now(), dot.updated_at_ms, said.to_string()));
                dot.state = AgentDotState::Working;
                dot.prompt = Some(said.to_string());
                dot.prompt_kind = None;
                dot.questions = None;
            }
        }
        Self::push_receipt_locked(g, said.to_string(), Some(title.to_string()), false, "fleet", None, false);
    }

    /// Direct Watchtower 1-line triage reply/approval to a specific AI session
    /// (zero screenshot capture). Runs opt-in BYOK Jev Seat 2 fail-closed veto
    /// BEFORE dispatching when `jev_enabled && has_jev_key && !local_only`.
    pub fn triage_reply(
        &self,
        session_id: &str,
        reply: &str,
        jev_enabled: bool,
    ) -> Result<WingsuitTaskItem, String> {
        let target = build_local_target(TargetKind::AiFleet, Arc::clone(&self.seat), &self.hand);
        self.triage_reply_on(target.as_ref(), session_id, reply, jev_enabled)
    }

    fn triage_reply_on(
        &self,
        target: &dyn WingsuitTarget,
        session_id: &str,
        reply: &str,
        jev_enabled: bool,
    ) -> Result<WingsuitTaskItem, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let sid = session_id.trim();
        let text = reply.trim();
        if sid.is_empty() {
            return Err("wingsuit_session_not_found".into());
        }
        if text.is_empty() {
            return Err("wingsuit_empty_reply".into());
        }
        let started = Instant::now();
        let (dot, mode, local_only, jev_key) = {
            let g = lock(&self.inner);
            if !g.disclosure_accepted {
                return Err("wingsuit_disclosure_required".into());
            }
            let Some(dot) = g.boss_dots.iter().find(|d| d.session_id == sid).cloned() else {
                return Err("wingsuit_session_not_found".into());
            };
            let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
            (
                dot,
                g.mode,
                spec.is_local_only(),
                Self::resolve_jev_key_locked(&g),
            )
        };

        // No way into another AI from here: open its app where that works, and say so.
        // Nothing was sent, so it keeps waiting in the Monitor and leaves no receipt.
        if !target.capabilities().boss_ai_fleet {
            let app = crate::qa_deliver::provider_display_name(&dot.provider);
            let answer = if crate::qa_deliver::bring_to_front(&dot.provider, &dot.title) {
                format!("{app} is open. Answer it there.")
            } else {
                format!("Mini can't answer {app} for you yet. Open {app} and answer there.")
            };
            let mut g = lock(&self.inner);
            g.next_task_id += 1;
            return Ok(WingsuitTaskItem {
                id: format!("ws-{}", g.next_task_id),
                utterance: format!("Reply to {}: {}", dot.title, compact_summary(text, 64)),
                mode,
                used_instant: true,
                used_routine: None,
                step_count: 0,
                total_ms: started.elapsed().as_secs_f64() * 1000.0,
                answer: Some(answer),
                awaiting_confirm: None,
                completed: false,
                created_at_ms: now_ms(),
                reversible: false,
            });
        }

        let cmd = Command::Boss(BossVerb::SendAgent {
            session_id: dot.session_id.clone(),
            prompt: text.to_string(),
        });
        let effective_mode = if mode == ExecutionMode::DryRun {
            ExecutionMode::DryRun
        } else {
            ExecutionMode::Background
        };

        let safety_decision = {
            let mut eng = lock(&self.engine);
            eng.safety.assess(
                &cmd,
                &SafetyContext {
                    mode: effective_mode,
                    ..Default::default()
                },
            )
        };
        if safety_decision.verdict == SafetyVerdict::Deny {
            return Err("wingsuit_triage_blocked".into());
        }

        // Seat 2 (Control-Mode Veto — FAIL-CLOSED) before dispatching fleet reply.
        let mut jev_latency_ms: Option<u64> = None;
        let mut jev_decision: Option<JevDecision> = None;
        if jev_enabled && !local_only {
            if let Some(key) = jev_key.as_deref() {
                let target_ctx = format!(
                    "Session: {} ({})\nPrompt: {}",
                    dot.title,
                    dot.provider,
                    dot.prompt.as_deref().unwrap_or("(none)")
                );
                match self.jev.veto_control_action(
                    key,
                    text,
                    &format!("Send triage reply to Watchtower session {}", dot.title),
                    &target_ctx,
                ) {
                    VetoOutcome::Ask {
                        reason,
                        latency_ms,
                        decision,
                        ..
                    } => {
                        let mut g = lock(&self.inner);
                        g.jev_last_decision = Some(decision);
                        g.pending_confirm = Some(PendingConfirm::TriageReply {
                            session_id: dot.session_id.clone(),
                            title: dot.title.clone(),
                            reply: text.to_string(),
                            reason: reason.clone(),
                        });
                        g.next_task_id += 1;
                        let item = WingsuitTaskItem {
                            id: format!("ws-{}", g.next_task_id),
                            utterance: format!("Reply to {}: {}", dot.title, compact_summary(text, 64)),
                            mode,
                            used_instant: true,
                            used_routine: None,
                            step_count: 0,
                            total_ms: started.elapsed().as_secs_f64() * 1000.0,
                            answer: Some(reason.clone()),
                            awaiting_confirm: Some(reason),
                            completed: false,
                            created_at_ms: now_ms(),
                            reversible: false,
                        };
                        g.recent_tasks.insert(0, item.clone());
                        g.recent_tasks.truncate(MAX_RECENT_TASKS);
                        Self::push_receipt_locked(
                            &mut g,
                            format!("Held reply to {} for confirmation", dot.title),
                            Some(dot.title.clone()),
                            false,
                            "fleet",
                            Some(latency_ms),
                            true,
                        );
                        return Ok(item);
                    }
                    VetoOutcome::Allow {
                        latency_ms,
                        decision,
                        ..
                    } => {
                        jev_latency_ms = Some(latency_ms);
                        jev_decision = Some(decision);
                    }
                }
            }
        }

        if safety_decision.verdict == SafetyVerdict::Confirm && !safety_decision.requires_decider {
            let mut g = lock(&self.inner);
            if let Some(dec) = jev_decision {
                g.jev_last_decision = Some(dec);
            }
            let reason = safety_decision.reason;
            g.pending_confirm = Some(PendingConfirm::TriageReply {
                session_id: dot.session_id.clone(),
                title: dot.title.clone(),
                reply: text.to_string(),
                reason: reason.clone(),
            });
            g.next_task_id += 1;
            let item = WingsuitTaskItem {
                id: format!("ws-{}", g.next_task_id),
                utterance: format!("Reply to {}: {}", dot.title, compact_summary(text, 64)),
                mode,
                used_instant: true,
                used_routine: None,
                step_count: 0,
                total_ms: started.elapsed().as_secs_f64() * 1000.0,
                answer: Some(reason.clone()),
                awaiting_confirm: Some(reason),
                completed: false,
                created_at_ms: now_ms(),
                reversible: false,
            };
            g.recent_tasks.insert(0, item.clone());
            g.recent_tasks.truncate(MAX_RECENT_TASKS);
            Self::push_receipt_locked(
                &mut g,
                format!("Confirm reply to {}", dot.title),
                Some(dot.title.clone()),
                false,
                "fleet",
                jev_latency_ms,
                false,
            );
            return Ok(item);
        }

        let _turn = (self.take_turn)()?;
        self.dispatch_triage_reply_unchecked(
            stops,
            dot,
            text,
            mode,
            effective_mode,
            started,
            jev_latency_ms,
            jev_decision,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_triage_reply_unchecked(
        &self,
        stops: u64,
        mut dot: AgentSessionDot,
        text: &str,
        display_mode: ExecutionMode,
        effective_mode: ExecutionMode,
        started: Instant,
        jev_latency_ms: Option<u64>,
        jev_decision: Option<JevDecision>,
    ) -> Result<WingsuitTaskItem, String> {
        let cmd = Command::Boss(BossVerb::SendAgent {
            session_id: dot.session_id.clone(),
            prompt: text.to_string(),
        });
        let target = build_local_target(TargetKind::AiFleet, Arc::clone(&self.seat), &self.hand);
        let (dots, attention) = {
            let mut eng = lock(&self.engine);
            if self.stopped_since(stops) {
                return Err("wingsuit_stopped".into());
            }
            let res = block_on_safe(target.execute(
                automater_wingsuit_core::VerifiedCommand {
                    command: cmd,
                    mode: effective_mode,
                    observation_id: None,
                    ax_only: false,
                },
            ))
            .map_err(|_| "wingsuit_triage_failed".to_string())?;
            if !res.ok {
                return Err("wingsuit_triage_failed".into());
            }
            if dot.state.needs_attention() {
                dot.state = AgentDotState::Working;
                dot.updated_at_ms = now_ms();
                eng.watchtower.upsert_dot(dot.clone());
            }
            (eng.watchtower.list(None), eng.watchtower.attention_count())
        };

        let answer = format!("Replied to {}: {}", dot.title, compact_summary(text, 80));
        let mut g = lock(&self.inner);
        g.boss_dots = dots;
        g.attention_agents = attention;
        if let Some(dec) = jev_decision {
            g.jev_last_decision = Some(dec);
        }
        g.next_task_id += 1;
        let item = WingsuitTaskItem {
            id: format!("ws-{}", g.next_task_id),
            utterance: format!("Reply to {}: {}", dot.title, compact_summary(text, 64)),
            mode: display_mode,
            used_instant: true,
            used_routine: None,
            step_count: 1,
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            answer: Some(answer.clone()),
            awaiting_confirm: None,
            completed: true,
            created_at_ms: now_ms(),
            reversible: false,
        };
        g.recent_tasks.insert(0, item.clone());
        g.recent_tasks.truncate(MAX_RECENT_TASKS);
        Self::push_receipt_locked(
            &mut g,
            answer,
            Some(dot.title),
            false,
            "fleet",
            jev_latency_ms,
            false,
        );
        Ok(item)
    }

    /// Delivers structured Q&A answers to a live Claude/Codex/Gemini session using
    /// safety-fenced native UIA (`qa_deliver`). Only transitions the dot to `Working`
    /// when delivery is verified — never fakes success on a no-op!
    pub fn answer_questions(
        &self,
        session_id: &str,
        answers: &[crate::qa_deliver::QaQuestionAnswer],
    ) -> Result<crate::qa_deliver::QaAnswerDeliveryResult, String> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err("wingsuit_session_not_found".into());
        }
        if answers.is_empty() {
            return Err("wingsuit_empty_reply".into());
        }
        let mut dot = {
            let g = lock(&self.inner);
            let Some(dot) = g.boss_dots.iter().find(|d| d.session_id == sid).cloned() else {
                return Err("wingsuit_session_not_found".into());
            };
            dot
        };

        let result = crate::qa_deliver::deliver_qa_answers(&dot.provider, &dot.title, answers);
        if result.delivered {
            let prev_updated_at_ms = dot.updated_at_ms;
            let (dots, attention) = {
                let mut eng = lock(&self.engine);
                if dot.state.needs_attention() {
                    dot.state = AgentDotState::Working;
                    dot.prompt_kind = None;
                    dot.questions = None;
                    dot.prompt = Some(result.message.clone());
                    dot.updated_at_ms = now_ms();
                    eng.watchtower.upsert_dot(dot.clone());
                }
                (eng.watchtower.list(None), eng.watchtower.attention_count())
            };
            let mut g = lock(&self.inner);
            g.recently_answered_qa.insert(
                sid.to_string(),
                (Instant::now(), prev_updated_at_ms, result.message.clone()),
            );
            g.boss_dots = dots;
            g.attention_agents = attention;
            Self::push_receipt_locked(
                &mut g,
                result.message.clone(),
                Some(dot.title),
                false,
                "fleet",
                None,
                false,
            );
        }
        Ok(result)
    }

    /// Multi-step streaming execution: never holds UI lock during CLI/API I/O,
    /// fires `on_stage` immediately, and streams each executed step to `on_step`
    /// so the transparent overlay HUD glides in real time mid-flight.
    pub fn run_utterance_with_stream(
        &self,
        utterance: &str,
        on_stage: impl Fn(),
        on_step: impl Fn(&StepOutcome, ExecutionMode) + Send + Sync,
    ) -> Result<(WingsuitTaskItem, TaskReport), String> {
        let jev_enabled = lock(&self.inner).jev_enabled;
        self.run_utterance_with_context(utterance, None, jev_enabled, false, on_stage, on_step)
    }

    /// Context-aware streaming execution with `<1 ms` deterministic local fast-path,
    /// opt-in BYOK Jev Seat 1 router, fail-closed Seat 2 Control veto, and 3-item receipts.
    #[allow(clippy::too_many_arguments)]
    pub fn run_utterance_with_context(
        &self,
        utterance: &str,
        active_app: Option<&str>,
        jev_enabled: bool,
        skip_veto: bool,
        on_stage: impl Fn(),
        on_step: impl Fn(&StepOutcome, ExecutionMode) + Send + Sync,
    ) -> Result<(WingsuitTaskItem, TaskReport), String> {
        // Stop covers the wait for Core as well as the actual command.
        let stops = self.stops.load(Ordering::SeqCst);
        let _at_work = Arc::clone(&self.at_work);
        // Local stop must work even when the command being stopped owns Core.
        let turn = if matches!(match_local_fast_path(utterance, active_app, &[]), Some(LocalFastAction::PanicStop)) {
            None
        } else {
            (self.take_turn)()?
        };
        self.run_in_turn(stops, turn, utterance, active_app, jev_enabled, skip_veto, on_stage, on_step)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_in_turn(
        &self,
        stops: u64,
        turn: Option<Lease>,
        utterance: &str,
        active_app: Option<&str>,
        jev_enabled: bool,
        skip_veto: bool,
        on_stage: impl Fn(),
        on_step: impl Fn(&StepOutcome, ExecutionMode) + Send + Sync,
    ) -> Result<(WingsuitTaskItem, TaskReport), String> {
        if self.stopped_since(stops) {
            return Err("wingsuit_stopped".into());
        }
        let share = self.shares_orders();
        let outcome = self.execute_turn(stops, utterance, active_app, jev_enabled, skip_veto, on_stage, on_step)?;
        if let Some(grant) = turn.filter(|_| {
            share && !self.stopped_since(stops) && self.shares_orders()
                && outcome.0.completed && outcome.0.awaiting_confirm.is_none()
        }) {
            let mode = automater_json::to_value(outcome.0.mode).unwrap_or_default();
            let item = &outcome.0;
            let _ = grant.finish(&item.utterance, item.answer.as_deref().unwrap_or(""),
                mode.as_str().unwrap_or("guide"), item.step_count, item.total_ms, item.used_instant);
        }
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_turn(
        &self,
        stops: u64,
        utterance: &str,
        active_app: Option<&str>,
        jev_enabled: bool,
        skip_veto: bool,
        on_stage: impl Fn(),
        on_step: impl Fn(&StepOutcome, ExecutionMode) + Send + Sync,
    ) -> Result<(WingsuitTaskItem, TaskReport), String> {
        let trimmed = utterance.trim();
        if trimmed.is_empty() {
            return Err("wingsuit_empty_utterance".into());
        }
        let started = Instant::now();

        self.look_in_front(self.current_mode());
        let (mode, scope, target, app_name, provider_spec, explicit_key, jev_key, boss_dots) = {
            let g = lock(&self.inner);
            if !g.disclosure_accepted {
                return Err("wingsuit_disclosure_required".into());
            }
            let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
            let key = Self::resolve_api_key_locked(&g, &spec);
            (
                // Together: no order from Background gets the real mouse after a switch to Drive.
                g.mode,
                self.resolve_capture_scope_locked(&g),
                self.target_in(&g),
                g.app().map(|app| app.app_name),
                g.provider_spec.clone(),
                key,
                Self::resolve_jev_key_locked(&g),
                g.boss_dots.clone(),
            )
        };
        let target_app_hint = app_name
            .clone()
            .or_else(|| active_app.map(ToOwned::to_owned));

        // 1. `<1 ms` deterministic local fast-path (zero screenshot, zero LLM).
        // A cloud voice gets its answer back: it hears who waits, not with what.
        let asks = self.answers.waiting();
        let mut waiting = lay_over(boss_dots.clone(), &asks);
        for dot in waiting.iter_mut().filter(|dot| asks.iter().any(|ask| ask.session_id == dot.session_id)) {
            dot.prompt = None;
        }
        if let Some(fast) = match_local_fast_path(trimmed, active_app, &waiting) {
            match fast {
                LocalFastAction::FleetStatus { summary } => {
                    let report = TaskReport {
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps: Vec::new(),
                        awaiting_confirmation: None,
                        spoken_replies: vec![summary.clone()],
                        clocks: SixClocks::default(),
                        completed: true,
                    };
                    let mut g = lock(&self.inner);
                    g.run_stage = None;
                    g.next_task_id += 1;
                    let item = WingsuitTaskItem {
                        id: format!("ws-{}", g.next_task_id),
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        step_count: 1,
                        total_ms: started.elapsed().as_secs_f64() * 1000.0,
                        answer: Some(summary.clone()),
                        awaiting_confirm: None,
                        completed: true,
                        created_at_ms: now_ms(),
                        reversible: false,
                    };
                    g.recent_tasks.insert(0, item.clone());
                    g.recent_tasks.truncate(MAX_RECENT_TASKS);
                    Self::push_receipt_locked(
                        &mut g,
                        summary,
                        Some("Watchtower".into()),
                        false,
                        "local-fast",
                        None,
                        false,
                    );
                    return Ok((item, report));
                }
                LocalFastAction::Undo => {
                    let undone = self.undo_in_turn(stops)?;
                    if !undone && self.stopped_since(stops) {
                        return Err("wingsuit_stopped".into());
                    }
                    let answer = if undone {
                        "Undid last Wingsuit action.".to_string()
                    } else {
                        "Nothing to undo.".to_string()
                    };
                    let report = TaskReport {
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps: Vec::new(),
                        awaiting_confirmation: None,
                        spoken_replies: vec![answer.clone()],
                        clocks: SixClocks::default(),
                        completed: true,
                    };
                    let mut g = lock(&self.inner);
                    g.run_stage = None;
                    g.next_task_id += 1;
                    let item = WingsuitTaskItem {
                        id: format!("ws-{}", g.next_task_id),
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        step_count: 1,
                        total_ms: started.elapsed().as_secs_f64() * 1000.0,
                        answer: Some(answer.clone()),
                        awaiting_confirm: None,
                        completed: true,
                        created_at_ms: now_ms(),
                        reversible: false,
                    };
                    g.recent_tasks.insert(0, item.clone());
                    g.recent_tasks.truncate(MAX_RECENT_TASKS);
                    Self::push_receipt_locked(
                        &mut g,
                        answer,
                        target_app_hint,
                        false,
                        "local-fast",
                        None,
                        false,
                    );
                    return Ok((item, report));
                }
                LocalFastAction::PanicStop => {
                    self.panic_stop();
                    let answer = "Stopped Wingsuit.".to_string();
                    let report = TaskReport {
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps: Vec::new(),
                        awaiting_confirmation: None,
                        spoken_replies: vec![answer.clone()],
                        clocks: SixClocks::default(),
                        completed: true,
                    };
                    let mut g = lock(&self.inner);
                    g.next_task_id += 1;
                    let item = WingsuitTaskItem {
                        id: format!("ws-{}", g.next_task_id),
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        step_count: 1,
                        total_ms: started.elapsed().as_secs_f64() * 1000.0,
                        answer: Some(answer.clone()),
                        awaiting_confirm: None,
                        completed: true,
                        created_at_ms: now_ms(),
                        reversible: false,
                    };
                    g.recent_tasks.insert(0, item.clone());
                    g.recent_tasks.truncate(MAX_RECENT_TASKS);
                    Self::push_receipt_locked(
                        &mut g,
                        answer,
                        target_app_hint,
                        false,
                        "local-fast",
                        None,
                        false,
                    );
                    return Ok((item, report));
                }
                LocalFastAction::Scroll { dy, label } if mode == ExecutionMode::Drive => {
                    // Validate capture scope (PrivateApp must remain live & bound).
                    scope?;
                    let (x, y) = target.pointer_position().ok().flatten().unwrap_or((640, 360));
                    let cmd = Command::Scroll { x, y, dx: 0, dy };
                    let (outcome, undo_before, undo_depth) = {
                        let mut eng = self.engine_for(&target);
                        if self.stopped_since(stops) {
                            return Err("wingsuit_stopped".into());
                        }
                        let undo_before = eng.undo.len();
                        let owner = block_on_safe(target.control_owner());
                        let decision = eng.safety.assess(
                            &cmd,
                            &SafetyContext {
                                mode,
                                control_owner: owner,
                                ..Default::default()
                            },
                        );
                        let mut spoken = Vec::new();
                        let res = block_on_safe(eng.maybe_execute(
                            &cmd,
                            &decision,
                            mode,
                            target.as_ref(),
                            &mut spoken,
                        ))
                        .map_err(|err| step_error(&err, "wingsuit_run_failed"))?;
                        let undo_depth = eng.undo.len();
                        (StepOutcome { command: cmd, decision, result: res }, undo_before, undo_depth)
                    };
                    on_step(&outcome, mode);
                    let reversible = undo_depth > undo_before;
                    let completed = outcome.result.as_ref().is_some_and(|r| r.ok);
                    let report = TaskReport {
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        steps: vec![outcome],
                        awaiting_confirmation: None,
                        spoken_replies: vec![label.to_string()],
                        clocks: SixClocks {
                            dispatch_ms: started.elapsed().as_secs_f64() * 1000.0,
                            ..Default::default()
                        },
                        completed,
                    };
                    let mut g = lock(&self.inner);
                    g.run_stage = None;
                    g.undo_depth = undo_depth;
                    g.next_task_id += 1;
                    let item = WingsuitTaskItem {
                        id: format!("ws-{}", g.next_task_id),
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: true,
                        used_routine: None,
                        step_count: 1,
                        total_ms: started.elapsed().as_secs_f64() * 1000.0,
                        answer: Some(label.to_string()),
                        awaiting_confirm: None,
                        completed,
                        created_at_ms: now_ms(),
                        reversible,
                    };
                    g.recent_tasks.insert(0, item.clone());
                    g.recent_tasks.truncate(MAX_RECENT_TASKS);
                    Self::push_receipt_locked(
                        &mut g,
                        label.to_string(),
                        target_app_hint,
                        reversible,
                        "local-fast",
                        None,
                        false,
                    );
                    return Ok((item, report));
                }
                LocalFastAction::Scroll { .. } => {
                    // Outside Drive mode, fall through so DryRun/Guide/Background safety applies.
                }
            }
        }

        // Validate capture scope for all non-fast-path commands.
        let scope = match scope {
            // Without any app, there is nothing to see, but an order can still open one.
            Err(code) if code == NO_APP_YET => {
                CaptureScope::PrivateApp { pid: 0, start_time_ns: 0, app_name: String::new() }
            }
            scope => scope?,
        };
        let spec = ProviderSpec::parse(&provider_spec).unwrap_or(ProviderSpec::Demo);
        lock(&self.inner).run_stage = Some(format!("Looking at your screen & asking {}…", spec.display_label()));
        let quiet = self.quiet(mode);
        on_stage();

        let jev_active = jev_enabled && !spec.is_local_only() && jev_key.is_some();
        let mut jev_latency_ms: Option<u64> = None;
        let mut jev_routed_instant = false;

        // 2. Opt-in BYOK Jev Seat 1 Router — ONLY called pre-capture when the utterance
        //    plausibly asks about AI sessions/Watchtower so ordinary screen commands skip
        //    the 300–1,200 ms serial HTTPS hop completely.
        if jev_active && utterance_mentions_ai_fleet(trimmed) {
            if let Some(key) = jev_key.as_deref() {
                let mode_label = format!("{mode:?}").to_ascii_lowercase();
                let fleet_brief = format_fleet_status_summary(&boss_dots);
                if let Ok(route_out) = self.jev.classify_route(
                    key,
                    trimmed,
                    &mode_label,
                    target_app_hint.as_deref(),
                    &fleet_brief,
                ) {
                    jev_latency_ms = Some(route_out.latency_ms);
                    lock(&self.inner).jev_last_decision = Some(route_out.decision.clone());
                    if route_out.route == RouteChoice::WatchtowerFleet {
                        // Answer directly from Watchtower fleet without screenshot capture!
                        let report = TaskReport {
                            utterance: trimmed.to_string(),
                            mode,
                            used_instant: true,
                            used_routine: None,
                            steps: Vec::new(),
                            awaiting_confirmation: None,
                            spoken_replies: vec![fleet_brief.clone()],
                            clocks: SixClocks::default(),
                            completed: true,
                        };
                        let mut g = lock(&self.inner);
                        g.run_stage = None;
                        g.next_task_id += 1;
                        let item = WingsuitTaskItem {
                            id: format!("ws-{}", g.next_task_id),
                            utterance: trimmed.to_string(),
                            mode,
                            used_instant: true,
                            used_routine: None,
                            step_count: 1,
                            total_ms: started.elapsed().as_secs_f64() * 1000.0,
                            answer: Some(fleet_brief.clone()),
                            awaiting_confirm: None,
                            completed: true,
                            created_at_ms: now_ms(),
                            reversible: false,
                        };
                        g.recent_tasks.insert(0, item.clone());
                        g.recent_tasks.truncate(MAX_RECENT_TASKS);
                        Self::push_receipt_locked(
                            &mut g,
                            fleet_brief,
                            Some("Watchtower".into()),
                            false,
                            "jev-router",
                            Some(route_out.latency_ms),
                            false,
                        );
                        return Ok((item, report));
                    }
                    jev_routed_instant = route_out.route == RouteChoice::InstantOs;
                }
            }
        }

        // 3. Opt-in BYOK Jev Seat 2 Pre-Planner Veto (FAIL-CLOSED) — only runs before
        //    screen capture when the Drive utterance looks destructive/external/sensitive.
        //    Benign commands ("what's on my screen", "open Settings") pay 0 ms pre-capture
        //    latency while action-level `JevControlDecider` still catches any risky command
        //    the planner might propose before execution!
        if jev_active
            && mode == ExecutionMode::Drive
            && !skip_veto
            && utterance_looks_sensitive_or_destructive(trimmed)
        {
            if let Some(key) = jev_key.as_deref() {
                let target_ctx = target_app_hint
                    .as_deref()
                    .unwrap_or("Active desktop screen");
                match self.jev.veto_control_action(
                    key,
                    trimmed,
                    "Execute autonomous Drive mode desktop actions",
                    target_ctx,
                ) {
                    VetoOutcome::Ask {
                        reason,
                        latency_ms,
                        decision,
                        ..
                    } => {
                        let total_jev = jev_latency_ms.unwrap_or(0).saturating_add(latency_ms);
                        let report = TaskReport {
                            utterance: trimmed.to_string(),
                            mode,
                            used_instant: false,
                            used_routine: None,
                            steps: Vec::new(),
                            awaiting_confirmation: None,
                            spoken_replies: vec![reason.clone()],
                            clocks: SixClocks::default(),
                            completed: false,
                        };
                        let mut g = lock(&self.inner);
                        // With the lock: a stop takes the open question away, and none may follow it.
                        if self.stopped_since(stops) {
                            return Err("wingsuit_stopped".into());
                        }
                        g.run_stage = None;
                        g.jev_last_decision = Some(decision);
                        g.pending_confirm = Some(PendingConfirm::DriveUtterance {
                            utterance: trimmed.to_string(),
                            reason: reason.clone(),
                        });
                        g.asked_at = Some((target, g.app()));
                        g.next_task_id += 1;
                        let item = WingsuitTaskItem {
                            id: format!("ws-{}", g.next_task_id),
                            utterance: trimmed.to_string(),
                            mode,
                            used_instant: false,
                            used_routine: None,
                            step_count: 0,
                            total_ms: started.elapsed().as_secs_f64() * 1000.0,
                            answer: Some(reason.clone()),
                            awaiting_confirm: Some(reason.clone()),
                            completed: false,
                            created_at_ms: now_ms(),
                            reversible: false,
                        };
                        g.recent_tasks.insert(0, item.clone());
                        g.recent_tasks.truncate(MAX_RECENT_TASKS);
                        Self::push_receipt_locked(
                            &mut g,
                            reason,
                            target_app_hint,
                            false,
                            "planner",
                            Some(total_jev),
                            true,
                        );
                        return Ok((item, report));
                    }
                    VetoOutcome::Allow {
                        latency_ms,
                        decision,
                        ..
                    } => {
                        jev_latency_ms = Some(jev_latency_ms.unwrap_or(0).saturating_add(latency_ms));
                        lock(&self.inner).jev_last_decision = Some(decision);
                    }
                }
            }
        }

        let platform = if cfg!(windows) {
            HostPlatform::Windows
        } else if cfg!(target_os = "macos") {
            HostPlatform::Macos
        } else {
            HostPlatform::Linux
        };
        let ctx = InstantContext {
            platform,
            // The keys that this makes of "new tab" need Drive there. A button does it as well.
            frontmost_app: app_name.filter(|_| quiet.is_none()),
            // Somebody kept Control to one app in an older look.
            private_mode: matches!(scope, CaptureScope::PrivateApp { .. }) && mode != ExecutionMode::Background,
            ..Default::default()
        };

        let built = match &spec {
            #[cfg(feature = "hosted-optin")]
            ProviderSpec::AutomaterFast => Ok(Box::new(crate::hosted::FastPlanner(Arc::clone(&self.hosted)))
                as Box<dyn automater_wingsuit_core::PlannerBackend>),
            _ => build_planner_with_key(&spec, explicit_key),
        };
        let planner = match built {
            Ok(p) => p,
            Err(_) => {
                lock(&self.inner).run_stage = None;
                return Err("wingsuit_invalid_provider".into());
            }
        };

        let jev_decider_opt = if jev_active && mode == ExecutionMode::Drive && !skip_veto {
            jev_key.as_ref().map(|k| JevControlDecider {
                jev: Arc::clone(&self.jev),
                api_key: k.clone(),
                context: target_app_hint
                    .clone()
                    .unwrap_or_else(|| "Active desktop screen".into()),
            })
        } else {
            None
        };
        let decider: &dyn DeciderBackend = match jev_decider_opt.as_ref() {
            Some(d) => d,
            None => &LocalHeuristicDecider,
        };

        let hint = match (quiet, &scope) {
            (Some(_), _) => Some(background::HINT),
            (None, CaptureScope::PrivateApp { .. }) => Some(APP_HINT),
            _ => None,
        };

        let cancel = Arc::clone(&self.cancel_flag);
        let (report_res, question, undo_before, undo_depth) = 'turn: {
            let mut eng = lock(&self.engine);
            // The order before this one may have ended at a step that failed.
            self.cancel_flag.store(false, Ordering::SeqCst);
            // Somebody stopped this one while it waited for its turn.
            if self.stopped_since(stops) {
                break 'turn (Err(automater_std::err::anyhow!("stopped")), None, 0, eng.undo.len());
            }
            self.take_over(&mut eng, &target);
            let undo_before = eng.undo.len();
            let mut res = block_on_safe(eng.run_utterance_streaming(
                trimmed,
                mode,
                &scope,
                &ctx,
                Arc::clone(&target),
                planner.as_ref(),
                decider,
                hint.map(str::to_string),
                Some(cancel),
                |step| {
                    on_step(step, mode);
                    // What comes after a step that did not work counts on it.
                    if quiet.is_some() && step.result.as_ref().is_some_and(|result| !result.ok) {
                        self.cancel_flag.store(true, Ordering::SeqCst);
                    }
                },
            ));
            // Before somebody else looks at the app: the question is about what this order saw.
            let question = match (&mut res, quiet) {
                (Ok(report), Some(background)) => background.own_up(report),
                _ => None,
            };
            if matches!(scope, CaptureScope::PrivateApp { .. }) {
                eng.undo.forget_before_open();
            }
            (res, question, undo_before, eng.undo.len())
        };
        let is_silent = report_res.as_ref().is_ok_and(TaskReport::asks_in_silent_app);
        let accessibility_on = is_silent.then(self.accessibility.0).flatten();

        // With the lock: a stop takes the open question away, and none may follow it.
        let mut g = lock(&self.inner);
        let ended = self.stopped_since(stops);
        let moved = !Arc::ptr_eq(&target, &self.target_in(&g));
        let undo_depth = if moved { 0 } else { undo_depth };
        let report = match report_res {
            // Not done, however far it came, and there is nothing left to ask.
            Ok(r) if ended => TaskReport {
                spoken_replies: vec!["Stopped.".into()],
                awaiting_confirmation: None,
                completed: false,
                ..r
            },
            // Nobody could tell which app the yes is for.
            Ok(r) if moved && r.awaiting_confirmation.is_some() => TaskReport {
                spoken_replies: vec![if g.mode == mode { APP_CHANGED } else { MODE_CHANGED }.into()],
                awaiting_confirmation: None,
                completed: false,
                ..r
            },
            Ok(r) => r,
            Err(err) => {
                let raw = automater_os_control::redact_secrets(&format!("{err:#}"));
                let lower = raw.to_ascii_lowercase();
                eprintln!("[mini] wingsuit run failed ({provider_spec}): {raw}");
                let (code, hint) = if ended || self.cancel_flag.load(Ordering::SeqCst) {
                    ("wingsuit_stopped", "Stopped.")
                } else if raw.contains(MAC_INPUT_NOT_ALLOWED) {
                    ("wingsuit_needs_accessibility", "Allow Mini in System Settings > Privacy & Security > Accessibility.")
                } else if raw.contains(APP_OUT_OF_REACH) {
                    ("wingsuit_app_out_of_reach", APP_OUT_OF_REACH)
                } else if raw.contains(MINI_IN_THE_WAY) {
                    ("wingsuit_mini_in_the_way", MINI_IN_THE_WAY)
                } else if raw.contains(PICTURE_HELD) {
                    ("wingsuit_picture_held", PICTURE_HELD)
                } else if lower.contains("mini_hosted_credits") {
                    ("mini_hosted_credits", "No credits available. Open Wingsuit to upgrade or choose your own model.")
                } else if lower.contains("mini_hosted_signin") {
                    ("mini_hosted_signin", "Connect your Automater account in Wingsuit or choose a local model.")
                } else if lower.contains("mini_hosted_") {
                    ("mini_hosted_unavailable", "Check Automater Fast in Wingsuit or choose another model.")
                } else if lower.contains("wingsuit control is on standby") {
                    ("wingsuit_not_owner", "Select Take over in Mini to control this screen.")
                } else if lower.contains("timed out") {
                    ("wingsuit_cli_timeout", "Model timed out — try a shorter command or switch providers.")
                } else if lower.contains("429") || lower.contains("too many requests") || lower.contains("insufficient_quota") || lower.contains("quota") {
                    ("wingsuit_quota_exceeded", "API quota or rate limit reached — switch to CLI · codex, CLI · claude, or Local · Ollama.")
                } else if lower.contains("authenticate") || lower.contains("oauth") || lower.contains("unauthorized") || lower.contains("not logged in") {
                    ("wingsuit_cli_auth", "Sign-in expired for this CLI — re-authenticate it or switch to CLI · codex.")
                } else if lower.contains("failed spawning local cli") || lower.contains("not found") || lower.contains("cannot find the file") {
                    ("wingsuit_cli_not_found", "Selected CLI was not found on PATH — pick CLI · codex, Local · Ollama, or Offline Demo.")
                } else if lower.contains("missing ") && lower.contains("api_key") {
                    ("wingsuit_missing_key", "API key not set — add one in Options or pick CLI · codex.")
                } else if lower.contains("cli `") || lower.contains("codex") {
                    ("wingsuit_cli_failed", "Local CLI returned an error — verify sign-in or switch providers.")
                } else if lower.contains("http") || lower.contains("status") || lower.contains("dns") || lower.contains("connect") {
                    ("wingsuit_http_failed", "Provider request failed — check your connection/key or switch providers.")
                } else {
                    ("wingsuit_run_failed", "Could not run that command — try switching provider or mode.")
                };
                g.run_stage = None;
                g.undo_depth = undo_depth;
                g.next_task_id += 1;
                let task_id = format!("ws-{}", g.next_task_id);
                g.recent_tasks.insert(
                    0,
                    WingsuitTaskItem {
                        id: task_id,
                        utterance: trimmed.to_string(),
                        mode,
                        used_instant: false,
                        used_routine: None,
                        step_count: 0,
                        total_ms: 0.0,
                        answer: Some(hint.to_string()),
                        awaiting_confirm: None,
                        completed: false,
                        created_at_ms: now_ms(),
                        reversible: false,
                    },
                );
                g.recent_tasks.truncate(MAX_RECENT_TASKS);
                return Err(code.to_string());
            }
        };

        g.run_stage = None;
        g.undo_depth = undo_depth;
        if let Some(pending) = &report.awaiting_confirmation {
            let asked = report.steps.iter().rfind(|step| step.command == *pending);
            let reason = asked.map_or("", |step| step.decision.reason.as_str());
            let (command, reason) =
                question.unwrap_or_else(|| (pending.clone(), pending_label(pending, reason)));
            g.pending_confirm = Some(PendingConfirm::Command { command, reason });
            g.accessibility_on = accessibility_on;
            g.asked_at = Some((target, g.app()));
        } else if !ended {
            g.pending_confirm = None;
        }

        g.next_task_id += 1;
        let reversible = undo_depth > undo_before
            || report.steps.iter().any(|step| {
                step.result.as_ref().is_some_and(|r| r.ok)
                    && step.command.is_mutating()
                    && mode.allows_mutation()
            });
        let nothing_done = !report.completed && report.awaiting_confirmation.is_none();
        let answer = report.spoken_replies.first().cloned().or_else(|| {
            let why = if mode == ExecutionMode::Guide { GUIDE_ONLY_SHOWS } else { NOTHING_DONE };
            nothing_done.then(|| why.to_string())
        });
        let item = WingsuitTaskItem {
            id: format!("ws-{}", g.next_task_id),
            utterance: report.utterance.clone(),
            mode: report.mode,
            used_instant: report.used_instant,
            used_routine: report.used_routine.clone(),
            step_count: report.steps.len(),
            total_ms: SixClocks::total_ms(report.clocks),
            answer,
            awaiting_confirm: report.awaiting_confirmation.as_ref().map(|c| format!("{c:?}")),
            completed: report.completed,
            created_at_ms: now_ms(),
            reversible,
        };
        g.recent_tasks.insert(0, item.clone());
        g.recent_tasks.truncate(MAX_RECENT_TASKS);
        let route_label = if report.used_instant && jev_routed_instant {
            "jev-router"
        } else if report.used_instant {
            "local-fast"
        } else {
            "planner"
        };
        let receipt_summary = item
            .answer
            .clone()
            .unwrap_or_else(|| format!("Ran: {}", compact_summary(trimmed, 80)));
        Self::push_receipt_locked(
            &mut g,
            receipt_summary,
            target_app_hint,
            reversible,
            route_label,
            jev_latency_ms,
            report.awaiting_confirmation.is_some() && jev_decider_opt.is_some(),
        );
        Ok((item, report))
    }

    #[allow(dead_code)]
    pub fn run_utterance(&self, utterance: &str) -> Result<WingsuitTaskItem, String> {
        self.run_utterance_with_stream(utterance, || {}, |_, _| {})
            .map(|(item, _)| item)
    }

    /// Takes the open question, with the id of the order that asked it. That order no
    /// longer waits, and it counts as done only once its step has worked.
    fn take_pending(g: &mut Inner) -> Option<(PendingConfirm, Option<String>)> {
        let pending = g.pending_confirm.take()?;
        let asked = g.recent_tasks.iter_mut().find(|t| t.awaiting_confirm.is_some()).map(|t| {
            t.awaiting_confirm = None;
            t.id.clone()
        });
        Some((pending, asked))
    }

    /// The person turned it on, next to the question about an app that shows no buttons. Without
    /// that question it does nothing.
    pub fn turn_on_accessibility(&self) -> Result<(), String> {
        let is_offered = |g: &Inner| g.accessibility_on.is_some() && matches!(g.pending_confirm, Some(PendingConfirm::Command { .. }));
        if !is_offered(&lock(&self.inner)) {
            return Ok(());
        }
        if self.hand.may_have_pressed(Instant::now()) {
            return Err("wingsuit_own_click".into());
        }
        let (is_on, turn_on) = self.accessibility;
        turn_on().map_err(|_| "wingsuit_accessibility_failed".to_string())?;
        let is_on = is_on();
        let mut g = lock(&self.inner);
        // Another question can have come by now.
        if is_offered(&g) {
            g.accessibility_on = is_on;
        }
        Ok(())
    }

    pub fn confirm_pending(&self) -> Result<bool, String> {
        self.confirm_with_turn(&self.take_turn)
    }

    fn confirm_with_turn(
        &self,
        acquire: impl FnOnce() -> Result<Option<Lease>, String>,
    ) -> Result<bool, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let _at_work = Arc::clone(&self.at_work);
        // Wait for Core outside the state lock. A busy session must leave
        // the question pending, and a late answer cannot approve a new one.
        let (expected, expected_mode, task_id) = {
            let g = lock(&self.inner);
            let Some(pending) = &g.pending_confirm else { return Ok(false) };
            (pending.clone(), g.mode, g.next_task_id)
        };
        let turn = acquire()?;
        let (pending, asked, mode, jev_enabled, target, void) = {
            let mut g = lock(&self.inner);
            if self.stopped_since(stops) || g.next_task_id != task_id
                || g.mode != expected_mode || g.pending_confirm.as_ref() != Some(&expected)
            {
                return Ok(false);
            }
            let Some((pending, asked)) = Self::take_pending(&mut g) else {
                return Ok(false);
            };
            let target = self.target_in(&g);
            // A step names its control by a number or a place that only counts there.
            let void = match g.asked_at.take() {
                _ if matches!(pending, PendingConfirm::TriageReply { .. }) => None,
                Some((at, app)) if Arc::ptr_eq(&at, &target) => (app != g.app()).then_some(APP_CHANGED),
                _ => Some(MODE_CHANGED),
            };
            (pending, asked, g.mode, g.jev_enabled, target, void)
        };
        let answer = |ok: bool, why: String| {
            let mut g = lock(&self.inner);
            if let Some(task) = g.recent_tasks.iter_mut().find(|t| Some(&t.id) == asked.as_ref()) {
                task.completed = ok;
                if !ok {
                    task.answer = Some(why);
                }
            }
            Ok(ok)
        };
        if let Some(why) = void {
            return answer(false, why.into());
        }
        match pending {
            PendingConfirm::Command { command, .. } => {
                let (res, undo_depth) = {
                    let mut eng = self.engine_for(&target);
                    let res = match self.quiet(mode) {
                        // The question named one control, and only that one is pressed.
                        Some(_) if !self.stopped_since(stops) => {
                            block_on_safe(eng.carry_out(&command, mode, target.as_ref()))
                        }
                        _ => block_on_safe(
                            eng.confirm_pending_command(&command, mode, target.as_ref(), || self.stopped_since(stops)),
                        ),
                    }
                    .map_err(|err| step_error(&err, "wingsuit_confirm_failed"))?;
                    (res, eng.undo.len())
                };
                lock(&self.inner).undo_depth = undo_depth;
                answer(res.ok, res.message)
            }
            PendingConfirm::TriageReply {
                session_id,
                title,
                reply,
                ..
            } => {
                let dot = {
                    let g = lock(&self.inner);
                    g.boss_dots
                        .iter()
                        .find(|d| d.session_id == session_id)
                        .cloned()
                        .unwrap_or(AgentSessionDot {
                            session_id,
                            provider: "agent".into(),
                            title,
                            workspace: None,
                            state: AgentDotState::Waiting,
                            prompt: None,
                            prompt_kind: None,
                            questions: None,
                            target_host: None,
                            updated_at_ms: now_ms(),
                        })
                };
                let effective_mode = if mode == ExecutionMode::DryRun {
                    ExecutionMode::DryRun
                } else {
                    ExecutionMode::Background
                };
                let _ = self.dispatch_triage_reply_unchecked(
                    stops,
                    dot,
                    &reply,
                    mode,
                    effective_mode,
                    Instant::now(),
                    None,
                    None,
                )?;
                Ok(true)
            }
            PendingConfirm::DriveUtterance { utterance, .. } => {
                let (item, _) = self.run_in_turn(
                    stops,
                    turn,
                    &utterance,
                    None,
                    jev_enabled,
                    true,
                    || {},
                    |_, _| {},
                )?;
                Ok(item.completed)
            }
        }
    }

    pub fn reject_pending(&self) -> bool {
        Self::take_pending(&mut lock(&self.inner)).is_some()
    }

    pub fn undo_last(&self) -> Result<bool, String> {
        let stops = self.stops.load(Ordering::SeqCst);
        let _at_work = Arc::clone(&self.at_work);
        let _turn = (self.take_turn)()?;
        self.undo_in_turn(stops)
    }

    fn undo_in_turn(&self, stops: u64) -> Result<bool, String> {
        let (mode, target, in_one_app) = {
            let g = lock(&self.inner);
            (g.mode, self.target_in(&g), g.one_app.is_some())
        };
        let (undone, undo_depth) = {
            let mut eng = self.engine_for(&target);
            if self.stopped_since(stops) {
                return Ok(false);
            }
            if in_one_app {
                eng.undo.forget_before_open();
            }
            let ok = block_on_safe(eng.undo_last(mode, target.as_ref())).map_err(|err| {
                step_error(&err, if self.stopped_since(stops) { "wingsuit_stopped" } else { "wingsuit_undo_failed" })
            })?;
            (ok, eng.undo.len())
        };
        lock(&self.inner).undo_depth = undo_depth;
        Ok(undone)
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> WingsuitSnapshot {
        self.snapshot_with_voice(WingsuitVoiceSnapshot::default())
    }

    #[allow(dead_code)]
    pub fn snapshot_with_voice(&self, voice: WingsuitVoiceSnapshot) -> WingsuitSnapshot {
        let jev_enabled = lock(&self.inner).jev_enabled;
        self.snapshot_with_voice_and_jev(voice, jev_enabled)
    }

    pub fn snapshot_with_voice_and_jev(
        &self,
        voice: WingsuitVoiceSnapshot,
        jev_enabled: bool,
    ) -> WingsuitSnapshot {
        let g = lock(&self.inner);
        let (owner, lock_info) = if automater_wingsuit_core::session::available() {
            (WingsuitOwner::None, None)
        } else { self.seat.current_owner(now_ms()) };
        let spec = ProviderSpec::parse(&g.provider_spec).unwrap_or(ProviderSpec::Demo);
        let live_provider_label = match (g.live.phase, g.live.provider) {
            (LivePhase::Off, _) => None,
            (_, Some(LiveProvider::GeminiLive)) => Some("Live · Gemini 1".into()),
            (_, Some(LiveProvider::GeminiDuplex)) => Some("Live · Gemini Duplex".into()),
            #[cfg(feature = "hosted-optin")]
            (_, Some(LiveProvider::AutomaterAudio)) => Some("Automater · Direct voice".into()),
            (_, Some(LiveProvider::OpenAiRealtime)) => Some("Live · GPT 2.1".into()),
            _ => Some(format!("Live · Hands-Free ({})", spec.display_label())),
        };
        let mut live_ready_vendors = Vec::new();
        if Self::lookup_gemini_key_locked(&g, true).is_some() {
            live_ready_vendors.push("gemini".to_string());
        }
        if Self::lookup_openai_key_locked(&g, true).is_some() {
            live_ready_vendors.push("openai".to_string());
        }
        let has_live_key = !spec.is_local_only()
            && matches!(
                Self::resolve_live_engine_locked(&g, &spec),
                Ok(EffectiveLiveMode::CloudRealtime { .. })
            );
        let live_effective_label = Self::compute_live_effective_label_locked(&g, &spec);
        let saved_key_vendors: Vec<String> = g.api_keys.keys().cloned().collect();
        let jev_key = Self::resolve_jev_key_locked(&g);
        let has_jev_key = jev_key.is_some();
        let jev_model = jev_key
            .as_deref()
            .map(|k| resolve_endpoint(k).model.to_string())
            .unwrap_or_else(|| JEV_DIRECT_MODEL.to_string());

        let asks = self.answers.waiting();
        let boss_dots = lay_over(g.boss_dots.clone(), &asks);
        let app = g.app();

        WingsuitSnapshot {
            protocol: automater_wingsuit_core::PROTOCOL_VERSION.into(),
            mode: g.mode,
            target_scope: g.target_scope,
            private_app_label: app.as_ref().map(|app| crate::paste::app_label(&app.app_name)),
            private_app_window: app.as_ref().map(|app| app.window as i64),
            private_app: app.map(|app| app.app_name),
            choosing_app: g.choosing.is_some(),
            provider_spec: g.provider_spec.clone(),
            provider_label: spec.display_label(),
            #[cfg(feature = "hosted-optin")]
            hosted: self.hosted.snapshot(),
            egress_recipient: spec.egress_recipient(),
            local_only: spec.is_local_only(),
            disclosure_accepted: g.disclosure_accepted,
            speak_replies: g.speak_replies,
            run_stage: g.run_stage.clone(),
            voice_phase: voice.phase,
            voice_transcript: voice.transcript,
            voice_level: voice.level,
            voice_elapsed_ms: voice.elapsed_ms,
            voice_error: voice.error,
            live_phase: g.live.phase,
            live_voice_mode: g.live_voice_mode,
            live_effective_label,
            live_ready_vendors,
            live_provider_label,
            live_error: g.live_error.clone(),
            has_live_key,
            saved_key_vendors,
            owner,
            owner_label: lock_info.map(|l| l.owner_label),
            can_take_over: owner == WingsuitOwner::Foreign || owner == WingsuitOwner::Ambiguous,
            detected_clis: g.detected_clis.clone(),
            configured_api_providers: g.configured_api_providers.clone(),
            attention_agents: boss_dots.iter().filter(|dot| dot.state.needs_attention()).count(),
            boss_dots,
            asks,
            supervisor_policy: g.supervisor_policy,
            recent_tasks: if Self::shares(&g) {
                automater_wingsuit_core::session::merge(&g.recent_tasks, |v|
                    serde_json::from_slice(&automater_json::to_vec(&v).ok()?).ok(), |t| &t.utterance)
            } else { g.recent_tasks.clone() },
            routines: g.routines.clone(),
            pending_confirm: g.pending_confirm.as_ref().map(PendingConfirm::display_reason),
            accessibility_on: g.accessibility_on.filter(|_| matches!(g.pending_confirm, Some(PendingConfirm::Command { .. }))),
            undo_depth: g.undo_depth,
            receipts: g.receipts.clone(),
            has_jev_key,
            jev_enabled,
            jev_model,
            jev_last_decision: g.jev_last_decision.clone(),
            ready: g.readiness.ready,
            readiness_problems: g.readiness.problems.clone(),
        }
    }

    fn save_locked(&self, g: &Inner) -> Result<(), String> {
        let cfg = PersistedWingsuitConfig {
            mode: g.mode,
            target_scope: g.target_scope,
            provider_spec: g.provider_spec.clone(),
            disclosure_accepted: g.disclosure_accepted,
            speak_replies: g.speak_replies,
            live_voice_mode: g.live_voice_mode,
            supervisor_policy: g.supervisor_policy,
            routines: g.routines.clone(),
        };
        if let Some(parent) = self.config_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = self.config_path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(&cfg).map_err(|_| "settings_not_saved".to_string())?;
        fs::write(&tmp, bytes).map_err(|_| "settings_not_saved".to_string())?;
        fs::rename(&tmp, &self.config_path).map_err(|_| "settings_not_saved".to_string())
    }
}

/// Fail-closed Seat 2 `DeciderBackend` adapter for Tier-4 planner commands during
/// autonomous `Drive` mode when opt-in BYOK Jev is active.
///
/// Only invokes remote TypeSafe Jev when the utterance or command actually looks
/// destructive, external, or sensitive; ordinary local navigation (`click`,
/// `move`, `open`, benign `type`/`press`) resolves in `<0.1 ms` via
/// `LocalHeuristicDecider` with zero false-positive Jev vetoes.
struct JevControlDecider {
    jev: Arc<JevClient>,
    api_key: String,
    context: String,
}

impl DeciderBackend for JevControlDecider {
    fn decide<'a>(
        &'a self,
        question: DeciderQuestion,
        utterance: &'a str,
        command: Option<&'a Command>,
    ) -> BoxFuture<'a, automater_std::err::Result<DeciderAnswer>> {
        Box::pin(async move {
            if question != DeciderQuestion::ActionRisk
                || !command_looks_sensitive_or_destructive(utterance, command)
            {
                return LocalHeuristicDecider
                    .decide(question, utterance, command)
                    .await;
            }
            let proposed = command
                .map(|c| format!("{c:?}"))
                .unwrap_or_else(|| "desktop action".into());
            match self
                .jev
                .veto_control_action(&self.api_key, utterance, &proposed, &self.context)
            {
                VetoOutcome::Allow {
                    destructive_score, ..
                } => Ok(DeciderAnswer {
                    probability: (destructive_score as f32).clamp(0.0, 0.44),
                    reason: "Jev verified low risk".into(),
                }),
                VetoOutcome::Ask { reason, .. } => Ok(DeciderAnswer {
                    probability: 0.95,
                    reason,
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_wingsuit_core::AgentDotState;

    #[test]
    fn a_step_that_needs_an_answer_is_worded_for_people_and_stays_complete() {
        let label = |command| pending_label(&command, "element `Send` looks irreversible (send/delete/pay)");
        let click = |button, count| Command::Click { x: 480, y: 280, button, count };
        let long = "Dear Grace, ".repeat(40);
        assert_eq!(label(Command::Press { chord: "ctrl+shift+w".into() }), "Press Ctrl+Shift+W");
        assert_eq!(label(Command::PressElement { ref_id: 12 }), "Press “Send”");
        assert_eq!(label(Command::Open { target: "https://example.com".into() }), "Open https://example.com");
        assert_eq!(label(Command::Type { text: long.clone() }), format!("Type “{long}”"));
        assert_eq!(label(Command::TypeElement { ref_id: 3, text: "hi".into() }), "Type “hi”");
        assert_eq!(label(click(MouseButton::Left, 1)), "Click at 480, 280");
        assert_eq!(label(click(MouseButton::Left, 2)), "Double-click at 480, 280");
        assert_eq!(label(click(MouseButton::Right, 1)), "Right-click at 480, 280");
        assert_eq!(label(Command::Drag { x1: 30, y1: 10, x2: 40, y2: 50 }), "Drag from 30, 10 to 40, 50");
        // A page picks its own button names: a backtick in one must not hide the rest of it.
        assert_eq!(pending_label(&Command::PressElement { ref_id: 12 }, "element `OK` Pay $500` looks irreversible (send/delete/pay)"), "Press “OK` Pay $500”");
        // Without a name the number has to do.
        assert_eq!(pending_label(&Command::PressElement { ref_id: 12 }, "decider risk score 0.85 >= 0.70"), "PressElement { ref_id: 12 }");
        // The person has to look, because nobody else can.
        let silent = pending_label(&Command::Press { chord: "enter".into() }, &format!("{SILENT}, so nobody can check this step"));
        assert_eq!(silent, "Press Enter (this app does not show its buttons)");
        let unseen = |command, what| pending_label(&command, &format!("{UNSEEN}, so nobody can check {what}"));
        assert_eq!(unseen(Command::Press { chord: "enter".into() }, "this step"), "Press Enter (cannot read the screen)");
        assert_eq!(unseen(Command::PressElement { ref_id: 12 }, "`Send`"), "Press “Send” (cannot read the screen)");
    }

    #[test]
    fn mini_wingsuit_works_standalone_and_can_take_over_from_lite() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-seat");
        let shared = dir.0.join("shared");
        let mini = MiniWingsuit::new(&dir.0, &shared);
        assert!(!mini.poll_seat_changed());
        assert_eq!(mini.snapshot().owner, WingsuitOwner::ThisApp);

        // The same shared seat and rank as the Lite host, without a Lite dependency.
        let lite = WingsuitSeatArbiter::new(
            &shared,
            "ai.automater.core",
            "Automater Lite",
            2,
            std::process::id(),
        );
        assert!(lite.try_claim(now_ms(), false).unwrap());
        assert!(mini.poll_seat_changed());
        assert!(!mini.poll_seat_changed());
        let standby = mini.snapshot();
        assert_eq!(standby.owner, WingsuitOwner::Foreign);
        assert_eq!(standby.owner_label.as_deref(), Some("Automater Lite"));
        assert!(standby.can_take_over);

        lite.release(now_ms()).unwrap();
        assert!(mini.poll_seat_changed());
        assert_eq!(mini.snapshot().owner, WingsuitOwner::ThisApp);
        assert!(lite.try_claim(now_ms(), false).unwrap());
        assert!(mini.poll_seat_changed());

        mini.take_over_seat().unwrap();
        assert!(!mini.poll_seat_changed());
        assert!(!lite.try_claim(now_ms(), false).unwrap());
        assert_eq!(mini.snapshot().owner, WingsuitOwner::ThisApp);
        mini.shutdown();
        assert!(!mini.poll_seat_changed());
        assert_eq!(mini.snapshot().owner, WingsuitOwner::None);
        assert!(lite.try_claim(now_ms(), false).unwrap());
    }

    #[test]
    fn automater_account_is_official_only_and_switch_requires_consent() {
        let dir = crate::paths::tests::Scratch::new("hosted-availability");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.set_mode(ExecutionMode::Drive).unwrap();
        ws.accept_disclosure().unwrap();
        let result = ws.set_provider("automater:fast".into());
        if cfg!(feature = "hosted-optin") {
            result.unwrap();
            assert!(!ws.disclosure_accepted());
            assert!(ws.resolve_live_mode().is_err());
            ws.accept_disclosure().unwrap();
            assert!(matches!(ws.resolve_live_mode(), Ok((EffectiveLiveMode::HandsFreeLoop, _))));
            assert!(!ws.snapshot().local_only);
            ws.set_provider("fake:demo".into()).unwrap();
            assert!(!ws.disclosure_accepted());
        } else {
            assert!(result.is_err());
            assert!(ws.snapshot().local_only);
        }
    }

    #[test]
    fn mini_wingsuit_runs_instant_guide_boss_and_persists_mode() {
        let dir = std::env::temp_dir().join(format!("mini-wingsuit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ws = MiniWingsuit::new(&dir, &dir.join("shared"));

        // Disclosure must be accepted before any execution or Live mode.
        assert_eq!(ws.run_utterance("scroll down"), Err("wingsuit_disclosure_required".into()));
        assert_eq!(ws.resolve_live_mode(), Err("wingsuit_disclosure_required".into()));
        ws.accept_disclosure().unwrap();

        ws.set_mode(ExecutionMode::Drive).unwrap();
        let item = ws.run_utterance("scroll down").unwrap();
        assert!(item.used_instant);
        assert!(item.completed);
        assert!(item.created_at_ms > 0);
        assert!(item.reversible);
        assert_eq!(ws.snapshot().undo_depth, 1);

        ws.set_mode(ExecutionMode::Guide).unwrap();
        let guide = ws.run_utterance("how do I export?").unwrap();
        assert!(guide.answer.is_some());
        assert!(guide.created_at_ms > 0);
        assert!(!guide.reversible);

        ws.upsert_boss_dot(AgentSessionDot {
            session_id: "claude-local".into(),
            provider: "claude".into(),
            title: "mini-app".into(),
            workspace: None,
            state: AgentDotState::Waiting,
            prompt: Some("Allow cargo test?".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 1,
        });
        assert_eq!(ws.snapshot().attention_agents, 1);

        // Saving a Gemini key while local-only ("fake:demo") is selected NEVER unlocks Live!
        ws.set_api_key("gemini", "test-key-not-leaked").unwrap();
        let snap = ws.snapshot();
        assert!(snap.local_only);
        assert!(!snap.has_live_key);
        assert_eq!(ws.resolve_live_mode(), Err("live_requires_cloud_provider".into()));
        assert!(snap.saved_key_vendors.contains(&"gemini".to_string()));
        let serialized = serde_json::to_string(&snap).unwrap();
        assert!(!serialized.contains("test-key-not-leaked"));

        // Explicitly switching brain to Gemini unlocks Gemini Live with that key.
        ws.set_provider("gemini:gemini-2.5-flash".into()).unwrap();
        let cloud_snap = ws.snapshot();
        assert!(!cloud_snap.local_only);
        assert!(cloud_snap.has_live_key);
        assert!(matches!(
            ws.resolve_live_mode(),
            Ok((
                EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::GeminiLive,
                    from_saved_key: true,
                    ..
                },
                CaptureScope::WholeDisplay { display_index: 0 }
            ))
        ));

        // Clearing activity wipes recent tasks and resets undo depth.
        ws.clear_recent_activity();
        let cleared = ws.snapshot();
        assert!(cleared.recent_tasks.is_empty());
        assert_eq!(cleared.undo_depth, 0);

        ws.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_only_and_cli_brains_never_implicitly_activate_gemini_live() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-local-live");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.set_mode(ExecutionMode::Drive).unwrap();
        ws.accept_disclosure().unwrap();
        ws.set_api_key("gemini", "gem-secret").unwrap();
        ws.set_api_key("openai", "oai-secret").unwrap();

        for local_spec in ["fake:demo", "ollama:gemma3:4b", "lmstudio:qwen2.5vl"] {
            ws.set_provider(local_spec.into()).unwrap();
            assert!(ws.snapshot().local_only, "{local_spec}");
            assert!(!ws.snapshot().has_live_key, "{local_spec}");
            assert_eq!(
                ws.resolve_live_mode(),
                Err("live_requires_cloud_provider".into()),
                "{local_spec} must refuse Live even with saved cloud keys"
            );
        }

        // Local CLI pairs with explicitly saved Gemini/OpenAI key in Auto mode (for Live + CLI delegation),
        // and cleanly stays on HandsFreeLoop when no keys are saved or when HandsFree mode is selected.
        ws.set_provider("cli:codex".into()).unwrap();
        assert!(ws.snapshot().has_live_key);
        assert!(matches!(
            ws.resolve_live_mode(),
            Ok((
                EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::GeminiLive,
                    model,
                    from_saved_key: true,
                    ..
                },
                CaptureScope::OtherApps { display_index: 0 }
            )) if model == DEFAULT_GEMINI_LIVE_MODEL
        ));
        assert!(ws.snapshot().live_effective_label.contains("Gemini Live 1"));
        assert!(ws.snapshot().live_effective_label.contains("codex"));

        ws.set_live_voice_mode(LiveVoiceMode::GeminiDuplex).unwrap();
        assert!(matches!(
            ws.resolve_live_mode(),
            Ok((
                EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::GeminiDuplex,
                    model,
                    ..
                },
                _
            )) if model == DEFAULT_GEMINI_DUPLEX_MODEL
        ));

        ws.set_live_voice_mode(LiveVoiceMode::OpenAiRealtime).unwrap();
        assert!(matches!(
            ws.resolve_live_mode(),
            Ok((
                EffectiveLiveMode::CloudRealtime {
                    provider: LiveProvider::OpenAiRealtime,
                    model,
                    ..
                },
                _
            )) if model == DEFAULT_OPENAI_REALTIME_MODEL
        ));

        ws.set_live_voice_mode(LiveVoiceMode::HandsFree).unwrap();
        assert_eq!(
            ws.resolve_live_mode(),
            Ok((
                EffectiveLiveMode::HandsFreeLoop,
                CaptureScope::OtherApps { display_index: 0 }
            ))
        );
        ws.shutdown();
    }

    /// A program that runs until somebody ends it.
    fn sleeper() -> std::process::Child {
        let (name, args): (_, &[&str]) =
            if cfg!(windows) { ("ping", &["-n", "60", "127.0.0.1"]) } else { ("sleep", &["60"]) };
        std::process::Command::new(name).args(args).stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    /// On a Mac nobody tells whether the window is still there.
    #[cfg(not(windows))]
    #[test]
    fn a_program_that_ended_is_not_the_app_you_picked_whoever_has_its_number_now() {
        let mut program = sleeper();
        let start_time_ns = automater_os_control::process_identity(program.id()).unwrap().start_time_ns;
        let picked = BoundPrivateApp { app_name: "app".into(), pid: program.id(), window: 1, start_time_ns };
        assert!(default_bound_target_alive(&picked));
        let earlier = BoundPrivateApp { start_time_ns: start_time_ns - 1, ..picked.clone() };
        assert!(!default_bound_target_alive(&earlier));
        program.kill().unwrap();
        program.wait().unwrap();
        assert!(!default_bound_target_alive(&picked));
    }

    #[test]
    fn private_app_scope_binds_real_external_pid_and_rejects_missing_or_stale_targets() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-app-scope");
        let alive = Arc::new(AtomicBool::new(true));
        let alive_check = Arc::clone(&alive);
        let mut ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.target_alive = Box::new(move |_| alive_check.load(Ordering::SeqCst));
        ws.accept_disclosure().unwrap();
        ws.set_provider("gemini:gemini-2.5-flash".into()).unwrap();
        ws.set_api_key("gemini", "gem-key").unwrap();

        // Missing target or Mini's own PID is rejected.
        assert_eq!(
            ws.set_target(TargetScopeKind::PrivateApp, None, None),
            Err("wingsuit_app_target_unavailable".into())
        );
        assert_eq!(
            ws.set_target(
                TargetScopeKind::PrivateApp,
                Some("mini".into()),
                Some(crate::paste::Target {
                    window: 0x100,
                    process_id: std::process::id(),
                })
            ),
            Err("wingsuit_app_target_unavailable".into())
        );

        // Valid external window binds its actual PID (never Mini's own PID!) and the start of
        // its program: a picture of any other one is refused.
        ws.set_mode(ExecutionMode::Drive).unwrap();
        let mut program = sleeper();
        let editor = crate::paste::Target { window: 0xBEEF, process_id: program.id() };
        ws.set_target(TargetScopeKind::PrivateApp, Some("code".into()), Some(editor))
            .unwrap();
        let resolved_live = ws.resolve_live_mode().unwrap();
        assert_eq!(
            resolved_live.1,
            CaptureScope::PrivateApp {
                pid: program.id(),
                start_time_ns: automater_os_control::process_identity(program.id()).unwrap().start_time_ns,
                app_name: "code".into(),
            }
        );

        program.kill().unwrap();
        program.wait().unwrap();

        // Once the external target dies/disappears, execution AND Live refuse fail-closed.
        alive.store(false, Ordering::SeqCst);
        assert_eq!(
            ws.run_utterance("scroll down"),
            Err("wingsuit_app_target_unavailable".into())
        );
        assert_eq!(
            ws.resolve_live_mode(),
            Err("wingsuit_app_target_unavailable".into())
        );
        ws.shutdown();
    }

    #[test]
    fn poll_watchtower_skips_when_engine_is_busy_without_stalling() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-watchtower-nonblock");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        let _guard = lock(&ws.engine);
        let started = Instant::now();
        assert!(!ws.poll_watchtower());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "poll_watchtower must not block when engine is held"
        );
        drop(_guard);
        ws.shutdown();
    }

    #[test]
    fn merge_api_providers_preserves_local_gpu_ollama_entries_and_deduplicates() {
        let detected = vec![
            ("ollama:gemma3:4b".to_string(), "Local GPU · gemma3:4b".to_string()),
            ("ollama:qwen2.5vl:7b".to_string(), "Local GPU · qwen2.5vl:7b".to_string()),
            ("openai:gpt-4o".to_string(), "OpenAI · gpt-4o".to_string()),
        ];
        let mut saved = BTreeMap::new();
        saved.insert("openai".to_string(), "sk-test".to_string());
        saved.insert("gemini".to_string(), "gem-test".to_string());

        let merged = merge_api_providers(detected, &saved);
        let specs: Vec<&str> = merged.iter().map(|o| o.spec.as_str()).collect();
        assert_eq!(
            specs,
            vec![
                "ollama:gemma3:4b",
                "ollama:qwen2.5vl:7b",
                "openai:gpt-4o",
                "gemini:gemini-3.1-flash-lite",
                "gemini:gemini-2.5-flash",
                "openai:gpt-6-luna",
            ]
        );
    }

    #[test]
    fn prewarm_frame_runs_non_blocking_and_resets_guard() {
        let dir = std::env::temp_dir().join(format!("mini-wingsuit-prewarm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ws = MiniWingsuit::new(&dir, &dir.join("shared"));
        // Without disclosure acceptance, prewarm does nothing.
        ws.prewarm_frame();
        assert!(!ws.prewarming_frame.load(Ordering::SeqCst));

        ws.accept_disclosure().unwrap();
        ws.prewarm_frame();
        let deadline = Instant::now() + Duration::from_secs(3);
        while ws.prewarming_frame.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!ws.prewarming_frame.load(Ordering::SeqCst));
        ws.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_fast_path_matches_unambiguous_intents_and_rejects_multi_clause() {
        let dots = vec![
            AgentSessionDot {
                session_id: "claude:1".into(),
                provider: "claude".into(),
                title: "mini-app".into(),
                workspace: None,
                state: AgentDotState::Waiting,
                prompt: Some("Allow cargo test?".into()),
                prompt_kind: None,
                questions: None,
                target_host: None,
                updated_at_ms: 100,
            },
            AgentSessionDot {
                session_id: "codex:2".into(),
                provider: "codex".into(),
                title: "api".into(),
                workspace: None,
                state: AgentDotState::Working,
                prompt: None,
                prompt_kind: None,
                questions: None,
                target_host: None,
                updated_at_ms: 90,
            },
        ];

        for phrase in [
            "check my ais",
            "Check Agents!",
            "agent status",
            "who needs me?",
            "watchtower status",
        ] {
            let matched = match_local_fast_path(phrase, Some("code"), &dots);
            match matched {
                Some(LocalFastAction::FleetStatus { summary }) => {
                    assert!(summary.contains("1 agent needs you"));
                    assert!(summary.contains("mini-app"));
                }
                other => panic!("expected FleetStatus for `{phrase}`, got {other:?}"),
            }
        }

        for undo_phrase in ["undo", "Undo last", "undo that."] {
            assert_eq!(
                match_local_fast_path(undo_phrase, None, &dots),
                Some(LocalFastAction::Undo),
                "{undo_phrase}"
            );
        }

        for stop_phrase in ["stop", "CANCEL!", "abort"] {
            assert_eq!(
                match_local_fast_path(stop_phrase, None, &dots),
                Some(LocalFastAction::PanicStop),
                "{stop_phrase}"
            );
        }

        assert_eq!(
            match_local_fast_path("scroll down", None, &dots),
            Some(LocalFastAction::Scroll {
                dy: 360,
                label: "Scrolled down"
            })
        );
        assert_eq!(
            match_local_fast_path("scroll up", None, &dots),
            Some(LocalFastAction::Scroll {
                dy: -360,
                label: "Scrolled up"
            })
        );
        assert_eq!(
            match_local_fast_path("page down", None, &dots),
            Some(LocalFastAction::Scroll {
                dy: 960,
                label: "Paged down"
            })
        );
        assert_eq!(
            match_local_fast_path("page up", None, &dots),
            Some(LocalFastAction::Scroll {
                dy: -960,
                label: "Paged up"
            })
        );

        // Ambiguous or multi-clause sentences MUST fall through (None).
        for fallthrough in [
            "scroll down and click submit",
            "scroll down, then open settings",
            "check my ais and approve the first one",
            "undo the last git commit in terminal",
            "stop the dev server on port 3000",
            "explain why the build failed",
            "",
        ] {
            assert_eq!(
                match_local_fast_path(fallthrough, Some("code"), &dots),
                None,
                "must not match ambiguous `{fallthrough}`"
            );
        }
    }

    #[test]
    fn wingsuit_receipts_keep_3_item_ring_and_clear_on_activity_clear() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-receipt-ring");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();

        ws.run_utterance("scroll down").unwrap();
        ws.run_utterance("scroll up").unwrap();
        ws.run_utterance("page down").unwrap();
        ws.run_utterance("check my ais").unwrap();

        let snap = ws.snapshot();
        assert_eq!(snap.receipts.len(), MAX_RECEIPTS, "ring capped at 3");
        assert_eq!(snap.receipts[0].route, "local-fast");
        assert!(snap.receipts[0].summary.contains("Watchtower") || snap.receipts[0].summary.contains("No active AI"));
        assert_eq!(snap.receipts[1].summary, "Paged down");
        assert!(snap.receipts[1].reversible);
        assert_eq!(snap.receipts[2].summary, "Scrolled up");
        assert_eq!(snap.undo_depth, 3);

        // Fast-path "undo" executes undo_last immediately and records receipt.
        let undone = ws.run_utterance("undo last").unwrap();
        assert!(undone.used_instant);
        assert_eq!(ws.snapshot().undo_depth, 2);
        assert_eq!(ws.snapshot().receipts[0].route, "local-fast");

        ws.clear_recent_activity();
        assert!(ws.snapshot().receipts.is_empty());
        assert_eq!(ws.snapshot().undo_depth, 0);
        ws.shutdown();
    }

    #[test]
    fn triage_reply_enforces_disclosure_validates_session_and_runs_jev_seat2_veto() {
        use crate::jev::tests::ScriptedJevTransport;

        let dir = crate::paths::tests::Scratch::new("wingsuit-triage-reply");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));

        // 1. Refused without disclosure.
        assert_eq!(
            ws.triage_reply("claude:1", "yes", false),
            Err("wingsuit_disclosure_required".into())
        );
        ws.accept_disclosure().unwrap();

        // 2. Empty or unknown session / empty reply rejected cleanly.
        assert_eq!(
            ws.triage_reply("", "yes", false),
            Err("wingsuit_session_not_found".into())
        );
        assert_eq!(
            ws.triage_reply("unknown:99", "yes", false),
            Err("wingsuit_session_not_found".into())
        );
        assert_eq!(
            ws.triage_reply("claude:1", "   ", false),
            Err("wingsuit_empty_reply".into())
        );

        ws.upsert_boss_dot(AgentSessionDot {
            session_id: "claude:1".into(),
            provider: "claude".into(),
            title: "billing-service".into(),
            workspace: None,
            state: AgentDotState::Blocked,
            prompt: Some("Run database migration on prod?".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 500,
        });

        // 3. Without Jev, benign triage reply executes directly on fleet target with receipt.
        let ok_task = ws.triage_reply("claude:1", "Run unit tests first", false).unwrap();
        assert!(ok_task.completed);
        assert!(ok_task.awaiting_confirm.is_none());
        let snap = ws.snapshot();
        assert_eq!(snap.receipts[0].route, "fleet");
        assert!(!snap.receipts[0].jev_vetoed);

        // 4. With opt-in Jev enabled + non-local provider + saved typesafe key:
        //    Seat 2 high destructive score vetoes fail-closed -> awaiting_confirm + jev_vetoed receipt!
        ws.set_provider("openai:gpt-4o".into()).unwrap();
        ws.set_api_key("typesafe", "ts_test_secret").unwrap();
        ws.set_jev_enabled(true);
        let scripted = ScriptedJevTransport::new(vec![Ok((
            200,
            serde_json::json!({
                "answers": [
                    { "id": "destructive_or_external", "noul": 0.82 },
                    { "id": "matches_user_intent", "noul": 0.90 }
                ]
            })
            .to_string(),
        ))]);
        ws.set_jev_transport(scripted);

        let vetoed = ws.triage_reply("claude:1", "Yes proceed with migration", true).unwrap();
        assert!(!vetoed.completed);
        assert!(vetoed.awaiting_confirm.is_some());
        let snap = ws.snapshot();
        assert!(snap.has_jev_key);
        assert!(snap.jev_enabled);
        assert_eq!(snap.jev_model, JEV_DIRECT_MODEL);
        assert!(snap.pending_confirm.is_some());
        assert_eq!(snap.receipts[0].route, "fleet");
        assert!(snap.receipts[0].jev_vetoed);
        assert!(snap.jev_last_decision.is_some());
        // Never leak the key in serialized snapshots.
        assert!(!serde_json::to_string(&snap).unwrap().contains("ts_test_secret"));

        // Confirming dispatches the held triage reply cleanly.
        assert!(ws.confirm_pending().unwrap());
        assert!(ws.snapshot().pending_confirm.is_none());
        ws.shutdown();
    }

    #[test]
    fn a_reply_that_reaches_nobody_is_never_called_sent() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-triage-undelivered");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.upsert_boss_dot(AgentSessionDot {
            session_id: "claude:1".into(),
            provider: "claude".into(),
            title: "billing-service".into(),
            workspace: None,
            state: AgentDotState::Blocked,
            prompt: Some("Allow npm test?".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 500,
        });

        // What a real build has: this computer, with no channel into another AI.
        let this_computer = FakeTarget::new("mini-local", TargetKind::LocalDesktop);
        for reply in ["Approve", "Deny", "deploy it to production"] {
            let item = ws.triage_reply_on(this_computer.as_ref(), "claude:1", reply, false).unwrap();
            assert!(!item.completed, "{reply}");
            assert!(item.awaiting_confirm.is_none(), "{reply}: nothing to confirm, nothing is sent");
            let said = item.answer.unwrap();
            assert!(said.contains("Claude") && !said.contains("Replied"), "{reply}: {said}");
        }

        let snap = ws.snapshot();
        assert_eq!(snap.boss_dots[0].state, AgentDotState::Blocked);
        assert_eq!(snap.attention_agents, 1);
        assert!(snap.receipts.is_empty() && snap.recent_tasks.is_empty());
        assert!(this_computer.executed_commands().is_empty());
        ws.shutdown();
    }

    fn chat(state: AgentDotState, prompt: &str) -> AgentSessionDot {
        AgentSessionDot {
            session_id: "claude:s-1".into(),
            provider: "claude".into(),
            title: "billing-service".into(),
            workspace: None,
            state,
            prompt: Some(prompt.into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 500,
        }
    }

    /// A Monitor with one chat in it.
    fn monitor(label: &str, state: AgentDotState) -> (crate::paths::tests::Scratch, MiniWingsuit) {
        let dir = crate::paths::tests::Scratch::new(label);
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.upsert_boss_dot(chat(state, "Editing cart.js"));
        (dir, ws)
    }

    fn run(command: &str) -> serde_json::Value {
        crate::answers::tests::document("Bash", serde_json::json!({ "command": command }))
    }

    #[test]
    fn a_hooks_question_shows_in_the_monitor_and_is_answered_there() {
        use crate::answers::tests::sit;
        let (_dir, ws) = monitor("wingsuit-ask", AgentDotState::Working);
        assert_eq!((ws.snapshot().asks.len(), ws.snapshot().attention_agents), (0, 0));

        // No sharing question first: nothing leaves this computer.
        let hook = sit(&ws.answers, run("npm run secret"), Outcome::Taken);
        let snap = ws.snapshot();
        assert_eq!((snap.boss_dots.len(), snap.attention_agents), (1, 1));
        let shown = &snap.boss_dots[0];
        assert_eq!((shown.state, shown.title.as_str(), shown.prompt.as_deref()), (AgentDotState::Waiting, "billing-service", Some("npm run secret")));
        let ask = &snap.asks[0];
        assert_eq!((ask.session_id.as_str(), ask.text.as_str()), ("claude:s-1", "npm run secret"));

        let item = ws.answer_ask("claude:s-1", Some(&ask.ask_id), "Approve").expect("answered");
        assert_eq!((item.completed, item.answer.as_deref()), (true, Some("Approved. Claude goes on.")));
        assert_eq!(hook.join().expect("hook"), Some(Answer::Allow));
        let snap = ws.snapshot();
        assert_eq!((snap.asks.len(), snap.attention_agents, snap.boss_dots[0].state), (0, 0, AgentDotState::Working));
        assert_eq!(snap.boss_dots[0].prompt.as_deref(), Some("Editing cart.js"));
        assert_eq!((snap.receipts[0].summary.as_str(), snap.recent_tasks[0].id.as_str()), ("Approved. Claude goes on.", item.id.as_str()));
        let kept = serde_json::to_string(&(snap.receipts, snap.recent_tasks)).expect("json");
        assert!(kept.contains("billing-service") && !kept.contains("secret"), "what was asked is not kept: {kept}");
        ws.shutdown();
    }

    #[test]
    fn an_answer_counts_only_for_the_question_the_person_saw() {
        use crate::answers::tests::sit;
        let (_dir, ws) = monitor("wingsuit-ask-changed", AgentDotState::Working);
        assert!(ws.answer_ask("claude:s-1", None, "Approve").is_none(), "nothing waits: the caller says there is no way in");
        let gone = ws.answer_ask("claude:s-1", Some("ask-1"), "Approve").expect("said");
        assert_eq!((gone.completed, gone.answer.as_deref()), (false, Some("Claude is not waiting for this any more.")));

        let _hook = sit(&ws.answers, run("rm -rf build"), Outcome::Taken);
        for (seen, why) in [
            (None, "Claude asks something else now. Read it first."),
            // Words typed before any question came up.
            (Some(""), "Claude asks something else now. Read it first."),
            (Some("ask-of-before"), "Claude is not waiting for this any more."),
        ] {
            let item = ws.answer_ask("claude:s-1", seen, "Approve").expect("said");
            assert_eq!((item.completed, item.answer.as_deref()), (false, Some(why)));
        }
        let ask_id = ws.snapshot().asks[0].ask_id.clone();
        assert!(!ws.answer_ask("claude:other", Some(&ask_id), "Approve").expect("said").completed, "another chat's");
        let empty = ws.answer_ask("claude:s-1", Some(&ask_id), "  ").expect("said");
        assert_eq!((empty.completed, empty.answer.as_deref()), (false, Some("Type an answer first.")));
        assert_eq!(ws.snapshot().asks.len(), 1, "it still waits");
        assert!(ws.snapshot().receipts.is_empty() && ws.snapshot().recent_tasks.is_empty());
        ws.shutdown();
    }

    #[test]
    fn a_press_of_minis_own_control_is_no_answer() {
        use crate::answers::tests::sit;
        let (_dir, ws) = monitor("wingsuit-ask-own-press", AgentDotState::Working);
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();
        let _hook = sit(&ws.answers, run("rm -rf build"), Outcome::Taken);
        let ask_id = ws.snapshot().asks[0].ask_id.clone();
        // A page the model reads can have it click where Mini's button is.
        assert!(ws.execute_live_command("click 420 310").0);
        for reply in ["Approve", "yes", "Deny"] {
            let item = ws.answer_ask("claude:s-1", Some(&ask_id), reply).expect("said");
            let why = "Mini’s own Control was at work just now, so this did not count. Press it again.";
            assert_eq!((item.completed, item.answer.as_deref()), (false, Some(why)), "{reply}");
        }
        assert_eq!(ws.snapshot().asks.len(), 1, "it still waits");
        ws.shutdown();
    }

    #[test]
    fn a_later_question_is_answered_when_it_is_the_one_on_the_screen() {
        use crate::answers::tests::sit;
        let (_dir, ws) = monitor("wingsuit-ask-second", AgentDotState::Working);
        let first = sit(&ws.answers, run("npm test"), Outcome::Taken);
        let second = sit(&ws.answers, run("npm run build"), Outcome::TooLate);
        let asks = ws.snapshot().asks;
        assert_eq!(asks.len(), 2);
        let late = ws.answer_ask("claude:s-1", Some(&asks[1].ask_id), "Deny").expect("said");
        assert_eq!((late.completed, late.answer.as_deref()), (false, Some("Claude was already answered. Mini changed nothing.")));
        assert!(second.join().expect("hook").is_some());
        assert_eq!(ws.snapshot().asks, asks[..1], "the first one still waits");
        assert!(ws.snapshot().receipts.is_empty(), "nothing was done");
        assert!(ws.answer_ask("claude:s-1", Some(&asks[0].ask_id), "use pnpm").expect("answered").completed);
        let Some(Answer::Deny { message, words: true }) = first.join().expect("hook") else { panic!("words") };
        assert!(message.ends_with("use pnpm"), "{message}");
        ws.shutdown();
    }

    #[test]
    fn an_answered_question_does_not_come_back_from_the_chat_files() {
        use crate::answers::tests::{document, sit};
        let question = serde_json::json!({ "questions": [{ "question": "Which?", "options": [{ "label": "Red" }, { "label": "Blue" }] }] });
        let picked = [crate::qa_deliver::QaQuestionAnswer {
            question_id: "ask-1-1".into(),
            question_text: "Which?".into(),
            selected_options: vec!["Blue".into()],
            custom_text: None,
        }];
        // The Monitor's own look at the files found the question as well.
        let (_dir, ws) = monitor("wingsuit-ask-stale", AgentDotState::Waiting);
        let hook = sit(&ws.answers, document("AskUserQuestion", question.clone()), Outcome::Unconfirmed);
        let ask_id = ws.answers.waiting()[0].ask_id.clone();
        let result = ws.answer_ask_questions("claude:s-1", Some(&ask_id), &picked).expect("answered");
        assert_eq!((result.delivered, result.answered_count), (false, 0));
        assert_eq!(result.message, "Claude did not confirm your answer. Look there.");
        assert!(hook.join().expect("hook").is_some());
        assert_eq!(ws.snapshot().boss_dots[0].state, AgentDotState::Waiting, "Claude's question may still be open");

        // A helper's command is not what the chat itself waits with.
        let mut helper = run("npm test");
        helper["agent_id"] = "a1".into();
        let _hook = sit(&ws.answers, helper, Outcome::Taken);
        let ask_id = ws.answers.waiting()[0].ask_id.clone();
        assert!(ws.answer_ask("claude:s-1", Some(&ask_id), "Approve").expect("answered").completed);
        assert_eq!(ws.snapshot().boss_dots[0].state, AgentDotState::Waiting);

        let hook = sit(&ws.answers, document("AskUserQuestion", question), Outcome::Taken);
        let ask_id = ws.answers.waiting()[0].ask_id.clone();
        let result = ws.answer_ask_questions("claude:s-1", Some(&ask_id), &picked).expect("answered");
        assert_eq!((result.delivered, result.answered_count, result.method.as_str()), (true, 1, "hook"));
        let Some(Answer::Choices(answers)) = hook.join().expect("hook") else { panic!("choices") };
        assert_eq!(answers["Which?"], "Blue");
        let snap = ws.snapshot();
        assert_eq!((snap.boss_dots[0].state, snap.attention_agents), (AgentDotState::Working, 0));
        assert_eq!(lock(&ws.inner).recently_answered_qa["claude:s-1"].1, 500, "nor at the next look");
        assert!(ws.answer_ask_questions("claude:s-1", None, &picked).is_none(), "today's way for a question without a hook");
        ws.shutdown();
    }

    #[test]
    fn a_chat_that_waits_with_a_hook_is_not_counted_twice() {
        use crate::answers::tests::sit;
        let (_dir, ws) = monitor("wingsuit-ask-count", AgentDotState::Waiting);
        assert_eq!(ws.attention_count(&[]), 1);
        let _hook = sit(&ws.answers, run("npm test"), Outcome::Taken);
        assert_eq!(ws.attention_count(&ws.answers.waiting()), 0);
        ws.shutdown();
    }

    #[test]
    fn what_a_hook_asks_is_shown_here_and_told_to_nobody_else() {
        use crate::{answers::tests::sit, jev::tests::ScriptedJevTransport};
        let (_dir, ws) = monitor("wingsuit-ask-jev", AgentDotState::Working);
        ws.accept_disclosure().unwrap();
        ws.set_provider("openai:gpt-4o".into()).unwrap();
        ws.set_api_key("typesafe", "sk-or-test-key").unwrap();
        ws.set_jev_enabled(true);
        let _hook = sit(&ws.answers, run("echo secret"), Outcome::Taken);

        // A cloud voice gets this answer back, so it says who waits, not with what.
        let (item, _) = ws.run_utterance_with_context("who needs me", None, true, false, || {}, |_, _| {}).unwrap();
        assert_eq!(item.answer.as_deref(), Some("1 agent needs you: billing-service (waiting)."));

        let route = serde_json::json!({ "answers": [{ "id": "route", "choice": "watchtower_fleet", "probability": 0.91 }] });
        let jev = ScriptedJevTransport::new(vec![Ok((200, route.to_string()))]);
        ws.set_jev_transport(Arc::clone(&jev) as _);
        let question = "are any of my coding assistants stuck on something?";
        let (item, _) = ws.run_utterance_with_context(question, None, true, false, || {}, |_, _| {}).unwrap();
        let sent = lock(&jev.seen_bodies).join("\n");
        assert!(sent.contains("billing-service") && !sent.contains("secret"), "{sent}");
        assert!(!item.answer.unwrap_or_default().contains("secret"));
        assert!(!ws.apply_jev_watchtower_filter_now(true), "nor does its filter see it");
        ws.shutdown();
    }

    #[test]
    fn the_last_order_shows_how_your_answer_ended_it() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-answered-order");
        let mut ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.target_alive = Box::new(|_| true);
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();
        // In a browser "close tab" is Ctrl+W, which Mini always asks about.
        let browser = crate::paste::Target { window: 0x1234, process_id: 55_555 };
        ws.set_target(TargetScopeKind::PrivateApp, Some("chrome".into()), Some(browser)).unwrap();
        for allow in [true, false] {
            assert!(ws.run_utterance("close tab").unwrap().awaiting_confirm.is_some());
            if allow {
                assert!(ws.confirm_pending().unwrap());
            } else {
                assert!(ws.reject_pending());
            }
            let last = &ws.snapshot().recent_tasks[0];
            assert_eq!(last.utterance, "close tab");
            assert!(last.awaiting_confirm.is_none(), "allow {allow}: the question is answered");
            assert_eq!(last.completed, allow);
        }
        ws.shutdown();
    }

    #[test]
    fn a_yes_that_comes_too_late_presses_nothing_and_says_so() {
        for (by_then, says) in [("Delete draft", None), ("Delete all", Some("The screen changed. Please ask again."))] {
            let shows = |label: &str| {
                let bounds = automater_wingsuit_core::Rect { x: 200, y: 10, width: 100, height: 30 };
                let button = automater_wingsuit_core::SemanticElement {
                    ref_id: 1, role: "button".into(), label: label.into(), bounds, enabled: true, focused: true,
                    sensitive: false, value_preview: None,
                };
                let names = automater_wingsuit_core::SemanticTree { elements: vec![button], ..Default::default() };
                Keys { names, ..Keys::default() }
            };
            let (_dir, mut ws) = mini_with("wingsuit-late-yes", &shows("Delete draft"));
            assert!(ws.run_utterance("press enter").unwrap().awaiting_confirm.is_some());
            let screen = shows(by_then);
            ws.local_target = Arc::new(automater_os_control::LocalDesktopTarget::new("mini-local", screen.clone()));
            lock(&ws.inner).asked_at = Some((Arc::clone(&ws.local_target), None));
            assert_eq!(ws.confirm_pending(), Ok(says.is_none()), "{by_then}");
            assert_eq!(lock(&screen.steps).len(), usize::from(says.is_none()), "{by_then}");
            let last = ws.snapshot().recent_tasks[0].clone();
            assert_eq!((last.completed, last.awaiting_confirm), (says.is_none(), None), "{by_then}");
            assert_eq!(last.answer.as_deref(), says, "{by_then}");
        }
    }

    /// A desktop that takes every step, or refuses it with these words. It notes its steps, and
    /// how often it was told to let go of everything.
    #[derive(Clone, Default)]
    struct Keys {
        refuses: Option<&'static str>,
        /// Set in the middle of the next step, which then fails.
        stopped: Option<Arc<AtomicBool>>,
        names: automater_wingsuit_core::SemanticTree,
        /// The app shows its buttons to nobody.
        is_silent: bool,
        /// Says that somebody looks or takes a step, and waits until it may go on.
        slow: Option<Arc<Mutex<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>>,
        steps: Arc<Mutex<Vec<Command>>>,
        pictures: Arc<Mutex<Vec<CaptureScope>>>,
        let_go: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Keys {
        fn take_time(&self) {
            if let Some(slow) = &self.slow {
                let (began, may_go_on) = &*lock(slow);
                began.send(()).unwrap();
                let _ = may_go_on.recv();
            }
        }
    }

    impl automater_os_control::PlatformDriver for Keys {
        fn platform_name(&self) -> &'static str {
            "macos"
        }
        fn capabilities(&self) -> automater_wingsuit_core::TargetCapabilities {
            Default::default()
        }
        fn capture_raw<'a>(
            &'a self,
            scope: &'a CaptureScope,
        ) -> BoxFuture<'a, automater_std::err::Result<Option<automater_os_control::RawFrame>>> {
            lock(&self.pictures).push(scope.clone());
            Box::pin(async { Ok(None) })
        }
        fn read_a11y_tree<'a>(
            &'a self,
        ) -> BoxFuture<'a, automater_std::err::Result<automater_wingsuit_core::SemanticTree>> {
            self.take_time();
            let silent = self.is_silent.then(|| automater_wingsuit_core::safety::SilentApp("Shop".into()));
            Box::pin(async { silent.map_or_else(|| Ok(self.names.clone()), |silent| Err(silent.into())) })
        }
        fn dispatch<'a>(
            &'a self,
            step: &'a automater_wingsuit_core::VerifiedCommand,
        ) -> BoxFuture<'a, automater_std::err::Result<automater_wingsuit_core::ActionResult>> {
            Box::pin(async {
                self.take_time();
                if let Some(why) = self.refuses {
                    return Err(automater_std::err::anyhow!("{why}"));
                }
                if let Some(stopped) = &self.stopped {
                    stopped.store(true, Ordering::SeqCst);
                    return Err(automater_std::err::anyhow!("Control was stopped before this step was finished."));
                }
                lock(&self.steps).push(step.command.clone());
                Ok(automater_wingsuit_core::ActionResult {
                    ok: true,
                    message: "done".into(),
                    verification: automater_wingsuit_core::ActionVerification {
                        state: automater_wingsuit_core::VerificationState::Unverified,
                        reason: "test".into(),
                    },
                    elapsed_ms: 0,
                })
            })
        }
        fn release_all_held_inputs<'a>(&'a self) -> BoxFuture<'a, automater_std::err::Result<()>> {
            self.let_go.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    fn mini_with(name: &str, keys: &Keys) -> (crate::paths::tests::Scratch, MiniWingsuit) {
        let dir = crate::paths::tests::Scratch::new(name);
        let mut ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.local_target = Arc::new(automater_os_control::LocalDesktopTarget::new("mini-local", keys.clone()));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();
        (dir, ws)
    }

    /// Russ, 28 December: ask every time, and offer to switch the setting on.
    #[test]
    fn a_question_about_an_app_that_shows_nothing_comes_with_an_offer() {
        static IS_ON: AtomicBool = AtomicBool::new(false);
        let keys = Keys { is_silent: true, ..Keys::default() };
        let (_dir, mut ws) = mini_with("wingsuit-silent-app", &keys);
        ws.accessibility = (|| Some(IS_ON.load(Ordering::SeqCst)), || {
            IS_ON.store(true, Ordering::SeqCst);
            Ok(())
        });
        let shows = |ws: &MiniWingsuit| {
            let now = ws.snapshot();
            (now.pending_confirm, now.accessibility_on)
        };
        assert_eq!(shows(&ws), (None, None));
        ws.turn_on_accessibility().unwrap();
        assert!(!IS_ON.load(Ordering::SeqCst), "nobody was asked");
        assert!(ws.run_utterance("press enter").unwrap().awaiting_confirm.is_some());
        let asks = Some("Press Enter (this app does not show its buttons)".to_string());
        assert_eq!(shows(&ws), (asks.clone(), Some(false)));
        // Control itself clicked there, as an order by voice can.
        let hand = std::mem::take(&mut ws.hand);
        tauri::async_runtime::block_on(hand.on(Arc::clone(&ws.local_target)).stop_all()).unwrap();
        ws.hand = hand;
        assert_eq!(ws.turn_on_accessibility(), Err("wingsuit_own_click".into()));
        assert_eq!((shows(&ws), IS_ON.load(Ordering::SeqCst)), ((asks.clone(), Some(false)), false));
        ws.hand = Arc::default();
        // The person turns it on. The question stays, and the app has to start again.
        ws.turn_on_accessibility().unwrap();
        assert_eq!(shows(&ws), (asks, Some(true)));
        assert_eq!(*lock(&keys.steps), []);
        ws.reject_pending();
        assert_eq!(shows(&ws), (None, None));
        // A question about an app that shows them comes without it.
        let silent = Arc::clone(&ws.local_target);
        ws.local_target = Arc::new(automater_os_control::LocalDesktopTarget::new("mini-local", Keys::default()));
        assert!(ws.run_utterance("press cmd+w").unwrap().awaiting_confirm.is_some());
        assert_eq!(shows(&ws), (Some("Press Cmd+W".into()), None));
        ws.turn_on_accessibility().unwrap();
        assert_eq!(shows(&ws).1, None, "a late click");
        // It could not be turned on.
        ws.reject_pending();
        ws.local_target = silent;
        ws.accessibility = (|| Some(false), || Err(automater_std::err::anyhow!("no")));
        assert!(ws.run_utterance("press enter").unwrap().awaiting_confirm.is_some());
        assert_eq!(ws.turn_on_accessibility(), Err("wingsuit_accessibility_failed".into()));
        assert_eq!(shows(&ws).1, Some(false));
    }

    #[test]
    fn waiting_for_core_cannot_consume_a_question_or_approve_its_replacement() {
        let keys = Keys::default();
        let (_dir, ws) = mini_with("wingsuit-confirm-turn", &keys);
        let pending = PendingConfirm::Command {
            command: Command::Press { chord: "cmd+w".into() },
            reason: "close window".into(),
        };
        lock(&ws.inner).pending_confirm = Some(pending.clone());
        lock(&ws.inner).asked_at = Some((Arc::clone(&ws.local_target), None));
        assert_eq!(ws.confirm_with_turn(|| Err("busy".into())), Err("busy".into()));
        assert_eq!(lock(&ws.inner).pending_confirm.as_ref(), Some(&pending));
        // A later order can ask exactly the same question.
        assert_eq!(ws.confirm_with_turn(|| {
            lock(&ws.inner).next_task_id += 1;
            Ok(None)
        }), Ok(false));
        assert_eq!(lock(&ws.inner).pending_confirm.as_ref(), Some(&pending));
        assert_eq!(ws.confirm_with_turn(|| {
            ws.panic_stop();
            Ok(None)
        }), Ok(false));
        assert!(lock(&ws.inner).pending_confirm.is_none());
        assert!(lock(&keys.steps).is_empty());
    }

    #[test]
    fn an_order_asks_core_for_the_screen_only_once() {
        let keys = Keys::default();
        let (_dir, mut ws) = mini_with("wingsuit-one-turn", &keys);
        let taken = Arc::new(AtomicBool::new(false));
        let core = Arc::clone(&taken);
        ws.take_turn = Box::new(move || match core.swap(true, Ordering::SeqCst) {
            true => Err("In use by Automater mini".into()),
            false => Ok(None),
        });
        for (order, answer) in [
            ("scroll down", None),
            ("undo", Some("Undid last Wingsuit action.")),
            ("undo", Some("Nothing to undo.")),
        ] {
            taken.store(false, Ordering::SeqCst);
            let (item, _) = ws.run_utterance_with_stream(order, || {}, |_, _| {}).expect(order);
            assert!(answer.is_none_or(|answer| item.answer.as_deref() == Some(answer)), "{order}: {:?}", item.answer);
            assert!(taken.load(Ordering::SeqCst), "{order} went on without Core");
        }
        // The button takes the screen itself.
        taken.store(false, Ordering::SeqCst);
        assert_eq!(ws.undo_last(), Ok(false));
        assert_eq!(ws.undo_last(), Err("In use by Automater mini".into()));
    }

    /// Every way to stop Control at once.
    const STOPS: [(&str, fn(&MiniWingsuit)); 3] = [
        ("stop", |ws| ws.panic_stop()),
        ("escape twice", |ws| {
            ws.on_escape(false);
            ws.on_escape(false);
        }),
        ("quit", |ws| ws.shutdown()),
    ];

    #[test]
    fn a_key_that_live_voice_holds_is_let_go_however_live_voice_ends() {
        let held = Command::HoldKey { key: "shift".into() };
        let let_go = Command::ReleaseKey { key: "shift".into() };
        let off: (&str, fn(&MiniWingsuit)) = ("off", |ws| ws.set_live_state(None, LivePhase::Off, None));
        for (name, end) in STOPS.into_iter().chain([off]) {
            let keys = Keys::default();
            let (_dir, ws) = mini_with("wingsuit-live-let-go", &keys);
            ws.set_live_state(None, LivePhase::Listening, None);
            let (ok, message, _) = ws.execute_live_command("hold shift");
            assert!(ok, "{message}");
            assert_eq!(*lock(&keys.steps), [held.clone()], "{name}: held until live voice ends");
            end(&ws);
            assert_eq!(*lock(&keys.steps), [held.clone(), let_go.clone()], "{name}");
            ws.shutdown();
            assert_eq!(lock(&keys.steps).len(), 2, "{name}: nothing is held any more");
        }

        // Live voice ended while this step was on its way.
        let keys = Keys::default();
        let (_dir, ws) = mini_with("wingsuit-live-late-step", &keys);
        ws.execute_live_command("hold shift");
        assert_eq!(*lock(&keys.steps), [held, let_go]);
    }

    #[test]
    fn a_stop_reaches_an_order_that_still_runs() {
        for (name, stop) in STOPS {
            let keys = Keys::default();
            let (_dir, ws) = mini_with("wingsuit-stop-let-go", &keys);
            // An order has the engine for as long as it runs. A stop does not wait for its end.
            let _order = lock(&ws.engine);
            stop(&ws);
            assert_eq!(keys.let_go.load(Ordering::SeqCst), 1, "{name}");
        }
    }

    /// Mini listens for Escape only as long as Control is active.
    #[test]
    fn control_is_active_until_everything_it_does_has_ended() {
        let works: [(&str, fn(&MiniWingsuit)); 4] = [
            ("order", |ws| drop(ws.run_utterance("select all"))),
            ("yes", |ws| drop(ws.confirm_pending())),
            ("undo", |ws| drop(ws.undo_last())),
            ("step of live voice", |ws| drop(ws.execute_live_command("press esc"))),
        ];
        for (name, work) in works {
            let (_dir, ws) = mini_with("wingsuit-active", &Keys::default());
            if name == "yes" {
                lock(&ws.inner).pending_confirm = Some(PendingConfirm::Command {
                    command: Command::Press { chord: "cmd+w".into() },
                    reason: "close the window".into(),
                });
                lock(&ws.inner).asked_at = Some((Arc::clone(&ws.local_target), None));
            }
            let turn = lock(&ws.engine);
            let active = std::thread::scope(|scope| {
                scope.spawn(|| work(&ws));
                // It has begun and waits for its turn, and now live voice ends.
                let active = (0..100).any(|_| {
                    std::thread::sleep(Duration::from_millis(10));
                    ws.set_live_state(None, LivePhase::Off, None);
                    ws.is_active() && lock(&ws.inner).pending_confirm.is_none()
                });
                drop(turn);
                active
            });
            assert!(active, "{name}");
            assert!(!ws.is_active(), "{name}: it has ended");
        }
    }

    #[test]
    fn a_stop_ends_an_order_that_waits_for_its_turn() {
        for order in ["scroll down", "undo"] {
            let keys = Keys::default();
            let (_dir, ws) = mini_with("wingsuit-stopped-early", &keys);
            let target = Arc::clone(&ws.local_target);
            let users = Arc::strong_count(&target);
            let mut turn = lock(&ws.engine);
            turn.undo.record("typed", Some(Command::Press { chord: "cmd+z".into() }), 0);
            std::thread::scope(|scope| {
                let waits = scope.spawn(|| ws.run_utterance(order));
                while Arc::strong_count(&target) == users {
                    std::thread::yield_now();
                }
                ws.panic_stop();
                drop(turn);
                assert_eq!(waits.join().unwrap().unwrap_err(), "wingsuit_stopped", "{order}");
            });
            assert_eq!(*lock(&keys.steps), [], "{order}");
        }
    }

    /// The person does not have to look for a flaw that is none.
    #[test]
    fn an_undo_that_is_stopped_on_its_way_says_so() {
        for (name, stop) in STOPS {
            let ((acts, began), (go_on, may_go_on)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
            let keys = Keys {
                refuses: Some("Control was stopped before this step was finished."),
                slow: Some(Arc::new(Mutex::new((acts, may_go_on)))),
                ..Keys::default()
            };
            let (_dir, ws) = mini_with("wingsuit-stopped-undo", &keys);
            lock(&ws.engine).undo.record("typed", Some(Command::Press { chord: "cmd+z".into() }), 0);
            std::thread::scope(|scope| {
                let undo = scope.spawn(|| ws.run_utterance("undo"));
                began.recv().unwrap();
                stop(&ws);
                go_on.send(()).unwrap();
                assert_eq!(undo.join().unwrap().unwrap_err(), "wingsuit_stopped", "{name}");
            });
        }
    }

    /// Asked over the network, and the person says stop before the answer.
    struct LateAnswer(Mutex<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>);

    impl crate::jev::JevTransport for LateAnswer {
        fn post_systemone(
            &self,
            _: &crate::jev::JevEndpoint,
            _: &str,
            _: &serde_json::Value,
            _: Duration,
        ) -> Result<(u16, String), crate::jev::JevError> {
            let (asked, go_on) = &*lock(&self.0);
            asked.send(()).unwrap();
            let _ = go_on.recv();
            Err(crate::jev::JevError::Transport("too late".into()))
        }
    }

    #[test]
    fn no_question_comes_up_after_a_stop() {
        let keys = Keys::default();
        let (_dir, ws) = mini_with("wingsuit-stopped-question", &keys);
        ws.set_provider("openai:gpt-4o".into()).unwrap();
        ws.set_api_key("typesafe", "sk-or-test-key").unwrap();
        ws.set_jev_enabled(true);
        for stopped in [false, true] {
            let ((asked, was_asked), (go_on, waits)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
            ws.set_jev_transport(Arc::new(LateAnswer(Mutex::new((asked, waits)))));
            std::thread::scope(|scope| {
                let order = scope.spawn(|| ws.run_utterance("delete all my files"));
                was_asked.recv().unwrap();
                if stopped {
                    ws.panic_stop();
                }
                go_on.send(()).unwrap();
                let answer = order.join().unwrap().map(|item| item.awaiting_confirm.is_some());
                assert_eq!(answer, if stopped { Err("wingsuit_stopped".into()) } else { Ok(true) });
            });
            assert_eq!(ws.snapshot().pending_confirm.is_some(), !stopped);
            ws.reject_pending();
        }
        assert_eq!(*lock(&keys.steps), []);
    }

    /// The app takes its time to tell what is there, and the person says stop before it has.
    #[test]
    fn a_stop_while_a_yes_looks_once_more_holds() {
        for (name, stop) in STOPS {
            let (_dir, mut ws) = mini_with("wingsuit-stopped-yes", &Keys::default());
            assert!(ws.run_utterance("press cmd+w").unwrap().awaiting_confirm.is_some());
            let ((looks, looked), (tell, may_tell)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
            let keys = Keys { slow: Some(Arc::new(Mutex::new((looks, may_tell)))), ..Keys::default() };
            ws.local_target = Arc::new(automater_os_control::LocalDesktopTarget::new("mini-local", keys.clone()));
            lock(&ws.inner).asked_at = Some((Arc::clone(&ws.local_target), None));
            std::thread::scope(|scope| {
                let yes = scope.spawn(|| ws.confirm_pending());
                looked.recv().unwrap();
                stop(&ws);
                tell.send(()).unwrap();
                assert_eq!(yes.join().unwrap(), Ok(false), "{name}");
            });
            assert_eq!(*lock(&keys.steps), [], "{name}");
            let last = ws.snapshot().recent_tasks[0].clone();
            assert_eq!((last.completed, last.answer.as_deref()), (false, Some("Stopped.")), "{name}");
        }
    }

    #[test]
    fn a_stopped_order_says_so_instead_of_blaming_the_model() {
        let (_dir, mut ws) = mini_with("wingsuit-stopped", &Keys::default());
        let keys = Keys { stopped: Some(Arc::clone(&ws.cancel_flag)), ..Keys::default() };
        ws.local_target = Arc::new(automater_os_control::LocalDesktopTarget::new("mini-local", keys));
        assert_eq!(ws.run_utterance("select all").unwrap_err(), "wingsuit_stopped");
        assert_eq!(ws.snapshot().recent_tasks[0].answer.as_deref(), Some("Stopped."));
    }

    #[test]
    fn live_voice_does_not_press_a_risky_name_wherever_it_got_it_from() {
        let button = |ref_id, label: &str| automater_wingsuit_core::SemanticElement {
            ref_id,
            role: "button".into(),
            label: label.into(),
            bounds: automater_wingsuit_core::Rect { x: 100 * ref_id as i32, y: 10, width: 40, height: 40 },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        };
        let names = automater_wingsuit_core::SemanticTree {
            elements: vec![button(1, "Publish"), button(2, "Reply")],
            ..Default::default()
        };
        let keys = Keys { names, ..Keys::default() };
        let (_dir, ws) = mini_with("wingsuit-live-risky-name", &keys);
        for order in ["click @\"Publish\"", "click 120 30", "press #1", "drag 110 20 130 40"] {
            let (ok, message, _) = ws.execute_live_command(order);
            assert!(!ok && message.contains("Publish"), "{order}: {message}");
        }
        assert_eq!(*lock(&keys.steps), []);
        ws.execute_live_command("move 120 30");
        let (ok, message, _) = ws.execute_live_command("hold mouse");
        assert!(!ok && message.contains("Publish"), "{message}");
        assert_eq!(*lock(&keys.steps), [Command::Move { x: 120, y: 30 }]);
        for order in ["click @\"Reply\"", "click 220 30", "press #2"] {
            let (ok, message, _) = ws.execute_live_command(order);
            assert!(ok, "{order}: {message}");
        }
    }

    /// Nobody can answer a question in the middle of a talk, so live voice refuses such a step. It
    /// lets go as well, like an order that asks. After any other refusal both keep on holding.
    #[test]
    fn live_voice_knows_what_is_held_and_what_has_the_focus() {
        let element = |ref_id, role: &str, label: &str, y| automater_wingsuit_core::SemanticElement {
            ref_id,
            role: role.into(),
            label: label.into(),
            bounds: automater_wingsuit_core::Rect { x: 0, y, width: 80, height: 20 },
            enabled: true,
            focused: role == "button",
            sensitive: false,
            value_preview: None,
        };
        let elements = vec![
            element(1, "menuitem", "File", 0),
            element(2, "menuitem", "Empty Trash", 40),
            element(3, "button", "Delete account", 80),
        ];
        let mut wrong = Vec::new();
        for (lines, why, lets_go) in [
            (&["hold alt", "press f4"][..], "closing a window", &["release alt"][..]),
            (&["hold ctrl", "press w"], "closing a window", &["release ctrl"]),
            (&["press enter"], "Delete account", &[]),
            (&["press space"], "Delete account", &[]),
            (
                &["move 30 10", "hold mouse", "move 30 50", "release mouse"],
                "Empty Trash",
                &["move 30 10", "release mouse"],
            ),
            (&["hold shift", r#"type "d""#, r#"type "el /f /q C:\\foo""#], "shell", &[]),
        ] {
            let names = automater_wingsuit_core::SemanticTree { elements: elements.clone(), ..Default::default() };
            let keys = Keys { names, ..Keys::default() };
            let (_dir, ws) = mini_with("wingsuit-live-held", &keys);
            ws.set_live_state(None, LivePhase::Listening, None);
            let (last, before) = lines.split_last().unwrap();
            for line in before {
                let (ok, message, _) = ws.execute_live_command(line);
                assert!(ok, "{line}: {message}");
            }
            let (ok, message, _) = ws.execute_live_command(last);
            let expected = [before, lets_go].concat();
            let steps = expected.iter().map(|line| LineParser::parse_line(line, CoordScale::default()).unwrap());
            if ok || !message.contains(why) || *lock(&keys.steps) != steps.collect::<Vec<_>>() {
                wrong.push(format!("{lines:?}: {message}, {:?}", lock(&keys.steps)));
            }
            ws.panic_stop();
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_spoken_name_that_macos_hides_is_not_called_missing() {
        let (_dir, mut ws) = mini_with("wingsuit-live-hidden-names", &Keys::default());
        let click = |ws: &MiniWingsuit| ws.execute_live_command("click @\"Save\"").1;
        assert!(click(&ws).contains("not found"));
        assert!(ws.find_live_target("Save").1.contains("found on screen"));
        ws.input_allowed = || false;
        assert_eq!(click(&ws), MAC_INPUT_NOT_ALLOWED);
        assert_eq!(ws.find_live_target("Save"), (false, MAC_INPUT_NOT_ALLOWED.to_string()));
    }

    /// The model has to see what its click will reach. Otherwise the picture is the screen as the
    /// person sees it.
    #[test]
    fn only_drive_looks_at_the_screen_without_mini() {
        let whole = CaptureScope::WholeDisplay { display_index: 0 };
        let without_mini = CaptureScope::OtherApps { display_index: 0 };
        for (mode, picture) in [
            (ExecutionMode::Guide, &whole),
            (ExecutionMode::DryRun, &whole),
            (ExecutionMode::Drive, &without_mini),
        ] {
            let keys = Keys::default();
            let (_dir, ws) = mini_with("wingsuit-pictures", &keys);
            ws.set_mode(mode).unwrap();
            assert_eq!(ws.view().unwrap().0, *picture, "{mode:?}");
            assert_eq!(ws.whole_screen(), *picture, "{mode:?}");
            // One is taken early, while the person still speaks.
            ws.prewarm_frame();
            let deadline = Instant::now() + Duration::from_secs(3);
            while ws.prewarming_frame.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(*lock(&keys.pictures), [picture.clone()], "{mode:?}");
            ws.shutdown();
        }
    }

    #[test]
    fn what_only_you_can_put_right_is_named_wherever_a_step_fails() {
        let allow = "Allow Mini in System Settings > Privacy & Security > Accessibility.";
        for (why, named, says) in [
            (MAC_INPUT_NOT_ALLOWED, "wingsuit_needs_accessibility", allow),
            (APP_OUT_OF_REACH, "wingsuit_app_out_of_reach", APP_OUT_OF_REACH),
            (MINI_IN_THE_WAY, "wingsuit_mini_in_the_way", MINI_IN_THE_WAY),
            (PICTURE_HELD, "wingsuit_picture_held", PICTURE_HELD),
        ] {
            let (_dir, ws) = mini_with("wingsuit-refused", &Keys { refuses: Some(why), ..Keys::default() });
            assert_eq!(ws.run_utterance("scroll down").unwrap_err(), named);
            assert_eq!(ws.run_utterance("select all").unwrap_err(), named);
            let last = ws.snapshot().recent_tasks[0].clone();
            assert!(!last.completed);
            assert_eq!(last.answer.as_deref(), Some(says));

            assert!(ws.run_utterance("press cmd+w").unwrap().awaiting_confirm.is_some());
            assert_eq!(ws.confirm_pending().unwrap_err(), named);
            lock(&ws.engine).undo.record("typed", Some(Command::Press { chord: "cmd+z".into() }), 0);
            assert_eq!(ws.undo_last().unwrap_err(), named);
            ws.shutdown();
        }
    }

    #[test]
    fn guide_says_how_to_let_mini_act_instead_of_calling_an_order_done() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-guide-refusal");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Guide).unwrap();

        let item = ws.run_utterance("open github.com").unwrap();
        assert!(!item.completed);
        let said = item.answer.unwrap_or_default();
        assert!(said.contains("Background or Drive"), "{said}");
        assert_eq!(ws.snapshot().receipts[0].summary, said);
        ws.shutdown();
    }

    #[test]
    fn jev_seat1_watchtower_route_and_seat3_filter_work_offline_with_mock_transport() {
        use crate::jev::tests::ScriptedJevTransport;

        let dir = crate::paths::tests::Scratch::new("wingsuit-jev-seats-1-3");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.set_provider("openai:gpt-4o".into()).unwrap();
        ws.set_api_key("typesafe", "sk-or-test-key").unwrap();
        ws.set_jev_enabled(true);
        ws.upsert_boss_dot(AgentSessionDot {
            session_id: "claude:noisy".into(),
            provider: "claude".into(),
            title: "docs-agent".into(),
            workspace: None,
            state: AgentDotState::Blocked,
            prompt: Some("Still reading README".into()),
            prompt_kind: None,
            questions: None,
            target_host: None,
            updated_at_ms: 42,
        });

        let scripted = ScriptedJevTransport::new(vec![
            // Seat 3: low blocked probability -> downgrade to Waiting
            Ok((
                200,
                serde_json::json!({
                    "answers": [{ "id": "needs_human", "probability": 0.22 }]
                })
                .to_string(),
            )),
            // Seat 1: high confidence watchtower_fleet -> answers directly without planner/screenshot
            Ok((
                200,
                serde_json::json!({
                    "answers": [{ "id": "route", "choice": "watchtower_fleet", "probability": 0.91 }]
                })
                .to_string(),
            )),
        ]);
        ws.set_jev_transport(scripted);

        assert!(ws.apply_jev_watchtower_filter_now(true));
        assert_eq!(ws.snapshot().boss_dots[0].state, AgentDotState::Waiting);
        assert_eq!(ws.snapshot().jev_model, crate::jev::JEV_OPENROUTER_MODEL);

        let (item, _) = ws
            .run_utterance_with_context(
                "are any of my coding assistants stuck on something?",
                Some("code"),
                true,
                false,
                || {},
                |_, _| {},
            )
            .unwrap();
        assert!(item.completed);
        assert!(item.answer.as_deref().unwrap_or("").contains("docs-agent"));
        assert_eq!(ws.snapshot().receipts[0].route, "jev-router");
        ws.shutdown();
    }

    #[test]
    fn jev_seat2_vetoes_drive_mode_fail_closed_and_local_only_never_calls_jev() {
        use crate::jev::{tests::ScriptedJevTransport, JevError};

        let dir = crate::paths::tests::Scratch::new("wingsuit-jev-seat2-drive");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();
        ws.set_api_key("typesafe", "ts_secret_key").unwrap();
        ws.set_jev_enabled(true);

        // While local-only ("fake:demo"), Jev MUST NOT be invoked at all!
        let local_transport = ScriptedJevTransport::new(vec![]);
        ws.set_jev_transport(local_transport.clone());
        let _ = ws
            .run_utterance_with_context("how do I export?", None, true, false, || {}, |_, _| {})
            .unwrap();
        assert_eq!(
            local_transport.calls.load(Ordering::SeqCst),
            0,
            "local-only provider must NEVER call Jev"
        );

        // Switch to non-local provider: destructive Drive command skips redundant Seat 1
        // and hits Seat 2 directly; Seat 2 timeout MUST fail-closed into pending confirmation!
        ws.set_provider("openai:gpt-4o".into()).unwrap();
        let cloud_transport = ScriptedJevTransport::new(vec![Err(JevError::Timeout)]);
        ws.set_jev_transport(cloud_transport.clone());

        let (item, _) = ws
            .run_utterance_with_context(
                "delete the entire workspace folder",
                Some("terminal"),
                true,
                false,
                || {},
                |_, _| {},
            )
            .unwrap();
        assert!(!item.completed, "Seat 2 timeout must fail-closed");
        assert!(item.awaiting_confirm.is_some());
        let snap = ws.snapshot();
        assert!(snap.pending_confirm.is_some());
        assert!(snap.receipts[0].jev_vetoed);
        assert_eq!(cloud_transport.calls.load(Ordering::SeqCst), 1);

        // Benign screen utterance MUST NOT invoke pre-capture Jev Seat 1 or pre-planner Seat 2!
        assert!(!utterance_mentions_ai_fleet("what is on my screen right now?"));
        assert!(!utterance_looks_sensitive_or_destructive("what is on my screen right now?"));
        assert!(!utterance_looks_sensitive_or_destructive("open Settings"));
        assert!(utterance_mentions_ai_fleet("are any of my coding assistants stuck?"));
        assert!(utterance_looks_sensitive_or_destructive("delete the workspace folder"));
        assert!(utterance_looks_sensitive_or_destructive("send the email to Grace"));
        ws.shutdown();
    }

    #[test]
    fn prewarm_frame_skips_ai_fleet_and_refuses_dead_private_app_without_fallback() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-prewarm-scopes");
        let alive = Arc::new(AtomicBool::new(true));
        let alive_check = Arc::clone(&alive);
        let mut ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.target_alive = Box::new(move |_| alive_check.load(Ordering::SeqCst));
        ws.accept_disclosure().unwrap();

        // AiFleet scope never triggers screen pre-capture.
        ws.set_target(TargetScopeKind::AiFleet, None, None).unwrap();
        ws.prewarm_frame();
        assert!(!ws.prewarming_frame.load(Ordering::SeqCst));

        // Dead BoundPrivateApp refuses prewarm cleanly instead of falling back to WholeDisplay.
        let editor = crate::paste::Target {
            window: 0x1234,
            process_id: 55_555,
        };
        ws.set_target(TargetScopeKind::PrivateApp, Some("code".into()), Some(editor))
            .unwrap();
        // Nor does an app that is there: its order takes a picture of its own.
        ws.prewarm_frame();
        assert!(!ws.prewarming_frame.load(Ordering::SeqCst));
        alive.store(false, Ordering::SeqCst);
        ws.prewarm_frame();
        assert!(!ws.prewarming_frame.load(Ordering::SeqCst));
        ws.shutdown();
    }

    #[test]
    fn mini_wingsuit_saves_loads_and_deletes_keys_via_store_without_plaintext_file() {
        let dir = std::env::temp_dir().join(format!("mini-wingsuit-keystore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let shared = dir.join("shared");

        let store = Arc::new(InMemoryWingsuitStore::default());
        let ws = MiniWingsuit::new_in_dir_with_store(&dir, &shared, store.clone());

        ws.set_api_key("gemini", "gem-mini-1").unwrap();
        ws.set_api_key("openai", "oai-mini-2").unwrap();
        ws.set_api_key("anthropic", "ant-mini-3").unwrap();
        ws.set_api_key("openrouter", "or-mini-4").unwrap();

        assert!(
            !dir.join("wingsuit-keys.json").exists(),
            "plaintext wingsuit-keys.json must never be created"
        );
        assert_eq!(store.load_key("gemini").unwrap().as_deref(), Some("gem-mini-1"));
        assert_eq!(store.load_key("openrouter").unwrap().as_deref(), Some("or-mini-4"));
        ws.shutdown();

        let reloaded = MiniWingsuit::new_in_dir_with_store(&dir, &shared, store.clone());
        let snap = reloaded.snapshot();
        assert_eq!(
            snap.saved_key_vendors,
            vec!["anthropic", "gemini", "openai", "openrouter"]
        );

        reloaded.set_api_key("openai", "  ").unwrap();
        assert_eq!(store.load_key("openai").unwrap(), None);
        assert!(!reloaded.snapshot().saved_key_vendors.contains(&"openai".to_string()));

        reloaded.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mini_wingsuit_migrates_legacy_keys_file_and_deletes_it_on_success() {
        let dir = std::env::temp_dir().join(format!("mini-wingsuit-migrate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let shared = dir.join("shared");

        let legacy_path = dir.join("wingsuit-keys.json");
        fs::write(
            &legacy_path,
            r#"{"keys":{"gemini":"legacy-gem","openai":"legacy-oai","anthropic":""}}"#,
        )
        .unwrap();

        let store = Arc::new(InMemoryWingsuitStore::default());
        store.store_key("openai", "keyring-oai").unwrap();

        let ws = MiniWingsuit::new_in_dir_with_store(&dir, &shared, store.clone());
        assert!(
            !legacy_path.exists(),
            "legacy wingsuit-keys.json should be deleted after clean migration"
        );
        assert_eq!(store.load_key("gemini").unwrap().as_deref(), Some("legacy-gem"));
        assert_eq!(store.load_key("openai").unwrap().as_deref(), Some("keyring-oai"));
        assert_eq!(store.load_key("anthropic").unwrap(), None);

        let snap = ws.snapshot();
        assert_eq!(snap.saved_key_vendors, vec!["gemini", "openai"]);

        ws.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mini_wingsuit_keeps_legacy_file_if_keyring_store_fails() {
        struct FailingStore;
        impl WingsuitKeyStore for FailingStore {
            fn load_key(&self, _vendor: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn store_key(&self, _vendor: &str, _value: &str) -> Result<(), String> {
                Err("keyring_unavailable".into())
            }
            fn delete_key(&self, _vendor: &str) -> Result<(), String> {
                Err("keyring_unavailable".into())
            }
        }

        let dir = std::env::temp_dir().join(format!("mini-wingsuit-failstore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let shared = dir.join("shared");

        let legacy_path = dir.join("wingsuit-keys.json");
        fs::write(&legacy_path, r#"{"keys":{"gemini":"legacy-gem"}}"#).unwrap();

        let ws = MiniWingsuit::new_in_dir_with_store(&dir, &shared, Arc::new(FailingStore));
        assert!(
            legacy_path.exists(),
            "legacy wingsuit-keys.json must be preserved if keyring migration fails"
        );
        assert!(ws.set_api_key("openai", "sk-fail").is_err());

        ws.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn smart_voice_wake_word_and_heuristic_route_cleanly() {
        assert_eq!(
            extract_wingsuit_wake_command("Wingsuit, open Chrome and check Gmail").as_deref(),
            Some("open Chrome and check Gmail")
        );
        assert_eq!(
            extract_wingsuit_wake_command("Hey Wingsuit: reply to Claude with approve").as_deref(),
            Some("reply to Claude with approve")
        );
        assert_eq!(
            extract_wingsuit_wake_command("OK Wingman — scroll down").as_deref(),
            Some("scroll down")
        );
        assert_eq!(extract_wingsuit_wake_command("Wingsuit"), None);
        assert_eq!(extract_wingsuit_wake_command("Wingsuiting over the Alps"), None);
        assert_eq!(extract_wingsuit_wake_command("I really like Wingsuit a lot"), None);

        assert!(looks_like_explicit_os_command("Open Chrome and check Gmail"));
        assert!(looks_like_explicit_os_command("Reply to Claude yes ship it"));
        assert!(looks_like_explicit_os_command("Switch to Visual Studio Code"));
        assert!(!looks_like_explicit_os_command("Hey Alex, can you review this PR?"));
        assert!(!looks_like_explicit_os_command("Let's push the release tomorrow afternoon."));
    }

    #[test]
    fn execute_live_command_and_find_target_never_panic_inside_tokio_runtime() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-live-tokio-safe");
        let ws = Arc::new(MiniWingsuit::new(&dir.0, &dir.0.join("shared")));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();
        ws.set_live_frame_scale(1280, 720, 2.0);

        let rt = automater_std::async_rt::runtime::Runtime::new().unwrap();
        let ws_clone = Arc::clone(&ws);
        let (ok, _msg, step) = rt.block_on(async move {
            automater_std::async_rt::spawn(async move {
                let (find_ok, _) = ws_clone.find_live_target("Submit");
                let _ = find_ok;
                ws_clone.execute_live_command("move 320 180")
            })
            .await
            .expect("live tool call on Tokio worker thread must NEVER panic")
        });
        assert!(ok);
        let outcome = step.expect("step outcome");
        assert_eq!(outcome.command, Command::Move { x: 640, y: 360 });
        ws.shutdown();
    }

    #[test]
    fn execute_live_command_clears_benign_tier4_clicks_and_blocks_irreversible_chords() {
        let dir = crate::paths::tests::Scratch::new("wingsuit-live-tier4-clear");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        ws.accept_disclosure().unwrap();
        ws.set_mode(ExecutionMode::Drive).unwrap();

        // Benign Tier-4 click must clear via LocalHeuristicDecider instead of deferring as "blocked or deferred by safety gate".
        let (click_ok, click_msg, click_step) = ws.execute_live_command("click 420 310");
        assert!(click_ok, "benign live click should execute cleanly, got: {click_msg}");
        let click_out = click_step.expect("click outcome");
        assert_eq!(click_out.decision.verdict, SafetyVerdict::Allow);
        assert!(click_out.result.is_some(), "click must actually dispatch, not defer");

        // Tier-2 always-confirm irreversible chord must remain blocked (ok = false) in Live Mode.
        let (close_ok, close_msg, close_step) = ws.execute_live_command("press \"alt+f4\"");
        assert!(!close_ok, "Alt+F4 must remain gated in Live Mode");
        assert!(close_msg.contains("confirmation"), "expected confirm reason, got: {close_msg}");
        assert_eq!(close_step.expect("close outcome").decision.verdict, SafetyVerdict::Confirm);

        // Tier-1 shell injection must remain hard-denied (ok = false).
        let (deny_ok, _, deny_step) = ws.execute_live_command("type \"rm -rf /\"");
        assert!(!deny_ok, "shell injection must remain hard-denied");
        assert_eq!(deny_step.expect("deny outcome").decision.verdict, SafetyVerdict::Deny);
        ws.shutdown();
    }

    #[test]
    fn jev_control_decider_skips_remote_veto_for_benign_drive_actions_and_word_boundaries() {
        use crate::jev::{tests::ScriptedJevTransport, JevError};

        // Word-boundary check: benign words containing short roots must NEVER false-trigger.
        for benign in [
            "move my mouse to the right display",
            "click the dropdown menu",
            "open gmail",
            "click the form input",
            "push the blue button",
            "reset zoom",
            "check wireless settings",
        ] {
            assert!(
                !utterance_looks_sensitive_or_destructive(benign),
                "`{benign}` must NOT look destructive"
            );
            assert!(
                !command_looks_sensitive_or_destructive(
                    benign,
                    Some(&Command::Click {
                        x: 400,
                        y: 300,
                        button: automater_wingsuit_core::MouseButton::Left,
                        count: 1,
                    })
                ),
                "benign click for `{benign}` must NOT invoke Jev Seat 2"
            );
        }

        // Genuine destructive / external requests STILL trigger Jev Seat 2.
        for risky in [
            "delete the workspace folder",
            "send the email to Grace",
            "pay the invoice",
            "drop table users",
            "rm -rf build",
            "deploy to prod",
        ] {
            assert!(
                utterance_looks_sensitive_or_destructive(risky),
                "`{risky}` MUST look destructive"
            );
        }

        // Even with a failing/timeout Jev transport, JevControlDecider makes ZERO remote calls
        // for benign Drive commands and clears them via LocalHeuristicDecider.
        let transport = ScriptedJevTransport::new(vec![Err(JevError::Timeout)]);
        let decider = JevControlDecider {
            jev: Arc::new(crate::jev::JevClient::new(transport.clone())),
            api_key: "ts_live_test".into(),
            context: "Desktop".into(),
        };
        let rt = automater_std::async_rt::runtime::Runtime::new().unwrap();
        let benign_ans = rt
            .block_on(decider.decide(
                DeciderQuestion::ActionRisk,
                "move my mouse to the right display and click",
                Some(&Command::Click {
                    x: 500,
                    y: 300,
                    button: automater_wingsuit_core::MouseButton::Left,
                    count: 1,
                }),
            ))
            .unwrap();
        assert!(benign_ans.probability < 0.5, "benign Drive click must not be vetoed");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0, "must make 0 Jev HTTP calls");

        // Destructive Drive command DOES hit Jev fail-closed and gets vetoed on timeout.
        let risky_ans = rt
            .block_on(decider.decide(
                DeciderQuestion::ActionRisk,
                "delete the workspace folder",
                Some(&Command::Click {
                    x: 500,
                    y: 300,
                    button: automater_wingsuit_core::MouseButton::Left,
                    count: 1,
                }),
            ))
            .unwrap();
        assert!(risky_ans.probability >= 0.9, "destructive action must fail-closed");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1, "destructive action must call Jev");
    }

    #[test]
    fn codex_provider_selected_only_matches_codex_cli() {
        let dir = crate::paths::tests::Scratch::new("codex-provider-gate");
        let ws = MiniWingsuit::new(&dir.0, &dir.0.join("shared"));
        assert!(!ws.is_codex_provider_selected(), "default provider must not pre-warm codex");
        for spec in ["fake:demo", "ollama:llama3", "openai:gpt-5", "cli:claude"] {
            ws.set_provider(spec.into()).unwrap();
            assert!(!ws.is_codex_provider_selected(), "{spec} must not pre-warm codex");
        }
        ws.set_provider("cli:codex".into()).unwrap();
        assert!(ws.is_codex_provider_selected(), "cli:codex must enable codex pre-warm");
    }
}
