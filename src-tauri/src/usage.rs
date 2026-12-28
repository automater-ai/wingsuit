// SPDX-License-Identifier: MPL-2.0
//! Plan-usage readings for the providers the user picks, up to `MAX_USAGE_PROVIDERS`.
//!
//! Lite's redacted snapshot in the shared state dir wins while it is at most
//! 15 minutes old. Otherwise Mini makes one honestly identified GET per pick
//! to that provider's own host. Tokens are read from the local sign-in file
//! and sent only on that request: never refreshed, written, logged or copied.

use crate::paths::Os;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fmt,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use automater_std::time::{format_description::well_known::Rfc3339, OffsetDateTime};

const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(15 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(10 * 60);
const BACKOFF_FIRST: Duration = Duration::from_secs(20 * 60);
const BACKOFF_NEXT: Duration = Duration::from_secs(60 * 60);
/// Longest server-requested wait Mini honours; a bigger Retry-After is cut to this.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(6 * 60 * 60);
const KIMI_USAGE_URL: &str = "https://api.kimi.com/coding/v1/usages";
const KIMI_USAGE_FALLBACK_URL: &str = "https://api.kimi.com/coding/v1/usage";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const KIMI_SESSION_WINDOW_MINUTES: f64 = 300.0;
const FUTURE_SLACK: Duration = Duration::from_secs(60);

pub const MAX_USAGE_PROVIDERS: usize = 6;
const MAX_METADATA_CHARS: usize = 64;

const CANONICAL_USAGE_ORDER: [UsageProviderId; 7] = [
    UsageProviderId::Claude,
    UsageProviderId::Codex,
    UsageProviderId::Kimi,
    UsageProviderId::Grok,
    UsageProviderId::GrokBot,
    UsageProviderId::Antigravity,
    UsageProviderId::Zai,
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageProviderId {
    Claude,
    Codex,
    Kimi,
    Zai,
    Grok,
    #[serde(rename = "grok-bot")]
    GrokBot,
    #[serde(rename = "antigravity")]
    Antigravity,
}

impl UsageProviderId {
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Kimi => "Kimi",
            Self::Zai => "Z.ai",
            Self::Grok => "Grok",
            Self::GrokBot => "Grok Bot",
            Self::Antigravity => "AGY",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "kimi" => Some(Self::Kimi),
            "zai" => Some(Self::Zai),
            "grok" => Some(Self::Grok),
            "grok-bot" | "grok_bot" => Some(Self::GrokBot),
            "antigravity" | "agy" => Some(Self::Antigravity),
            _ => None,
        }
    }

    fn is_lite_only(self) -> bool {
        matches!(self, Self::Zai | Self::Grok | Self::GrokBot | Self::Antigravity)
    }
}

