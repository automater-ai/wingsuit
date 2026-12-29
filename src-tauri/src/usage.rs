// SPDX-License-Identifier: MPL-2.0
//! Plan-usage readings for up to `MAX_USAGE_PROVIDERS`, powered locally by
//! Automater Lite's pre-redacted `usage-snapshot.json` in the shared state dir.
//!
//! Mini never reads AI provider OAuth credential files and never makes direct
//! HTTP requests to vendor quota endpoints. When Automater Lite is installed
//! and writes a fresh snapshot (≤ 15 minutes old), Mini streams those readings
//! automatically into the bar and Recall MCP cache.

use crate::paths::Os;
use automater_std::time::{format_description::well_known::Rfc3339, OffsetDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(15 * 60);
/// Local disk check interval for Lite's shared `usage-snapshot.json` (zero network I/O).
const POLL_INTERVAL: Duration = Duration::from_secs(60);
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
}

fn sanitize_metadata(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_METADATA_CHARS).collect())
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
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
    let windows = ["five_hour", "weekly"]
        .into_iter()
        .filter_map(|id| {
            let w = reading.windows.iter().find(|w| w.id == id)?;
            Some(UsageWindow {
                id: id.into(),
                label: if id == "weekly" { "Weekly" } else { "5-hour" }.into(),
                used_percent: clamp_percent(w.used_percent),
                resets_at: w.resets_at.as_deref().and_then(timestamp),
            })
        })
        .collect();
    UsageReading {
        provider: reading.provider,
        label: reading.provider.label().into(),
        source: reading.source,
        state: reading.state,
        windows,
        checked_at: reading.checked_at.as_deref().and_then(timestamp),
        plan: None,
        email_masked: None,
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
/// stayed connected across a provider change. Never initiates network requests.
fn ring_snapshot(dir: &Path, now: SystemTime) -> Value {
    let picks = crate::settings::load(&crate::settings::settings_path(dir)).usage_providers;
    if picks.is_empty() {
        return serde_json::json!({
            "readings": [],
            "hint": "Install or open Automater Lite and select up to six providers in Mini Settings."
        });
    }
    let cached: Vec<UsageReading> = fs::read(dir.join(RING_CACHE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let readings: Vec<Value> = picks
        .into_iter()
        .map(|provider| {
            let Some(row) = cached.iter().find(|r| r.provider == provider) else {
                return serde_json::json!({"provider": provider, "state": "pending", "windows": []});
            };
            let mut ring = public_ring(row);
            let current = ring
                .checked_at
                .as_deref()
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
        })
        .collect();
    let mut result = serde_json::json!({"readings": readings});
    if readings.iter().any(|r| r["state"] == "pending" || r["state"] == "stale") {
        result["hint"] = Value::from("Open Automater Lite and Mini to refresh usage rings.");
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

fn now_rfc3339(now: SystemTime) -> String {
    OffsetDateTime::from(now)
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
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

fn available_list(snapshot: Option<&Snapshot>, now: SystemTime) -> Vec<UsageAvailable> {
    CANONICAL_USAGE_ORDER
        .into_iter()
        .map(|id| {
            let fresh_row = snapshot.and_then(|file| {
                file.providers.iter().find(|row| {
                    UsageProviderId::parse(&row.provider) == Some(id) && snapshot_row_fresh(row, now)
                })
            });
            match fresh_row {
                Some(row) => UsageAvailable {
                    provider: id,
                    label: if row.label.is_empty() { id.label().to_string() } else { row.label.clone() },
                    signed_in: true,
                    needs_lite: false,
                },
                None => UsageAvailable {
                    provider: id,
                    label: id.label().to_string(),
                    signed_in: false,
                    needs_lite: true,
                },
            }
        })
        .collect()
}

/// One local refresh: reads Automater Lite's shared `usage-snapshot.json` only
/// (zero credential reads, zero network calls). Collects up to 6 targets:
/// user `picks` in order first, then any additional fresh Lite providers in
/// canonical V13 display order. Picked providers absent from a fresh Lite
/// snapshot report `UsageState::NeedsLite`.
pub fn refresh(
    snapshot_path: &Path,
    picks: &[UsageProviderId],
    now: SystemTime,
    lite_running: bool,
) -> MiniUsage {
    let snapshot = read_lite_snapshot(snapshot_path, now);
    let available = available_list(snapshot.as_ref(), now);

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
                };
            }
            UsageReading {
                provider: *id,
                label: id.label().to_string(),
                source: UsageSource::Lite,
                state: UsageState::NeedsLite,
                windows: Vec::new(),
                checked_at: Some(now_rfc3339(now)),
                plan: None,
                email_masked: None,
            }
        })
        .collect();
    MiniUsage { available, readings, lite_running }
}

pub struct UsagePoller {
    usage: MiniUsage,
    last_run: Option<SystemTime>,
}

impl Default for UsagePoller {
    fn default() -> Self {
        Self { usage: MiniUsage::default(), last_run: None }
    }
}

impl UsagePoller {
    pub fn snapshot(&self) -> MiniUsage {
        self.usage.clone()
    }

    pub fn due(&self, now: SystemTime, _picks: &[UsageProviderId]) -> bool {
        match self.last_run {
            None => true,
            Some(last) => now.duration_since(last).map_or(true, |waited| waited >= POLL_INTERVAL),
        }
    }

    pub fn mark_due(&mut self) {
        self.last_run = None;
    }

    pub fn store(&mut self, now: SystemTime, next: MiniUsage) -> bool {
        self.last_run = Some(now);
        if next == self.usage {
            false
        } else {
            self.usage = next;
            true
        }
    }

    /// Run a local snapshot refresh when due, unless a take is listening or
    /// transcribing. Returns whether `usage` changed.
    #[allow(dead_code)]
    pub fn poll(
        &mut self,
        snapshot_path: &Path,
        picks: &[UsageProviderId],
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
        let next = refresh(snapshot_path, picks, now, lite_running);
        self.store(now, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{self, tests::Scratch};
    use std::time::UNIX_EPOCH;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_784_150_000)
    }

    fn rfc(at: SystemTime) -> String {
        OffsetDateTime::from(at).format(&Rfc3339).expect("rfc3339")
    }

    fn write_file(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }

    #[test]
    fn missing_or_stale_snapshot_returns_empty_readings_for_empty_picks_and_needs_lite_for_picked() {
        let scratch = Scratch::new("usage-lite-missing");
        let missing = scratch.0.join("missing.json");

        let empty = refresh(&missing, &[], now(), false);
        assert!(empty.readings.is_empty());
        assert_eq!(empty.available.len(), CANONICAL_USAGE_ORDER.len());
        assert!(empty.available.iter().all(|row| !row.signed_in && row.needs_lite));

        let picked = refresh(&missing, &[UsageProviderId::Claude, UsageProviderId::Codex], now(), false);
        assert_eq!(picked.readings.len(), 2);
        assert!(picked.readings.iter().all(|row| row.source == UsageSource::Lite && row.state == UsageState::NeedsLite));

        // Stale snapshot (> 15 min old) is treated as absent.
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let stale = now() - Duration::from_secs(16 * 60);
        write_file(
            &snapshot,
            &serde_json::json!({
                "version": 1,
                "writtenAt": rfc(stale),
                "writer": "lite",
                "providers": [{
                    "provider": "claude",
                    "label": "Claude",
                    "capturedAt": rfc(stale),
                    "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": 42.0, "resetsAt": null }]
                }]
            })
            .to_string(),
        );
        let after_stale = refresh(&snapshot, &[UsageProviderId::Claude], now(), true);
        assert_eq!(after_stale.readings[0].state, UsageState::NeedsLite);
    }

    #[test]
    fn fresh_lite_snapshot_collects_up_to_six_in_canonical_order_and_respects_user_picks_first() {
        let scratch = Scratch::new("usage-lite-six");
        let snapshot = scratch.0.join("shared").join(paths::USAGE_SNAPSHOT_FILE);
        let written = now();
        let make_row = |id: &str, pct: f64, plan: &str, email: &str| {
            serde_json::json!({
                "provider": id,
                "label": "",
                "capturedAt": rfc(written),
                "plan": plan,
                "emailMasked": email,
                "windows": [{ "id": "five_hour", "label": "5-hour", "usedPercent": pct, "resetsAt": null }]
            })
        };
        write_file(
            &snapshot,
            &serde_json::json!({
                "version": 1,
                "writtenAt": rfc(written),
                "writer": "lite",
                "providers": [
                    make_row("zai", 91.0, "Pro", "z***@automater.ai"),
                    make_row("antigravity", 62.0, "Ultra", "a***@automater.ai"),
                    make_row("grok-bot", 48.0, "SuperGrok", "b***@automater.ai"),
                    make_row("grok", 33.0, "SuperGrok", "g***@automater.ai"),
                    make_row("kimi", 20.0, "Max", "k***@automater.ai"),
                    make_row("codex", 15.0, "Plus", "x***@automater.ai"),
                    make_row("claude", 72.0, "Max\n5x", "r***@automater.ai")
                ]
            })
            .to_string(),
        );

        let auto = refresh(&snapshot, &[], written + Duration::from_secs(60), true);
        assert_eq!(auto.readings.len(), MAX_USAGE_PROVIDERS);
        let ids: Vec<UsageProviderId> = auto.readings.iter().map(|r| r.provider).collect();
        assert_eq!(
            ids,
            vec![
                UsageProviderId::Claude,
                UsageProviderId::Codex,
                UsageProviderId::Kimi,
                UsageProviderId::Grok,
                UsageProviderId::GrokBot,
                UsageProviderId::Antigravity,
            ]
        );
        assert!(auto.readings.iter().all(|r| r.source == UsageSource::Lite && r.state == UsageState::Ok));
        assert_eq!(auto.readings[0].plan.as_deref(), Some("Max5x"));
        assert_eq!(auto.readings[0].email_masked.as_deref(), Some("r***@automater.ai"));

        // Explicit user pick appears first even if it would otherwise be 7th.
        let picked = refresh(&snapshot, &[UsageProviderId::Zai], written + Duration::from_secs(60), true);
        assert_eq!(picked.readings.len(), MAX_USAGE_PROVIDERS);
        assert_eq!(picked.readings[0].provider, UsageProviderId::Zai);
    }

    #[test]
    fn mcp_ring_snapshot_redacts_plan_and_email_and_hides_stale_values() {
        let scratch = Scratch::new("usage-mcp-cache");
        let t = now();
        let settings_path = crate::settings::settings_path(&scratch.0);
        write_file(&settings_path, r#"{"usageProviders":["claude","codex"]}"#);

        let reading = UsageReading {
            provider: UsageProviderId::Claude,
            label: "Claude".into(),
            source: UsageSource::Lite,
            state: UsageState::Ok,
            windows: vec![UsageWindow {
                id: "five_hour".into(),
                label: "5-hour".into(),
                used_percent: 55.0,
                resets_at: None,
            }],
            checked_at: Some(rfc(t)),
            plan: Some("Max".into()),
            email_masked: Some("r***@automater.ai".into()),
        };
        cache_rings(&scratch.0, &[reading]);

        let fresh_snap = ring_snapshot(&scratch.0, t + Duration::from_secs(60));
        assert_eq!(fresh_snap["readings"][0]["state"], "ok");
        assert_eq!(fresh_snap["readings"][0]["windows"][0]["usedPercent"], 55.0);
        assert!(fresh_snap["readings"][0].get("plan").is_none());
        assert!(fresh_snap["readings"][0].get("emailMasked").is_none());
        assert_eq!(fresh_snap["readings"][1]["state"], "pending");

        let stale_snap = ring_snapshot(&scratch.0, t + Duration::from_secs(20 * 60));
        assert_eq!(stale_snap["readings"][0]["state"], "stale");
        assert_eq!(stale_snap["readings"][0]["windows"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn poller_waits_for_interval_unless_forced_and_skips_when_dictation_busy() {
        let scratch = Scratch::new("usage-poller");
        let missing = scratch.0.join("missing.json");
        let mut poller = UsagePoller::default();
        let t = now();

        assert!(!poller.poll(&missing, &[], t, true, false, false));
        assert!(poller.poll(&missing, &[], t, false, false, false));
        assert!(!poller.poll(&missing, &[], t + Duration::from_secs(30), false, false, false));
        assert!(poller.due(t + POLL_INTERVAL, &[]));
    }
}