fn sanitize_metadata(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_METADATA_CHARS).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsageState {
    Ok,
    Signin,
    #[serde(rename = "needs-lite")]
    NeedsLite,
    Unavailable,
    Error,
    Checking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageSource {
    Mini,
    Lite,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReading {
    pub provider: UsageProviderId,
    pub label: String,
    pub source: UsageSource,
    pub state: UsageState,
    pub windows: Vec<UsageWindow>,
    pub checked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_masked: Option<String>,
    /// The provider asked Mini to wait (Retry-After): no request to it before
    /// this. Host-side only; the page never sees it.
    #[serde(skip)]
    pub retry_until: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAvailable {
    pub provider: UsageProviderId,
    pub label: String,
    pub signed_in: bool,
    pub needs_lite: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiniUsage {
    pub available: Vec<UsageAvailable>,
    pub readings: Vec<UsageReading>,
    pub lite_running: bool,
}

const RING_CACHE: &str = "usage-rings.json";

/// Only typed plan data crosses the process boundary. In particular, never
/// forward arbitrary account labels or the list of detected sign-ins.
fn public_ring(reading: &UsageReading) -> UsageReading {
    let timestamp = |raw: &str| OffsetDateTime::parse(raw, &Rfc3339).ok()?.format(&Rfc3339).ok();
    let windows = ["five_hour", "weekly"].into_iter().filter_map(|id| {
        let w = reading.windows.iter().find(|w| w.id == id)?;
        Some(UsageWindow {
            id: id.into(),
            label: if id == "weekly" { "Weekly" } else { "5-hour" }.into(),
            used_percent: clamp_percent(w.used_percent),
            resets_at: w.resets_at.as_deref().and_then(timestamp),
        })
    }).collect();
    UsageReading {
        provider: reading.provider,
        label: reading.provider.label().into(),
        source: reading.source,
        state: reading.state,
        windows,
        checked_at: reading.checked_at.as_deref().and_then(timestamp),
        plan: None,
        email_masked: None,
        retry_until: None,
    }
}

/// Written only by the Mini app, under the poller lock. A cache failure must
/// never interrupt a ring refresh or a settings change.
pub fn cache_rings(dir: &Path, readings: &[UsageReading]) {
    let path = dir.join(RING_CACHE);
    if readings.is_empty() {
        let _ = fs::remove_file(path);
        return;
    }
    let rings: Vec<_> = readings.iter().take(MAX_USAGE_PROVIDERS).map(public_ring).collect();
    if crate::settings::write_json(&path, &rings).is_err() {
        let _ = fs::remove_file(path);
    }
}

pub fn mcp_snapshot() -> Value {
    let Some(dir) = crate::paths::mini_data_dir(Os::current(), crate::paths::process_env) else {
        return serde_json::json!({"readings": [], "hint": "Mini's settings directory is unavailable."});
    };
    ring_snapshot(&dir, SystemTime::now())
}

/// Recheck settings on every call, including when a long-running client has
/// stayed connected across a provider change. Never initiate a usage probe.
fn ring_snapshot(dir: &Path, now: SystemTime) -> Value {
    let picks = crate::settings::load(&crate::settings::settings_path(dir)).usage_providers;
    if picks.is_empty() {
        return serde_json::json!({
            "readings": [],
            "hint": "Select up to six providers in Mini Settings under Appearance → Usage on the strip."
        });
    }
    let cached: Vec<UsageReading> = fs::read(dir.join(RING_CACHE)).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
    let readings: Vec<Value> = picks.into_iter().map(|provider| {
        let Some(row) = cached.iter().find(|r| r.provider == provider) else {
            return serde_json::json!({"provider": provider, "state": "pending", "windows": []});
        };
        let mut ring = public_ring(row);
        let current = ring.checked_at.as_deref()
            .and_then(|raw| OffsetDateTime::parse(raw, &Rfc3339).ok())
            .is_some_and(|checked| fresh(checked.into(), now, SNAPSHOT_MAX_AGE));
        if !current || ring.state != UsageState::Ok {
            ring.windows.clear();
        }
        let mut result = serde_json::json!(ring);
        if !current {
            result["state"] = Value::from("stale");
        }
        result
    }).collect();
    let mut result = serde_json::json!({"readings": readings});
    if readings.iter().any(|r| r["state"] == "pending" || r["state"] == "stale") {
        result["hint"] = Value::from("Open Mini to refresh the selected usage rings.");
    }
    result
}

/// Keep at most six unique picks, in the order given.
pub fn sanitize_usage_providers(ids: impl IntoIterator<Item = UsageProviderId>) -> Vec<UsageProviderId> {
    let mut out = Vec::new();
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
        if out.len() == MAX_USAGE_PROVIDERS {
            break;
        }
    }
    out
}

pub fn user_agent(version: &str) -> String {
    format!("AutomaterMini/{version} (+https://automater.ai/mini)")
}

pub struct HttpReply {
    pub status: u16,
    pub body: String,
    /// The reply's Retry-After, when it gave one in seconds.
    pub retry_after: Option<Duration>,
}

/// Retry-After in seconds, capped at six hours. The HTTP-date form is not
/// read: those replies fall back to Mini's own backoff.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds = value.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER))
}

pub trait UsageHttp: Send + Sync {
    fn get(&self, url: &str, headers: &[(&str, String)]) -> Result<HttpReply, String>;
}

/// Used by test hosts: never touches the network.
pub struct NoHttp;

impl UsageHttp for NoHttp {
    fn get(&self, _url: &str, _headers: &[(&str, String)]) -> Result<HttpReply, String> {
        Err("no_http".into())
    }
}

pub struct ReqwestHttp {
    client: automater_std::http::blocking::Client,
}

impl ReqwestHttp {
    pub fn new() -> Self {
        let client = automater_std::http::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| automater_std::http::blocking::Client::new());
        Self { client }
    }
}

impl UsageHttp for ReqwestHttp {
    fn get(&self, url: &str, headers: &[(&str, String)]) -> Result<HttpReply, String> {
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(*name, value.clone());
        }
        let response = request.send().map_err(|_| "usage_request_failed".to_string())?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(automater_std::http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        let body = response.text().map_err(|_| "usage_request_failed".to_string())?;
        Ok(HttpReply { status, body, retry_after })
    }
}

#[derive(Clone, PartialEq)]
struct Creds {
    token: String,
    account_id: Option<String>,
    path: PathBuf,
}

impl fmt::Debug for Creds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Creds")
            .field("token", &"<redacted>")
            .field("account_id", &self.account_id.as_ref().map(|_| "<redacted>"))
            .field("path", &self.path)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Available {
    pub provider: UsageProviderId,
    pub label: String,
    pub signed_in: bool,
    pub needs_lite: bool,
    creds: Option<Creds>,
    /// Claude on macOS with no credentials file: Mini cannot read the Keychain.
    unavailable: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotFile {
    version: u32,
    written_at: String,
    writer: String,
    providers: Vec<SnapshotProvider>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotProvider {
    provider: String,
    label: String,
    windows: Vec<UsageWindow>,
    #[serde(default)]
    captured_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "email_masked")]
    pub email_masked: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub written_at: SystemTime,
    pub providers: Vec<SnapshotProvider>,
}

/// Local sign-ins Mini can check. Claude on macOS is listed even without a
/// credentials file, so Settings can show "Not available on this Mac yet".
pub fn detect(home: &Path, os: Os) -> Vec<Available> {
    let mut found = Vec::new();
    if let Some(row) = detect_claude(home, os) {
        found.push(row);
    }
    if let Some(row) = detect_codex(home) {
        found.push(row);
    }
    if let Some(row) = detect_kimi(home) {
        found.push(row);
    }
    found
}

fn detect_claude(home: &Path, os: Os) -> Option<Available> {
    let path = home.join(".claude").join(".credentials.json");
    if path.is_file() {
        return Some(match read_claude_creds(&path) {
            Some(creds) => available(UsageProviderId::Claude, true, Some(creds), false),
            None => available(UsageProviderId::Claude, false, None, false),
        });
    }
    if os == Os::MacOs {
        Some(available(UsageProviderId::Claude, false, None, true))
    } else {
        None
    }
}

fn detect_codex(home: &Path) -> Option<Available> {
    let paths = [
        home.join(".codex").join("auth.json"),
        home.join(".config").join("codex").join("auth.json"),
    ];
    for path in paths {
        if let Some(creds) = read_codex_creds(&path) {
            return Some(available(UsageProviderId::Codex, true, Some(creds), false));
        }
    }
    None
}

fn detect_kimi(home: &Path) -> Option<Available> {
    let path = home.join(".kimi-code").join("credentials").join("kimi-code.json");
    read_kimi_creds(&path).map(|creds| available(UsageProviderId::Kimi, true, Some(creds), false))
}

fn available(
    provider: UsageProviderId,
    signed_in: bool,
    creds: Option<Creds>,
    unavailable: bool,
) -> Available {
    Available {
        provider,
        label: provider.label().to_string(),
        signed_in,
        needs_lite: false,
        creds,
        unavailable,
    }
}

fn read_claude_creds(path: &Path) -> Option<Creds> {
    let parsed = read_json(path)?;
    let token = non_empty(parsed.pointer("/claudeAiOauth/accessToken"))?;
    Some(Creds { token, account_id: None, path: path.to_path_buf() })
}

fn read_codex_creds(path: &Path) -> Option<Creds> {
    let parsed = read_json(path)?;
    let token = non_empty(parsed.pointer("/tokens/access_token"))?;
    let account_id = non_empty(parsed.pointer("/tokens/account_id"))
        .or_else(|| non_empty(parsed.get("account_id")));
    Some(Creds { token, account_id, path: path.to_path_buf() })
}

fn read_kimi_creds(path: &Path) -> Option<Creds> {
    let parsed = read_json(path)?;
    let token = non_empty(parsed.get("access_token"))?;
    Some(Creds { token, account_id: None, path: path.to_path_buf() })
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
}

pub fn read_lite_snapshot(path: &Path, _now: SystemTime) -> Option<Snapshot> {
    let bytes = fs::read(path).ok()?;
    let file: SnapshotFile = serde_json::from_slice(&bytes).ok()?;
    if file.version != 1 || file.writer != "lite" {
        return None;
    }
    let written = OffsetDateTime::parse(&file.written_at, &Rfc3339).ok()?;
    let written_at: SystemTime = written.into();
    Some(Snapshot { written_at, providers: file.providers })
}

fn fresh(written: SystemTime, now: SystemTime, max_age: Duration) -> bool {
    match now.duration_since(written) {
        Ok(age) => age <= max_age,
        Err(ahead) => ahead.duration() <= FUTURE_SLACK,
    }
}

fn probe(
    provider: UsageProviderId,
    creds: &Creds,
    http: &dyn UsageHttp,
    version: &str,
    last_windows: &[UsageWindow],
    now: SystemTime,
) -> UsageReading {
    let ua = user_agent(version);
    let outcome = match provider {
        UsageProviderId::Claude => probe_claude(&creds.token, http, &ua),
        UsageProviderId::Codex => probe_codex(&creds.token, creds.account_id.as_deref(), http, &ua),
        UsageProviderId::Kimi => probe_kimi(&creds.token, http, &ua),
        UsageProviderId::Zai
        | UsageProviderId::Grok
        | UsageProviderId::GrokBot
        | UsageProviderId::Antigravity => ProbeOutcome::state(UsageState::NeedsLite),
    };
    reading_from_outcome(provider, UsageSource::Mini, outcome, last_windows, now)
}

struct ProbeOutcome {
    state: UsageState,
    windows: Vec<UsageWindow>,
    retry_after: Option<Duration>,
}

impl ProbeOutcome {
    fn state(state: UsageState) -> Self {
        Self { state, windows: Vec::new(), retry_after: None }
    }

    /// An error reply; its Retry-After, if any, holds the next request.
    fn failed(reply: Result<HttpReply, String>) -> Self {
        Self { state: UsageState::Error, windows: Vec::new(), retry_after: reply.ok().and_then(|reply| reply.retry_after) }
    }
}

fn probe_claude(token: &str, http: &dyn UsageHttp, ua: &str) -> ProbeOutcome {
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".into()),
        ("User-Agent", ua.to_string()),
        ("anthropic-version", "2023-06-01".into()),
        ("anthropic-beta", "oauth-2025-04-20".into()),
    ];
    // 429 (rate limited) lands in the error arm with its Retry-After.
    match http.get(CLAUDE_USAGE_URL, &headers) {
        Ok(HttpReply { status: 401, .. }) => ProbeOutcome::state(UsageState::Signin),
        Ok(HttpReply { status: 400 | 403, .. }) => ProbeOutcome::state(UsageState::NeedsLite),
        Ok(HttpReply { status, body, .. }) if (200..300).contains(&status) => parse_or_error(&body, parse_claude_windows),
        other => ProbeOutcome::failed(other),
    }
}

fn probe_codex(token: &str, account_id: Option<&str>, http: &dyn UsageHttp, ua: &str) -> ProbeOutcome {
    let mut headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".into()),
        ("User-Agent", ua.to_string()),
    ];
    if let Some(account_id) = account_id.map(str::trim).filter(|value| !value.is_empty()) {
        headers.push(("ChatGPT-Account-Id", account_id.to_string()));
    }
    match http.get(CODEX_USAGE_URL, &headers) {
        Ok(HttpReply { status: 401 | 403, .. }) => ProbeOutcome::state(UsageState::Signin),
        Ok(HttpReply { status, body, .. }) if (200..300).contains(&status) => parse_or_error(&body, parse_codex_windows),
        other => ProbeOutcome::failed(other),
    }
}

fn probe_kimi(token: &str, http: &dyn UsageHttp, ua: &str) -> ProbeOutcome {
    let headers = [
        ("Authorization", format!("Bearer {}", token.trim())),
        ("Accept", "application/json".into()),
        ("User-Agent", ua.to_string()),
    ];
    let first = http.get(KIMI_USAGE_URL, &headers);
    let result = match first {
        Ok(HttpReply { status: 404, .. }) => http.get(KIMI_USAGE_FALLBACK_URL, &headers),
        other => other,
    };
    match result {
        Ok(HttpReply { status: 401 | 403, .. }) => ProbeOutcome::state(UsageState::Signin),
        Ok(HttpReply { status, body, .. }) if (200..300).contains(&status) => parse_or_error(&body, parse_kimi_windows),
        other => ProbeOutcome::failed(other),
    }
}

fn parse_or_error(body: &str, parse: fn(&Value) -> Vec<UsageWindow>) -> ProbeOutcome {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return ProbeOutcome::state(UsageState::Error);
    };
    let windows = parse(&value);
    if windows.is_empty() {
        ProbeOutcome::state(UsageState::Error)
    } else {
        ProbeOutcome { state: UsageState::Ok, windows, retry_after: None }
    }
}

fn parse_claude_windows(body: &Value) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    if let Some(window) = percent_window(body.get("five_hour"), "five_hour", "5-hour", "utilization", "resets_at") {
        windows.push(window);
    }
    if let Some(window) = percent_window(body.get("seven_day"), "weekly", "Weekly", "utilization", "resets_at") {
        windows.push(window);
    }
    windows
}

fn parse_codex_windows(body: &Value) -> Vec<UsageWindow> {
    let rate = body.get("rate_limit");
    let mut windows = Vec::new();
    if let Some(window) = rate.and_then(|value| value.get("primary_window")).and_then(codex_window) {
        let (id, label) = if window.label == "Weekly" { ("weekly", "Weekly") } else { ("five_hour", "5-hour") };
        windows.push(UsageWindow { id: id.into(), label: label.into(), used_percent: window.used_percent, resets_at: window.resets_at });
    }
    if let Some(window) = rate.and_then(|value| value.get("secondary_window")).and_then(codex_window) {
        let (id, label) = if window.label == "Session" { ("five_hour", "5-hour") } else { ("weekly", "Weekly") };
        if !windows.iter().any(|existing| existing.id == id) {
            windows.push(UsageWindow { id: id.into(), label: label.into(), used_percent: window.used_percent, resets_at: window.resets_at });
        }
    }
    windows
}

struct CodexSlot {
    label: String,
    used_percent: f64,
    resets_at: Option<String>,
}

fn codex_window(window: &Value) -> Option<CodexSlot> {
    let percent = window.get("used_percent").and_then(finite_number).map(clamp_percent)?;
    let period = window.get("limit_window_seconds").and_then(finite_number).filter(|seconds| *seconds > 0.0);
    let label = match period {
        Some(seconds) if seconds >= 6.0 * 24.0 * 60.0 * 60.0 => "Weekly",
        Some(seconds) if seconds <= 24.0 * 60.0 * 60.0 => "Session",
        _ => "Session",
    };
    let resets_at = window
        .get("reset_at")
        .and_then(parse_reset)
        .or_else(|| window.get("resets_at").and_then(parse_reset));
    Some(CodexSlot { label: label.into(), used_percent: percent, resets_at })
}

fn parse_kimi_windows(body: &Value) -> Vec<UsageWindow> {
    let weekly = body.get("usage").and_then(kimi_window_percent);
    let mut session = None;
    if let Some(Value::Array(entries)) = body.get("limits") {
        for entry in entries {
            let Some((percent, detail_reset)) = kimi_window_percent(entry.get("detail").unwrap_or(entry)) else {
                continue;
            };
            let reset = detail_reset.or_else(|| entry.get("resetTime").and_then(parse_reset));
            let minutes = kimi_window_minutes(entry.get("window"));
            if minutes == Some(KIMI_SESSION_WINDOW_MINUTES) && session.is_none() {
                session = Some((percent, reset));
            }
        }
    }
    let usages = body.get("usages").or_else(|| {
        body.get("data")
            .and_then(|data| data.get("quota"))
            .and_then(|quota| quota.get("usages"))
    });
    let session = kimi_reconcile(session, usages.and_then(|value| value.get("limit_5h").or_else(|| value.get("limit5h"))).and_then(kimi_usage_ratio));
    let weekly = kimi_reconcile(weekly, usages.and_then(|value| value.get("limit_7d").or_else(|| value.get("limit7d"))).and_then(kimi_usage_ratio));
    let mut windows = Vec::new();
    if let Some((percent, reset)) = session {
        windows.push(UsageWindow { id: "five_hour".into(), label: "5-hour".into(), used_percent: percent, resets_at: reset });
    }
    if let Some((percent, reset)) = weekly {
        windows.push(UsageWindow { id: "weekly".into(), label: "Weekly".into(), used_percent: percent, resets_at: reset });
    }
    windows
}

fn percent_window(node: Option<&Value>, id: &str, label: &str, percent_key: &str, reset_key: &str) -> Option<UsageWindow> {
    let window = node?;
    let used = window.get(percent_key).and_then(finite_number).map(clamp_percent)?;
    Some(UsageWindow {
        id: id.into(),
        label: label.into(),
        used_percent: used,
        resets_at: window.get(reset_key).and_then(parse_reset),
    })
}

fn finite_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Null => Some(0.0),
        _ => None,
    }
}

fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn parse_reset(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(parsed) = OffsetDateTime::parse(trimmed, &Rfc3339) {
                return parsed.format(&Rfc3339).ok();
            }
            trimmed.parse::<f64>().ok().and_then(epoch_to_rfc3339)
        }
        Value::Number(number) => number.as_f64().and_then(epoch_to_rfc3339),
        _ => None,
    }
}

fn epoch_to_rfc3339(value: f64) -> Option<String> {
    let millis = if value.abs() >= 100_000_000_000.0 { value as i128 } else { (value as i128) * 1000 };
    OffsetDateTime::from_unix_timestamp_nanos(millis * 1_000_000)
        .ok()
        .and_then(|stamp| stamp.format(&Rfc3339).ok())
}

fn kimi_window_percent(value: &Value) -> Option<(f64, Option<String>)> {
    let limit = value.get("limit").and_then(finite_number).filter(|limit| *limit > 0.0)?;
    let used = value.get("used").and_then(finite_number).or_else(|| {
        value.get("remaining").and_then(finite_number).map(|remaining| limit - remaining)
    })?;
    let reset = value
        .get("resetTime")
        .and_then(parse_reset)
        .or_else(|| value.get("resetAt").and_then(parse_reset))
        .or_else(|| value.get("resetsAt").and_then(parse_reset));
    Some((clamp_percent((used / limit) * 100.0), reset))
}

fn kimi_usage_ratio(entry: &Value) -> Option<(f64, Option<String>)> {
    let raw = entry.get("used_ratio").or_else(|| entry.get("usedRatio"))?;
    if raw.is_null() {
        return None;
    }
    let ratio = finite_number(raw).filter(|ratio| (0.0..=1.0).contains(ratio))?;
    let reset = entry.get("reset_time").or_else(|| entry.get("resetAt")).and_then(parse_reset);
    Some((ratio * 100.0, reset))
}

fn kimi_reconcile(
    legacy: Option<(f64, Option<String>)>,
    precise: Option<(f64, Option<String>)>,
) -> Option<(f64, Option<String>)> {
    match (legacy, precise) {
        (None, precise) => precise,
        (legacy, None) => legacy,
        (Some((legacy_percent, legacy_reset)), Some((precise_percent, precise_reset))) => {
            let percent = if legacy_percent > 0.0 && precise_percent == 0.0 {
                legacy_percent
            } else if (legacy_percent - precise_percent).abs() <= 1.0 {
                precise_percent
            } else {
                legacy_percent
            };
            Some((percent, legacy_reset.or(precise_reset)))
        }
    }
}

fn kimi_window_minutes(window: Option<&Value>) -> Option<f64> {
    let duration = window?.get("duration").and_then(finite_number).filter(|duration| *duration > 0.0)?;
    let unit = window?
        .get("timeUnit")
        .and_then(Value::as_str)
        .unwrap_or("TIME_UNIT_MINUTE")
        .to_ascii_uppercase();
    Some(if unit.contains("HOUR") { duration * 60.0 } else { duration })
}

fn reading_from_outcome(
    provider: UsageProviderId,
    source: UsageSource,
    outcome: ProbeOutcome,
    last_windows: &[UsageWindow],
    now: SystemTime,
) -> UsageReading {
    let windows = if outcome.state == UsageState::Error && outcome.windows.is_empty() && !last_windows.is_empty() {
        last_windows.to_vec()
    } else {
        outcome.windows
    };
    UsageReading {
        provider,
        label: provider.label().to_string(),
        source,
        state: outcome.state,
        windows,
        checked_at: Some(now_rfc3339(SystemTime::now())),
        plan: None,
        email_masked: None,
        retry_until: outcome.retry_after.map(|wait| now + wait),
    }
}

/// How long `reading`'s provider still asked Mini to wait. A hold further out
/// than the cap (the clock moved back) is ignored.
fn hold_left(reading: &UsageReading, now: SystemTime) -> Option<Duration> {
    let left = reading.retry_until?.duration_since(now).ok()?;
    (!left.is_zero() && left <= MAX_RETRY_AFTER).then_some(left)
}

fn now_rfc3339(now: SystemTime) -> String {
    OffsetDateTime::from(now).format(&Rfc3339).unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

fn snapshot_row_fresh(row: &SnapshotProvider, now: SystemTime) -> bool {
    let Some(captured) = row.captured_at.as_deref() else {
        return false;
    };
    let Ok(parsed) = OffsetDateTime::parse(captured, &Rfc3339) else {
        return false;
    };
    fresh(parsed.into(), now, SNAPSHOT_MAX_AGE)
}

fn static_reading(provider: UsageProviderId, source: UsageSource, state: UsageState, now: SystemTime) -> UsageReading {
    UsageReading {
        provider,
        label: provider.label().to_string(),
        source,
        state,
        windows: Vec::new(),
        checked_at: Some(now_rfc3339(now)),
        plan: None,
        email_masked: None,
        retry_until: None,
    }
}

fn mini_reading(
    id: UsageProviderId,
    detected: &[Available],
    os: Os,
    http: &dyn UsageHttp,
    version: &str,
    now: SystemTime,
    last_windows: &[UsageWindow],
) -> UsageReading {
    match detected.iter().find(|row| row.provider == id) {
        Some(row) if row.unavailable => static_reading(id, UsageSource::Mini, UsageState::Unavailable, now),
        Some(row) => match &row.creds {
            Some(creds) => probe(id, creds, http, version, last_windows, now),
            None => static_reading(id, UsageSource::Mini, UsageState::Signin, now),
        },
        None if id.is_lite_only() => static_reading(id, UsageSource::Mini, UsageState::NeedsLite, now),
        None if os == Os::MacOs && id == UsageProviderId::Claude => {
            static_reading(id, UsageSource::Mini, UsageState::Unavailable, now)
        }
        None => static_reading(id, UsageSource::Mini, UsageState::Signin, now),
    }
}

fn available_list(
    detected: &[Available],
    last: &[UsageReading],
    snapshot: Option<&Snapshot>,
    now: SystemTime,
) -> Vec<UsageAvailable> {
    let snapshot_has = |id: UsageProviderId| {
        snapshot.is_some_and(|file| {
            file.providers.iter().any(|row| {
                UsageProviderId::parse(&row.provider) == Some(id) && snapshot_row_fresh(row, now)
            })
        })
    };
    let mut available: Vec<UsageAvailable> = detected
        .iter()
        .map(|row| UsageAvailable {
            provider: row.provider,
            label: row.label.clone(),
            signed_in: row.signed_in,
            needs_lite: last.iter().any(|reading| reading.provider == row.provider && reading.state == UsageState::NeedsLite),
        })
        .collect();
    if let Some(file) = snapshot {
        for row in &file.providers {
            let Some(id) = UsageProviderId::parse(&row.provider) else {
                continue;
            };
            if !snapshot_row_fresh(row, now) {
                continue;
            }
            if let Some(existing) = available.iter_mut().find(|item| item.provider == id) {
                existing.signed_in = true;
                existing.needs_lite = false;
                if !row.label.is_empty() {
                    existing.label = row.label.clone();
                }
            } else {
                available.push(UsageAvailable {
                    provider: id,
                    label: if row.label.is_empty() { id.label().to_string() } else { row.label.clone() },
                    signed_in: true,
                    needs_lite: false,
                });
            }
        }
    }
    for lite_provider in [
        UsageProviderId::Grok,
        UsageProviderId::GrokBot,
        UsageProviderId::Antigravity,
        UsageProviderId::Zai,
    ] {
        if !available.iter().any(|row| row.provider == lite_provider) {
            available.push(UsageAvailable {
                provider: lite_provider,
                label: lite_provider.label().to_string(),
                signed_in: false,
                needs_lite: !snapshot_has(lite_provider),
            });
        } else if let Some(row) = available.iter_mut().find(|row| row.provider == lite_provider) {
            if !snapshot_has(lite_provider) {
                row.needs_lite = true;
            }
        }
    }
    available
}

/// One refresh: collects up to 6 fresh readings — user `picks` in order first,
/// then any additional fresh providers from Lite's `snapshot` in canonical V13
/// display order, plus any locally signed-in detected providers when `picks` is empty.
pub fn refresh(
    home: &Path,
    os: Os,
    snapshot_path: &Path,
    picks: &[UsageProviderId],
    http: &dyn UsageHttp,
    version: &str,
    now: SystemTime,
    last: &[UsageReading],
    lite_running: bool,
) -> MiniUsage {
    let detected = detect(home, os);
    let snapshot = read_lite_snapshot(snapshot_path, now);
    let available = available_list(&detected, last, snapshot.as_ref(), now);

    let mut targets = sanitize_usage_providers(picks.iter().copied());
    if let Some(file) = snapshot.as_ref() {
        for id in CANONICAL_USAGE_ORDER {
            if targets.len() >= MAX_USAGE_PROVIDERS {
                break;
            }
            if targets.contains(&id) {
                continue;
            }
            let has_fresh = file
                .providers
                .iter()
                .any(|row| UsageProviderId::parse(&row.provider) == Some(id) && snapshot_row_fresh(row, now));
            if has_fresh {
                targets.push(id);
            }
        }
    }
    if picks.is_empty() {
        for row in &detected {
            if targets.len() >= MAX_USAGE_PROVIDERS {
                break;
            }
            if row.signed_in && row.creds.is_some() && !targets.contains(&row.provider) {
                targets.push(row.provider);
            }
        }
    }
    if targets.is_empty() {
        return MiniUsage { available, readings: Vec::new(), lite_running };
    }
    let readings = targets
        .iter()
        .map(|id| {
            if let Some(row) = snapshot.as_ref().and_then(|file| {
                file.providers.iter().find(|row| {
                    UsageProviderId::parse(&row.provider) == Some(*id) && snapshot_row_fresh(row, now)
                })
            }) {
                return UsageReading {
                    provider: *id,
                    label: if row.label.is_empty() { id.label().to_string() } else { row.label.clone() },
                    source: UsageSource::Lite,
                    state: UsageState::Ok,
                    windows: row.windows.clone(),
                    checked_at: row
                        .captured_at
                        .clone()
                        .or_else(|| Some(now_rfc3339(snapshot.as_ref().map(|file| file.written_at).unwrap_or(now)))),
                    plan: sanitize_metadata(row.plan.as_deref()),
                    email_masked: sanitize_metadata(row.email_masked.as_deref()),
                    retry_until: None,
                };
            }
            let last_reading = last.iter().find(|reading| reading.provider == *id);
            // The provider asked Mini to wait: keep its last reading, send nothing.
            if let Some(held) = last_reading.filter(|reading| hold_left(reading, now).is_some()) {
                return held.clone();
            }
            let last_windows = last_reading.map(|reading| reading.windows.as_slice()).unwrap_or(&[]);
            mini_reading(*id, &detected, os, http, version, now, last_windows)
        })
        .collect();
    MiniUsage { available, readings, lite_running }
}

pub struct UsagePoller {
    usage: MiniUsage,
    last_run: Option<SystemTime>,
    error_streak: u32,
    /// Shortest Retry-After hold left at the last run.
    hold: Option<Duration>,
}

impl Default for UsagePoller {
    fn default() -> Self {
        Self { usage: MiniUsage::default(), last_run: None, error_streak: 0, hold: None }
    }
}

impl UsagePoller {
    pub fn snapshot(&self) -> MiniUsage {
        self.usage.clone()
    }

    pub fn due(&self, now: SystemTime, _picks: &[UsageProviderId]) -> bool {
        match self.last_run {
            None => true,
            Some(last) => now.duration_since(last).map_or(true, |waited| waited >= self.interval()),
        }
    }

    pub fn mark_due(&mut self) {
        self.last_run = None;
    }

    /// The backoff, stretched to a provider's Retry-After when that is longer.
    fn interval(&self) -> Duration {
        let backoff = match self.error_streak {
            0 => POLL_INTERVAL,
            1 => BACKOFF_FIRST,
            _ => BACKOFF_NEXT,
        };
        self.hold.map_or(backoff, |hold| backoff.max(hold))
    }

    pub fn store(&mut self, now: SystemTime, next: MiniUsage) -> bool {
        self.last_run = Some(now);
        let errors: Vec<&UsageReading> =
            next.readings.iter().filter(|reading| reading.state == UsageState::Error).collect();
        // A provider still on hold was not asked this run: waiting is not a new failure.
        let held_before = |id: UsageProviderId| {
            self.usage.readings.iter().any(|reading| reading.provider == id && hold_left(reading, now).is_some())
        };
        let new_error = errors.iter().any(|reading| !held_before(reading.provider));
        self.error_streak = if new_error {
            self.error_streak.saturating_add(1).min(2)
        } else if errors.is_empty() {
            0
        } else {
            self.error_streak
        };
        self.hold = next.readings.iter().filter_map(|reading| hold_left(reading, now)).min();
        if next == self.usage {
            false
        } else {
            self.usage = next;
            true
        }
    }

    /// Run a refresh when due, unless a take is listening or transcribing.
    /// Returns whether `usage` changed. Tests drive this; the host uses
    /// [`Self::due`] / [`Self::store`] so HTTP does not hold the usage lock.
    #[allow(dead_code)]
    pub fn poll(
        &mut self,
        home: &Path,
        os: Os,
        snapshot_path: &Path,
        picks: &[UsageProviderId],
        http: &dyn UsageHttp,
        version: &str,
        now: SystemTime,
        take_busy: bool,
        lite_running: bool,
        force: bool,
    ) -> bool {
        if take_busy {
            return false;
        }
        if !force && !self.due(now, picks) {
            return false;
        }
        let next = refresh(home, os, snapshot_path, picks, http, version, now, &self.usage.readings, lite_running);
        self.store(now, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{self, tests::Scratch};
    use std::{
        collections::VecDeque,
        fs,
        sync::Mutex,
        time::UNIX_EPOCH,
    };

    struct FakeHttp {
        calls: Mutex<Vec<(String, Vec<(String, String)>)>>,
        responses: Mutex<VecDeque<HttpReply>>,
    }

    impl FakeHttp {
        fn new(responses: Vec<(u16, String)>) -> Self {
            Self::replies(
                responses.into_iter().map(|(status, body)| HttpReply { status, body, retry_after: None }).collect(),
            )
        }

        fn replies(responses: Vec<HttpReply>) -> Self {
            Self { calls: Mutex::new(Vec::new()), responses: Mutex::new(responses.into()) }
        }

        fn calls(&self) -> Vec<(String, Vec<(String, String)>)> {
            self.calls.lock().expect("calls").clone()
        }
    }

    fn limited(seconds: u64) -> HttpReply {
        HttpReply { status: 429, body: "{}".into(), retry_after: Some(Duration::from_secs(seconds)) }
    }

    impl UsageHttp for FakeHttp {
        fn get(&self, url: &str, headers: &[(&str, String)]) -> Result<HttpReply, String> {
            self.calls.lock().expect("calls").push((
                url.to_string(),
                headers.iter().map(|(name, value)| ((*name).to_string(), value.clone())).collect(),
            ));
            self.responses.lock().expect("responses").pop_front().ok_or_else(|| "no_response".into())
        }
    }

    fn write(path: &Path, body: &str) {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).expect("dir");
        }
        fs::write(path, body).expect("write");
    }

    fn claude_creds(home: &Path) -> PathBuf {
        let path = home.join(".claude").join(".credentials.json");
        write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"secret-claude-token","refreshToken":"secret-refresh","accountUuid":"acct-1"}}"#,
        );
        path
    }

    fn claude_body() -> String {
        serde_json::json!({
            "five_hour": { "utilization": 42.5, "resets_at": "2026-07-16T01:00:00.000Z" },
            "seven_day": { "utilization": 61, "resets_at": "2026-07-21T00:00:00.000Z" }
        })
        .to_string()
    }

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_784_160_000)
    }

    fn rfc(now: SystemTime) -> String {
        OffsetDateTime::from(now).format(&Rfc3339).expect("rfc")
    }

    #[test]
    fn claude_request_is_honest_and_parses_two_windows() {
        let scratch = Scratch::new("usage-claude");
        let creds = read_claude_creds(&claude_creds(&scratch.0)).expect("creds");
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let reading = probe(UsageProviderId::Claude, &creds, &http, "0.1.0", &[], now());
        let calls = http.calls();
        assert_eq!(calls.len(), 1);
        let headers = &calls[0].1;
        let header = |name: &str| headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str());
        assert_eq!(header("Authorization"), Some("Bearer secret-claude-token"));
        assert_eq!(header("User-Agent"), Some("AutomaterMini/0.1.0 (+https://automater.ai/mini)"));
        assert_eq!(header("anthropic-beta"), Some("oauth-2025-04-20"));
        assert!(header("x-app").is_none());
        assert!(headers.iter().all(|(name, value)| {
            !name.eq_ignore_ascii_case("x-app")
                && !value.contains("claude-cli")
                && !value.contains("claude-code-")
                && !value.contains("x-app")
        }));
        assert_eq!(reading.state, UsageState::Ok);
        assert_eq!(reading.windows[0].id, "five_hour");
        assert_eq!(reading.windows[0].used_percent, 42.5);
        assert_eq!(reading.windows[1].id, "weekly");
        assert_eq!(reading.windows[1].used_percent, 61.0);
        assert!(reading.windows[0].resets_at.as_deref().unwrap().starts_with("2026-07-16T01:00:00"));
    }

    #[test]
    fn claude_401_is_signin_and_400_and_403_are_needs_lite() {
        let scratch = Scratch::new("usage-claude-auth");
        let creds = read_claude_creds(&claude_creds(&scratch.0)).expect("creds");
        let signin = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(401, "{}".into())]), "0.1.0", &[], now());
        assert_eq!(signin.state, UsageState::Signin);
        let forbidden = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(403, "{}".into())]), "0.1.0", &[], now());
        assert_eq!(forbidden.state, UsageState::NeedsLite);
        let bad = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(400, "{}".into())]), "0.1.0", &[], now());
        assert_eq!(bad.state, UsageState::NeedsLite);
    }

    #[test]
    fn error_keeps_last_windows() {
        let scratch = Scratch::new("usage-error");
        let creds = read_claude_creds(&claude_creds(&scratch.0)).expect("creds");
        let last = vec![UsageWindow { id: "five_hour".into(), label: "5-hour".into(), used_percent: 12.0, resets_at: None }];
        let reading = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(429, "nope".into())]), "0.1.0", &last, now());
        assert_eq!(reading.state, UsageState::Error);
        assert_eq!(reading.windows[0].used_percent, 12.0);
        let unknown = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(200, "{\"nope\":true}".into())]), "0.1.0", &last, now());
        assert_eq!(unknown.state, UsageState::Error);
        assert_eq!(unknown.windows[0].used_percent, 12.0);
    }

    #[test]
    fn codex_sends_account_id_when_present() {
        let scratch = Scratch::new("usage-codex");
        let path = scratch.0.join(".codex").join("auth.json");
        write(&path, r#"{"tokens":{"access_token":"codex-token","account_id":"acct-99"}}"#);
        let creds = read_codex_creds(&path).expect("creds");
        let http = FakeHttp::new(vec![(200, serde_json::json!({
            "rate_limit": {
                "primary_window": { "used_percent": 27, "reset_at": 1784163600, "limit_window_seconds": 18000 },
                "secondary_window": { "used_percent": 64, "resets_at": "2026-07-21T00:00:00.000Z", "limit_window_seconds": 604800 }
            }
        }).to_string())]);
        let reading = probe(UsageProviderId::Codex, &creds, &http, "0.1.0", &[], now());
        let headers = &http.calls()[0].1;
        assert!(headers.iter().any(|(name, value)| name == "ChatGPT-Account-Id" && value == "acct-99"));
        assert_eq!(reading.windows[0].used_percent, 27.0);
        assert_eq!(reading.windows[1].used_percent, 64.0);
    }

    #[test]
    fn fresh_lite_snapshot_wins_and_skips_http() {
        let scratch = Scratch::new("usage-snapshot");
        claude_creds(&scratch.0);
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        write(
            &snapshot,
            &serde_json::json!({
                "version": 1,
                "writtenAt": rfc(written),
                "writer": "lite",
                "providers": [{
                    "provider": "claude",
                    "label": "Claude",
                    "isCliLogin": true,
                    "capturedAt": rfc(written),
                    "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": 42.0, "resetsAt": null }]
                }]
            })
            .to_string(),
        );
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            written + Duration::from_secs(60),
            &[],
            false,
        );
        assert!(http.calls().is_empty());
        assert_eq!(usage.readings[0].source, UsageSource::Lite);
        assert_eq!(usage.readings[0].windows[0].used_percent, 42.0);
    }

    #[test]
    fn sixteen_minute_snapshot_is_ignored() {
        let scratch = Scratch::new("usage-stale");
        claude_creds(&scratch.0);
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        write(
            &snapshot,
            &serde_json::json!({
                "version": 1,
                "writtenAt": rfc(written),
                "writer": "lite",
                "providers": [{
                    "provider": "claude",
                    "label": "Claude",
                    "isCliLogin": true,
                    "capturedAt": rfc(written),
                    "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": 9.0, "resetsAt": null }]
                }]
            })
            .to_string(),
        );
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            written + Duration::from_secs(16 * 60),
            &[],
            false,
        );
        assert_eq!(http.calls().len(), 1);
        assert_eq!(usage.readings[0].source, UsageSource::Mini);
        assert_eq!(usage.readings[0].windows[0].used_percent, 42.5);
    }

    #[test]
    fn empty_picks_without_snapshot_or_local_signin_make_zero_http_calls() {
        let scratch = Scratch::new("usage-empty");
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let usage = refresh(&scratch.0, Os::Other, &scratch.0.join("missing.json"), &[], &http, "0.1.0", now(), &[], false);
        assert!(http.calls().is_empty());
        assert!(usage.readings.is_empty());
    }

    #[test]
    fn empty_picks_collect_local_signins_and_fresh_snapshot_up_to_six_in_canonical_order() {
        let scratch = Scratch::new("usage-auto-six");
        claude_creds(&scratch.0);
        let http = FakeHttp::new(vec![(200, claude_body())]);
        // Local sign-in with empty picks and no snapshot probes the signed-in local provider.
        let local_only = refresh(&scratch.0, Os::Other, &scratch.0.join("missing.json"), &[], &http, "0.1.0", now(), &[], false);
        assert_eq!(http.calls().len(), 1);
        assert_eq!(local_only.readings.len(), 1);
        assert_eq!(local_only.readings[0].provider, UsageProviderId::Claude);
        assert!(local_only.available.iter().any(|row| row.provider == UsageProviderId::Claude && row.signed_in));

        // Fresh Lite snapshot with 7 providers collects up to 6 in canonical V13 display order
        // (user picks first, then claude, codex, kimi, grok, grok-bot, antigravity, zai),
        // sanitizing plan/emailMasked and excluding them from public_ring.
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        let make_row = |id: &str, pct: f64, plan: &str, email: &str| {
            serde_json::json!({
                "provider": id,
                "label": "",
                "isCliLogin": true,
                "capturedAt": rfc(written),
                "plan": plan,
                "emailMasked": email,
                "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": pct, "resetsAt": null }]
            })
        };
        write_snapshot(
            &snapshot,
            written,
            "lite",
            vec![
                make_row("zai", 10.0, "Z.ai Pro", "z***@example.com"),
                make_row("agy", 20.0, &format!("Pro {}", "x".repeat(80)), "a***@example.com\n\t\x1b"),
                make_row("grok_bot", 30.0, "Bot", "b***@example.com"),
                make_row("grok", 40.0, "SuperGrok", "g***@example.com"),
                make_row("kimi", 50.0, "Kimi", "k***@example.com"),
                make_row("codex", 60.0, "Plus", "c***@example.com"),
                make_row("claude", 70.0, "Max 5x\r\n", "cl***@example.com"),
            ],
        );
        let quiet_http = FakeHttp::new(vec![]);
        let filled = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Zai],
            &quiet_http,
            "0.1.0",
            written + Duration::from_secs(30),
            &[],
            true,
        );
        assert!(quiet_http.calls().is_empty());
        assert_eq!(
            filled.readings.iter().map(|r| r.provider).collect::<Vec<_>>(),
            vec![
                UsageProviderId::Zai,
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Kimi,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
            ]
        );
        assert_eq!(filled.readings[1].plan.as_deref(), Some("Max 5x"));
        assert_eq!(filled.readings[1].email_masked.as_deref(), Some("cl***@example.com"));
        // public_ring NEVER exposes plan or email_masked.
        let redacted = public_ring(&filled.readings[1]);
        assert_eq!(redacted.plan, None);
        assert_eq!(redacted.email_masked, None);
        let redacted_json = serde_json::to_value(&redacted).expect("json");
        assert!(redacted_json.get("plan").is_none());
        assert!(redacted_json.get("emailMasked").is_none());

        // Check Antigravity alias parsing, label, truncation to 64 chars, and control char stripping.
        let agy_only = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Antigravity],
            &quiet_http,
            "0.1.0",
            written + Duration::from_secs(30),
            &[],
            true,
        );
        assert_eq!(agy_only.readings[0].provider, UsageProviderId::Antigravity);
        assert_eq!(agy_only.readings[0].label, "AGY");
        assert_eq!(agy_only.readings[0].plan.as_deref().unwrap().chars().count(), MAX_METADATA_CHARS);
        assert_eq!(agy_only.readings[0].email_masked.as_deref(), Some("a***@example.com"));
        assert_eq!(UsageProviderId::Grok.label(), "Grok");
        assert_eq!(UsageProviderId::GrokBot.label(), "Grok Bot");
        assert_eq!(UsageProviderId::Antigravity.label(), "AGY");
    }

    #[test]
    fn take_in_progress_defers_the_poll() {
        let scratch = Scratch::new("usage-defer");
        claude_creds(&scratch.0);
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let mut poller = UsagePoller::default();
        assert!(!poller.poll(
            &scratch.0,
            Os::Other,
            &scratch.0.join("missing.json"),
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            now(),
            true,
            false,
            true,
        ));
        assert!(http.calls().is_empty());
        assert!(poller.poll(
            &scratch.0,
            Os::Other,
            &scratch.0.join("missing.json"),
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            now(),
            false,
            false,
            true,
        ));
        assert_eq!(http.calls().len(), 1);
    }

    #[test]
    fn credential_file_is_unchanged_after_a_probe() {
        let scratch = Scratch::new("usage-mtime");
        let path = claude_creds(&scratch.0);
        let before = fs::read(&path).expect("bytes");
        let meta = fs::metadata(&path).expect("meta");
        let creds = read_claude_creds(&path).expect("creds");
        let _ = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(200, claude_body())]), "0.1.0", &[], now());
        assert_eq!(fs::read(&path).expect("bytes"), before);
        let after = fs::metadata(&path).expect("meta");
        assert_eq!(after.modified().ok(), meta.modified().ok());
        assert_eq!(after.len(), meta.len());
    }

    #[test]
    fn usage_providers_over_six_are_cut_to_six() {
        assert_eq!(
            sanitize_usage_providers([
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Kimi,
                UsageProviderId::Claude,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
                UsageProviderId::Antigravity,
                UsageProviderId::Zai,
            ]),
            vec![
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Kimi,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
                UsageProviderId::Antigravity,
            ]
        );
        assert!(sanitize_usage_providers(Vec::<UsageProviderId>::new()).is_empty());
    }

    #[test]
    fn macos_claude_without_a_file_is_unavailable() {
        let scratch = Scratch::new("usage-macos");
        let found = detect(&scratch.0, Os::MacOs);
        assert_eq!(found[0].provider, UsageProviderId::Claude);
        assert!(!found[0].signed_in);
        let usage = refresh(
            &scratch.0,
            Os::MacOs,
            &scratch.0.join("missing.json"),
            &[UsageProviderId::Claude],
            &FakeHttp::new(vec![]),
            "0.1.0",
            now(),
            &[],
            false,
        );
        assert_eq!(usage.readings[0].state, UsageState::Unavailable);
        assert!(found[0].unavailable);
    }

    fn snapshot_provider(id: &str, captured: SystemTime, percent: f64) -> serde_json::Value {
        serde_json::json!({
            "provider": id,
            "label": id,
            "isCliLogin": true,
            "capturedAt": rfc(captured),
            "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": percent, "resetsAt": null }]
        })
    }

    fn write_snapshot(path: &Path, written: SystemTime, writer: &str, providers: Vec<serde_json::Value>) {
        write(
            path,
            &serde_json::json!({
                "version": 1,
                "writtenAt": rfc(written),
                "writer": writer,
                "providers": providers
            })
            .to_string(),
        );
    }

    fn codex_creds(home: &Path) {
        write(
            &home.join(".codex").join("auth.json"),
            r#"{"tokens":{"access_token":"codex-token","account_id":"acct-99"}}"#,
        );
    }

    fn codex_body() -> String {
        serde_json::json!({
            "rate_limit": {
                "primary_window": { "used_percent": 27, "reset_at": 1784163600, "limit_window_seconds": 18000 },
                "secondary_window": { "used_percent": 64, "resets_at": "2026-07-21T00:00:00.000Z", "limit_window_seconds": 604800 }
            }
        })
        .to_string()
    }

    #[test]
    fn snapshot_supplies_the_listed_pick_and_mini_probes_the_rest() {
        let scratch = Scratch::new("usage-mixed-snapshot");
        claude_creds(&scratch.0);
        codex_creds(&scratch.0);
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        write_snapshot(
            &snapshot,
            written,
            "lite",
            vec![snapshot_provider("claude", written, 42.0)],
        );
        let http = FakeHttp::new(vec![(200, codex_body())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Claude, UsageProviderId::Codex],
            &http,
            "0.1.0",
            written + Duration::from_secs(60),
            &[],
            false,
        );
        assert_eq!(usage.readings.len(), 2);
        assert_eq!(usage.readings[0].provider, UsageProviderId::Claude);
        assert_eq!(usage.readings[0].source, UsageSource::Lite);
        assert_eq!(usage.readings[0].windows[0].used_percent, 42.0);
        assert_eq!(usage.readings[1].provider, UsageProviderId::Codex);
        assert_eq!(usage.readings[1].source, UsageSource::Mini);
        assert_eq!(usage.readings[1].windows[0].used_percent, 27.0);
        assert_eq!(http.calls().len(), 1);
        assert!(http.calls()[0].0.contains("chatgpt.com"));
    }

    #[test]
    fn snapshot_row_older_than_fifteen_minutes_falls_back_to_mini() {
        let scratch = Scratch::new("usage-row-stale");
        claude_creds(&scratch.0);
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        let captured = written - Duration::from_secs(16 * 60);
        write_snapshot(
            &snapshot,
            written,
            "lite",
            vec![snapshot_provider("claude", captured, 9.0)],
        );
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            written,
            &[],
            false,
        );
        assert_eq!(http.calls().len(), 1);
        assert_eq!(usage.readings[0].source, UsageSource::Mini);
        assert_eq!(usage.readings[0].windows[0].used_percent, 42.5);
    }

    #[test]
    fn snapshot_writer_other_than_lite_is_ignored() {
        let scratch = Scratch::new("usage-writer");
        claude_creds(&scratch.0);
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        write_snapshot(
            &snapshot,
            written,
            "desktop",
            vec![snapshot_provider("claude", written, 9.0)],
        );
        let http = FakeHttp::new(vec![(200, claude_body())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Claude],
            &http,
            "0.1.0",
            written + Duration::from_secs(60),
            &[],
            false,
        );
        assert_eq!(http.calls().len(), 1);
        assert_eq!(usage.readings[0].source, UsageSource::Mini);
        assert_eq!(usage.readings[0].windows[0].used_percent, 42.5);
    }

    #[test]
    fn zai_api_key_is_not_detected_or_probed() {
        let scratch = Scratch::new("usage-zai");
        write(&scratch.0.join(".automater").join("zai").join("api-key"), "worker-key\n");
        let found = detect(&scratch.0, Os::Other);
        assert!(found.iter().all(|row| row.provider != UsageProviderId::Zai));
        let http = FakeHttp::new(vec![(200, "{}".into())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &scratch.0.join("missing.json"),
            &[UsageProviderId::Zai],
            &http,
            "0.1.0",
            now(),
            &[],
            false,
        );
        assert!(http.calls().is_empty());
        assert_eq!(usage.readings.len(), 1);
        assert_eq!(usage.readings[0].state, UsageState::NeedsLite);
        assert!(usage.available.iter().any(|row| row.provider == UsageProviderId::Zai && row.needs_lite));
    }

    #[test]
    fn zai_from_lite_snapshot_is_used() {
        let scratch = Scratch::new("usage-zai-lite");
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        write_snapshot(&snapshot, written, "lite", vec![snapshot_provider("zai", written, 55.0)]);
        let http = FakeHttp::new(vec![(200, "{}".into())]);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &snapshot,
            &[UsageProviderId::Zai],
            &http,
            "0.1.0",
            written + Duration::from_secs(30),
            &[],
            false,
        );
        assert!(http.calls().is_empty());
        assert_eq!(usage.readings[0].source, UsageSource::Lite);
        assert_eq!(usage.readings[0].windows[0].used_percent, 55.0);
        assert!(usage.available.iter().any(|row| row.provider == UsageProviderId::Zai && !row.needs_lite && row.signed_in));
    }

    #[test]
    fn claude_credentials_file_without_a_token_is_signin() {
        let scratch = Scratch::new("usage-claude-empty");
        write(
            &scratch.0.join(".claude").join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"","refreshToken":"secret-refresh"}}"#,
        );
        let found = detect(&scratch.0, Os::Other);
        let claude = found.iter().find(|row| row.provider == UsageProviderId::Claude).expect("claude");
        assert!(!claude.signed_in);
        assert!(!claude.unavailable);
        let usage = refresh(
            &scratch.0,
            Os::Other,
            &scratch.0.join("missing.json"),
            &[UsageProviderId::Claude],
            &FakeHttp::new(vec![]),
            "0.1.0",
            now(),
            &[],
            false,
        );
        assert_eq!(usage.readings[0].state, UsageState::Signin);
        let listed = usage.available.iter().find(|row| row.provider == UsageProviderId::Claude).expect("available");
        assert!(!listed.signed_in);
    }

    #[test]
    fn creds_debug_redacts_the_token() {
        let scratch = Scratch::new("usage-debug");
        let creds = read_claude_creds(&claude_creds(&scratch.0)).expect("creds");
        let text = format!("{creds:?}");
        assert!(!text.contains("secret-claude-token"));
        assert!(!text.contains("secret-refresh"));
        assert!(text.contains("<redacted>"));
    }

    #[test]
    fn poller_waits_ten_minutes_then_backs_off_twenty_then_sixty() {
        let scratch = Scratch::new("usage-cadence");
        claude_creds(&scratch.0);
        let missing = scratch.0.join("missing.json");
        let t0 = now();
        let mut poller = UsagePoller::default();
        let ok = FakeHttp::new(vec![(200, claude_body())]);
        assert!(poller.due(t0, &[UsageProviderId::Claude]));
        assert!(poller.poll(
            &scratch.0, Os::Other, &missing, &[UsageProviderId::Claude], &ok, "0.1.0", t0, false, false, false,
        ));
        assert!(!poller.due(t0 + Duration::from_secs(9 * 60), &[UsageProviderId::Claude]));
        assert!(poller.due(t0 + Duration::from_secs(10 * 60), &[UsageProviderId::Claude]));

        let err1 = FakeHttp::new(vec![(429, "nope".into())]);
        let t1 = t0 + Duration::from_secs(10 * 60);
        assert!(poller.poll(
            &scratch.0, Os::Other, &missing, &[UsageProviderId::Claude], &err1, "0.1.0", t1, false, false, false,
        ));
        assert!(!poller.due(t1 + Duration::from_secs(19 * 60), &[UsageProviderId::Claude]));
        assert!(poller.due(t1 + Duration::from_secs(20 * 60), &[UsageProviderId::Claude]));

        let err2 = FakeHttp::new(vec![(429, "nope".into())]);
        let t2 = t1 + Duration::from_secs(20 * 60);
        poller.poll(
            &scratch.0, Os::Other, &missing, &[UsageProviderId::Claude], &err2, "0.1.0", t2, false, false, false,
        );
        assert!(!poller.due(t2 + Duration::from_secs(59 * 60), &[UsageProviderId::Claude]));
        assert!(poller.due(t2 + Duration::from_secs(60 * 60), &[UsageProviderId::Claude]));
    }

    #[test]
    fn retry_after_reads_seconds_and_caps_at_six_hours() {
        assert_eq!(parse_retry_after("2401"), Some(Duration::from_secs(2401)));
        assert_eq!(parse_retry_after(" 60 "), Some(Duration::from_secs(60)));
        assert_eq!(parse_retry_after("999999"), Some(Duration::from_secs(6 * 60 * 60)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-5"), None);
        assert_eq!(parse_retry_after(""), None);
    }

    #[test]
    fn rate_limited_claude_is_held_for_retry_after() {
        let scratch = Scratch::new("usage-retry-probe");
        let creds = read_claude_creds(&claude_creds(&scratch.0)).expect("creds");
        let reading = probe(UsageProviderId::Claude, &creds, &FakeHttp::replies(vec![limited(2401)]), "0.1.0", &[], now());
        assert_eq!(reading.state, UsageState::Error);
        assert_eq!(reading.retry_until, Some(now() + Duration::from_secs(2401)));
        let plain = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(429, "{}".into())]), "0.1.0", &[], now());
        assert_eq!(plain.retry_until, None, "no header: the usual backoff applies");
        let ok = probe(UsageProviderId::Claude, &creds, &FakeHttp::new(vec![(200, claude_body())]), "0.1.0", &[], now());
        assert_eq!(ok.retry_until, None);
    }

    #[test]
    fn held_provider_gets_no_request_until_retry_after_ends() {
        let scratch = Scratch::new("usage-retry-hold");
        claude_creds(&scratch.0);
        let missing = scratch.0.join("missing.json");
        let picks = [UsageProviderId::Claude];
        let first = FakeHttp::replies(vec![limited(2401)]);
        let held = refresh(&scratch.0, Os::Other, &missing, &picks, &first, "0.1.0", now(), &[], false);
        assert_eq!(first.calls().len(), 1);

        let quiet = FakeHttp::new(vec![]);
        let later = now() + Duration::from_secs(2400);
        let still = refresh(&scratch.0, Os::Other, &missing, &picks, &quiet, "0.1.0", later, &held.readings, false);
        assert!(quiet.calls().is_empty(), "no request while Anthropic asked Mini to wait");
        assert_eq!(still.readings, held.readings);

        let again = FakeHttp::new(vec![(200, claude_body())]);
        let after = now() + Duration::from_secs(2401);
        let back = refresh(&scratch.0, Os::Other, &missing, &picks, &again, "0.1.0", after, &held.readings, false);
        assert_eq!(again.calls().len(), 1);
        assert_eq!(back.readings[0].state, UsageState::Ok);
        assert_eq!(back.readings[0].retry_until, None);
    }

    #[test]
    fn poller_waits_out_retry_after_when_longer_than_backoff() {
        let scratch = Scratch::new("usage-retry-cadence");
        claude_creds(&scratch.0);
        let missing = scratch.0.join("missing.json");
        let picks = [UsageProviderId::Claude];
        let t0 = now();
        let mut poller = UsagePoller::default();
        let limited_http = FakeHttp::replies(vec![limited(2401)]);
        poller.poll(&scratch.0, Os::Other, &missing, &picks, &limited_http, "0.1.0", t0, false, false, false);
        assert!(!poller.due(t0 + Duration::from_secs(20 * 60), &picks), "20-minute backoff is too early");
        assert!(poller.due(t0 + Duration::from_secs(2401), &picks));

        // Opening Usage settings forces a poll: still no request, and the hold end stays the next check.
        let forced = FakeHttp::new(vec![]);
        let t1 = t0 + Duration::from_secs(5 * 60);
        poller.poll(&scratch.0, Os::Other, &missing, &picks, &forced, "0.1.0", t1, false, false, true);
        assert!(forced.calls().is_empty());
        assert!(!poller.due(t0 + Duration::from_secs(2400), &picks));
        assert!(poller.due(t0 + Duration::from_secs(2401), &picks));
    }

    #[test]
    fn short_retry_after_keeps_the_usual_backoff() {
        let scratch = Scratch::new("usage-retry-short");
        claude_creds(&scratch.0);
        let missing = scratch.0.join("missing.json");
        let picks = [UsageProviderId::Claude];
        let t0 = now();
        let mut poller = UsagePoller::default();
        poller.poll(&scratch.0, Os::Other, &missing, &picks, &FakeHttp::replies(vec![limited(60)]), "0.1.0", t0, false, false, false);
        assert!(!poller.due(t0 + Duration::from_secs(19 * 60), &picks));
        assert!(poller.due(t0 + Duration::from_secs(20 * 60), &picks));
    }
}
