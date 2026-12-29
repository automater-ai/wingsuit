// SPDX-License-Identifier: MPL-2.0
//! Anonymous, read-only public Model Speeds & AI News headline fetchers for
//! official, non-local-only builds of Automater Mini.
//!
//! Strict OSS Community & privacy guarantees:
//! - Community builds (`official == false`) NEVER touch the network here.
//! - Local-only Wingsuit modes (`local_only == true`) NEVER touch the network here.
//! - Zero auth headers, zero cookies, no redirects, strict body/item/timeout caps.

use crate::{state::TickerNewsItem, usage::UsageProviderId};
use automater_std::time::{format_description::well_known::Rfc3339, OffsetDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const MODEL_SPEEDS_URL: &str = "https://api.automater.ai/api/public/model-speeds";
const MODEL_SPEEDS_API_FALLBACK_URL: &str = "https://app.automater.ai/api/public/model-speeds";
pub const PUBLIC_NEWS_URL: &str = "https://api.automater.ai/api/public/news/feeds/headlines";
const PUBLIC_NEWS_API_FALLBACK_URL: &str = "https://app.automater.ai/api/public/news/feeds/headlines";

pub const SPEEDS_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
#[cfg(test)]
pub const PUBLIC_NEWS_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
#[cfg(feature = "official")]
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_SPEEDS_BODY_BYTES: usize = 512 * 1024;
pub const MAX_NEWS_BODY_BYTES: usize = 256 * 1024;
pub const MAX_PARSED_SPEED_ROWS: usize = 64;
pub const MAX_SELECTED_SPEED_ROWS: usize = 12;
pub const MAX_SPEED_HISTORY_POINTS: usize = 12;
pub const MAX_PUBLIC_NEWS_ITEMS: usize = 12;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpeedPoint {
    pub at_ms: i64,
    pub tokens_per_second: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpeedRow {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_provider_id: Option<UsageProviderId>,
    pub model: String,
    pub first_token_ms: Option<f64>,
    pub tokens_per_second: Option<f64>,
    pub measured_at_ms: i64,
    pub samples: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<ModelSpeedPoint>>,
}

/// Maps a public model-speeds publisher slug to Mini's [`UsageProviderId`].
pub fn map_publisher_to_usage_provider(provider: &str) -> Option<UsageProviderId> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "anthropic" => Some(UsageProviderId::Claude),
        "openai" => Some(UsageProviderId::Codex),
        "google" => Some(UsageProviderId::Antigravity),
        "x-ai" | "xai" => Some(UsageProviderId::Grok),
        "moonshotai" | "moonshot" | "kimi" => Some(UsageProviderId::Kimi),
        "z-ai" | "zai" | "zhipu" => Some(UsageProviderId::Zai),
        _ => None,
    }
}

/// Bounded anonymous HTTP getter for public feeds. Never sends auth or cookies.
pub trait PublicFeedHttp: Send + Sync {
    fn get_bounded(&self, url: &str, max_bytes: usize, user_agent: &str) -> Result<Vec<u8>, String>;
}

/// Used by Community builds and test hosts: never touches the network.
pub struct NoPublicFeedHttp;

impl PublicFeedHttp for NoPublicFeedHttp {
    fn get_bounded(
        &self,
        _url: &str,
        _max_bytes: usize,
        _user_agent: &str,
    ) -> Result<Vec<u8>, String> {
        Err("no_http".into())
    }
}

#[cfg(feature = "official")]
pub struct ReqwestPublicFeedHttp {
    client: automater_std::http::blocking::Client,
}

#[cfg(feature = "official")]
impl ReqwestPublicFeedHttp {
    pub fn new() -> Self {
        let client = automater_std::http::blocking::Client::builder()
            .redirect(automater_std::http::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| automater_std::http::blocking::Client::new());
        Self { client }
    }
}

#[cfg(feature = "official")]
impl PublicFeedHttp for ReqwestPublicFeedHttp {
    fn get_bounded(
        &self,
        url: &str,
        max_bytes: usize,
        user_agent: &str,
    ) -> Result<Vec<u8>, String> {
        use std::io::Read;
        let response = self
            .client
            .get(url)
            .header("Accept", "application/json")
            .header("User-Agent", user_agent)
            .send()
            .map_err(|_| "public_feed_request_failed".to_string())?;
        if !response.status().is_success() {
            return Err("public_feed_http_status".to_string());
        }
        if response
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err("public_feed_too_large".to_string());
        }
        let mut bytes = Vec::new();
        response
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| "public_feed_read_failed".to_string())?;
        if bytes.len() > max_bytes {
            return Err("public_feed_too_large".to_string());
        }
        Ok(bytes)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpeedPoint {
    at_ms: i64,
    tokens_per_second: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSpeedRow {
    provider: String,
    model: String,
    #[serde(default)]
    first_token_ms: Option<f64>,
    #[serde(default)]
    tokens_per_second: Option<f64>,
    measured_at_ms: i64,
    samples: u32,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    history: Vec<RawSpeedPoint>,
}

#[derive(Deserialize)]
struct RawSpeedResponse {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    rows: Vec<RawSpeedRow>,
}

fn valid_positive(value: Option<f64>, max: f64) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v > 0.0 && *v <= max)
}

fn now_millis(now: SystemTime) -> i64 {
    now.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parses, validates, maps, and ranks public model-speed rows.
/// Enforces body limit (`<= 512 KiB`), max 64 parsed rows, max 12 selected rows
/// (preferring top speed per mapped provider plus top overall models), and max 12
/// sparkline history points per row.
pub fn parse_model_speeds(body: &[u8], now: SystemTime) -> Option<Vec<ModelSpeedRow>> {
    if body.len() > MAX_SPEEDS_BODY_BYTES {
        return None;
    }
    let response: RawSpeedResponse = serde_json::from_slice(body).ok()?;
    match response.status.as_deref() {
        Some("unavailable") => return Some(Vec::new()),
        None | Some("ready") => {}
        Some(_) => return None,
    }
    let now_ms = now_millis(now);
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    for raw in response.rows {
        if candidates.len() >= MAX_PARSED_SPEED_ROWS {
            break;
        }
        let provider = raw.provider.trim();
        let model = raw.model.trim();
        if provider.is_empty()
            || model.is_empty()
            || provider.len() > 64
            || model.len() > 128
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/:".contains(&b))
        {
            continue;
        }
        let first_token_ms = valid_positive(raw.first_token_ms, 600_000.0);
        let tokens_per_second = valid_positive(raw.tokens_per_second, 1_000_000.0);
        if first_token_ms.is_none() && tokens_per_second.is_none() {
            continue;
        }
        if raw.samples == 0 || raw.samples > 100_000 {
            continue;
        }
        if raw.measured_at_ms <= 0 || (now_ms > 0 && raw.measured_at_ms > now_ms + 300_000) {
            continue;
        }
        let dedup_key = (provider.to_ascii_lowercase(), model.to_ascii_lowercase());
        if !seen.insert(dedup_key) {
            continue;
        }
        let source = match raw.source.as_deref().map(str::trim) {
            Some(s @ ("llm-bench" | "hosted" | "mixed")) => Some(s.to_string()),
            _ => None,
        };
        let mut history: Vec<ModelSpeedPoint> = raw
            .history
            .into_iter()
            .filter(|pt| {
                pt.at_ms > 0
                    && pt.at_ms <= raw.measured_at_ms
                    && pt.tokens_per_second.is_finite()
                    && pt.tokens_per_second > 0.0
                    && pt.tokens_per_second <= 1_000_000.0
            })
            .map(|pt| ModelSpeedPoint {
                at_ms: pt.at_ms,
                tokens_per_second: pt.tokens_per_second,
            })
            .collect();
        history.sort_by_key(|pt| pt.at_ms);
        if history.len() > MAX_SPEED_HISTORY_POINTS {
            let drop_count = history.len() - MAX_SPEED_HISTORY_POINTS;
            history.drain(0..drop_count);
        }
        candidates.push(ModelSpeedRow {
            provider: provider.to_string(),
            usage_provider_id: map_publisher_to_usage_provider(provider),
            model: model.to_string(),
            first_token_ms,
            tokens_per_second,
            measured_at_ms: raw.measured_at_ms,
            samples: raw.samples,
            source,
            history: (!history.is_empty()).then_some(history),
        });
    }
    Some(select_top_speed_rows(candidates))
}

fn compare_speed_rows(a: &ModelSpeedRow, b: &ModelSpeedRow) -> std::cmp::Ordering {
    match (a.tokens_per_second, b.tokens_per_second) {
        (Some(ta), Some(tb)) => tb.total_cmp(&ta),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => match (a.first_token_ms, b.first_token_ms) {
            (Some(fa), Some(fb)) => fa.total_cmp(&fb),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        },
    }
    .then_with(|| b.measured_at_ms.cmp(&a.measured_at_ms))
    .then_with(|| b.samples.cmp(&a.samples))
    .then_with(|| a.model.cmp(&b.model))
}

fn select_top_speed_rows(mut candidates: Vec<ModelSpeedRow>) -> Vec<ModelSpeedRow> {
    candidates.sort_by(compare_speed_rows);
    let mut selected = Vec::with_capacity(candidates.len().min(MAX_SELECTED_SPEED_ROWS));
    let mut picked_indices = HashSet::new();

    // Pass 1: guarantee the fastest model for each mapped provider is represented.
    const MAPPED_PROVIDERS: [UsageProviderId; 6] = [
        UsageProviderId::Claude,
        UsageProviderId::Codex,
        UsageProviderId::Kimi,
        UsageProviderId::Grok,
        UsageProviderId::Antigravity,
        UsageProviderId::Zai,
    ];
    for provider in MAPPED_PROVIDERS {
        if selected.len() >= MAX_SELECTED_SPEED_ROWS {
            break;
        }
        if let Some((idx, row)) = candidates
            .iter()
            .enumerate()
            .find(|(idx, row)| !picked_indices.contains(idx) && row.usage_provider_id == Some(provider))
        {
            picked_indices.insert(idx);
            selected.push(row.clone());
        }
    }

    // Pass 2: fill remaining slots with top overall models.
    for (idx, row) in candidates.into_iter().enumerate() {
        if selected.len() >= MAX_SELECTED_SPEED_ROWS {
            break;
        }
        if picked_indices.insert(idx) {
            selected.push(row);
        }
    }
    selected.sort_by(compare_speed_rows);
    selected
}

/// Strictly validates an `https://` URL (no userinfo, no control chars or whitespace,
/// bounded host & length).
pub(crate) fn validate_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() > 2048 || !trimmed.starts_with("https://") {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = &trimmed["https://".len()..];
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty()
        || !host.contains('.')
        || host.starts_with('.')
        || host.ends_with('.')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    if let Some(port) = port {
        if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some(trimmed.to_string())
}

fn safe_newsroom_slug(raw: &str) -> Option<&str> {
    let slug = raw.trim();
    if slug.is_empty() || slug.len() > 220 {
        return None;
    }
    let first = *slug.as_bytes().first()?;
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return None;
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(slug)
}

fn clean_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn format_news_age(published_raw: &str, now: SystemTime) -> Option<String> {
    let published = OffsetDateTime::parse(published_raw.trim(), &Rfc3339).ok()?;
    let now_dt = OffsetDateTime::from(now);
    let secs = (now_dt - published).whole_seconds();
    if secs < 60 {
        Some("now".to_string())
    } else if secs < 3600 {
        Some(format!("{}m", secs / 60))
    } else if secs < 86_400 {
        Some(format!("{}h", secs / 3600))
    } else {
        Some(format!("{}d", secs / 86_400))
    }
}

/// Parses public AI news headlines from `/api/public/news/feeds/headlines`
/// (supports `{ articles: [{ slug, title, publishedAt }] }` as well as
/// `{ items | stories | feed.items }` arrays).
pub fn parse_public_news(body: &[u8], now: SystemTime) -> Option<Vec<TickerNewsItem>> {
    if body.len() > MAX_NEWS_BODY_BYTES {
        return None;
    }
    let val: Value = serde_json::from_slice(body).ok()?;
    let (items, default_source) = if let Some(arr) = val.get("articles").and_then(Value::as_array) {
        (arr, "Automater News")
    } else if let Some(arr) = val
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| val.get("stories").and_then(Value::as_array))
        .or_else(|| {
            val.get("feed")
                .and_then(|f| f.get("items").or_else(|| f.get("stories")))
                .and_then(Value::as_array)
        })
        .or_else(|| val.as_array())
    {
        (arr, "AI News")
    } else {
        return None;
    };

    let mut out = Vec::with_capacity(items.len().min(MAX_PUBLIC_NEWS_ITEMS));
    for item in items {
        if out.len() >= MAX_PUBLIC_NEWS_ITEMS {
            break;
        }
        let Some(raw_title) = item
            .get("title")
            .or_else(|| item.get("headline"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let title = clean_text(raw_title, 120);
        if title.is_empty() {
            continue;
        }
        let raw_source = item
            .get("source")
            .or_else(|| item.get("sourceName"))
            .and_then(Value::as_str)
            .or_else(|| item.get("author").and_then(|a| a.get("name")).and_then(Value::as_str))
            .or_else(|| {
                item.get("_automater")
                    .and_then(|a| a.get("source_name"))
                    .and_then(Value::as_str)
            })
            .unwrap_or(default_source);
        let source = clean_text(raw_source, 40);
        let url = item
            .get("url")
            .or_else(|| item.get("external_url"))
            .or_else(|| item.get("link"))
            .and_then(Value::as_str)
            .and_then(validate_https_url)
            .or_else(|| {
                item.get("slug")
                    .and_then(Value::as_str)
                    .and_then(safe_newsroom_slug)
                    .map(|slug| format!("https://automater.ai/news/{slug}/"))
            });
        let age_label = item
            .get("publishedAt")
            .or_else(|| item.get("published_at"))
            .or_else(|| item.get("date_published"))
            .and_then(Value::as_str)
            .and_then(|raw| format_news_age(raw, now));
        out.push(TickerNewsItem {
            title,
            source: if source.is_empty() {
                default_source.to_string()
            } else {
                source
            },
            url,
            age_label,
        });
    }
    Some(out)
}

fn fetch_with_fallback<T>(
    http: &dyn PublicFeedHttp,
    primary_url: &str,
    fallback_url: &str,
    max_bytes: usize,
    user_agent: &str,
    parse: impl Fn(&[u8]) -> Option<T>,
) -> Option<T> {
    if let Ok(bytes) = http.get_bounded(primary_url, max_bytes, user_agent) {
        if let Some(parsed) = parse(&bytes) {
            return Some(parsed);
        }
    }
    let bytes = http
        .get_bounded(fallback_url, max_bytes, user_agent)
        .ok()?;
    parse(&bytes)
}

#[derive(Default)]
pub struct ModelSpeedsPoller {
    rows: Vec<ModelSpeedRow>,
    fetched_at: Option<SystemTime>,
}

impl ModelSpeedsPoller {
    pub fn snapshot(&self) -> Vec<ModelSpeedRow> {
        self.rows.clone()
    }

    pub fn due(&self, now: SystemTime) -> bool {
        self.fetched_at.map_or(true, |checked| {
            now.duration_since(checked)
                .map_or(true, |elapsed| elapsed >= SPEEDS_CACHE_TTL)
        })
    }

    pub fn clear(&mut self) -> bool {
        let had = !self.rows.is_empty() || self.fetched_at.is_some();
        self.rows.clear();
        self.fetched_at = None;
        had
    }

    pub fn store(&mut self, now: SystemTime, next: Vec<ModelSpeedRow>) -> bool {
        self.fetched_at = Some(now);
        if self.rows == next {
            false
        } else {
            self.rows = next;
            true
        }
    }
}

/// Fetches public model speeds ONLY when `official && !local_only`.
pub fn fetch_model_speeds(
    official: bool,
    local_only: bool,
    http: &dyn PublicFeedHttp,
    version: &str,
    now: SystemTime,
) -> Option<Vec<ModelSpeedRow>> {
    if !official || local_only {
        return None;
    }
    let ua = crate::usage::user_agent(version);
    fetch_with_fallback(
        http,
        MODEL_SPEEDS_URL,
        MODEL_SPEEDS_API_FALLBACK_URL,
        MAX_SPEEDS_BODY_BYTES,
        &ua,
        |bytes| parse_model_speeds(bytes, now),
    )
}

#[derive(Default)]
pub struct PublicNewsPoller {
    items: Vec<TickerNewsItem>,
    fetched_at: Option<SystemTime>,
}

impl PublicNewsPoller {
    pub fn snapshot(&self) -> Vec<TickerNewsItem> {
        self.items.clone()
    }

    #[cfg(test)]
    pub fn due(&self, now: SystemTime) -> bool {
        self.fetched_at.map_or(true, |checked| {
            now.duration_since(checked)
                .map_or(true, |elapsed| elapsed >= PUBLIC_NEWS_CACHE_TTL)
        })
    }

    pub fn clear(&mut self) -> bool {
        let had = !self.items.is_empty() || self.fetched_at.is_some();
        self.items.clear();
        self.fetched_at = None;
        had
    }

    pub fn store(&mut self, now: SystemTime, next: Vec<TickerNewsItem>) -> bool {
        self.fetched_at = Some(now);
        if self.items == next {
            false
        } else {
            self.items = next;
            true
        }
    }
}

/// Fetches public AI news headlines ONLY when `official && !local_only`.
pub fn fetch_public_news(
    official: bool,
    local_only: bool,
    http: &dyn PublicFeedHttp,
    version: &str,
    now: SystemTime,
) -> Option<Vec<TickerNewsItem>> {
    if !official || local_only {
        return None;
    }
    let ua = crate::usage::user_agent(version);
    fetch_with_fallback(
        http,
        PUBLIC_NEWS_URL,
        PUBLIC_NEWS_API_FALLBACK_URL,
        MAX_NEWS_BODY_BYTES,
        &ua,
        |bytes| parse_public_news(bytes, now),
    )
}

/// Merges Lite's local cached news with optional public news fallback/supplement,
/// deduplicating by normalized title and capping at [`MAX_PUBLIC_NEWS_ITEMS`] (12).
pub fn merge_news_headlines(
    local: Vec<TickerNewsItem>,
    public: Vec<TickerNewsItem>,
) -> Vec<TickerNewsItem> {
    let mut out = Vec::with_capacity(MAX_PUBLIC_NEWS_ITEMS);
    let mut seen = HashSet::new();
    for item in local.into_iter().chain(public) {
        if out.len() >= MAX_PUBLIC_NEWS_ITEMS {
            break;
        }
        let key = item.title.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    pub(crate) struct FakeFeedHttp {
        pub calls: Mutex<Vec<(String, usize, String)>>,
        pub response: Mutex<Result<Vec<u8>, String>>,
    }

    impl FakeFeedHttp {
        pub(crate) fn ok(body: Vec<u8>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                response: Mutex::new(Ok(body)),
            }
        }

        pub(crate) fn calls(&self) -> Vec<(String, usize, String)> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl PublicFeedHttp for FakeFeedHttp {
        fn get_bounded(
            &self,
            url: &str,
            max_bytes: usize,
            user_agent: &str,
        ) -> Result<Vec<u8>, String> {
            self.calls
                .lock()
                .expect("calls")
                .push((url.to_string(), max_bytes, user_agent.to_string()));
            self.response.lock().expect("resp").clone()
        }
    }

    fn fixed_now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_795_556_000)
    }

    #[test]
    fn community_and_local_only_builds_make_zero_network_calls() {
        let speeds_http = FakeFeedHttp::ok(
            serde_json::json!({
                "status": "ready",
                "rows": [{
                    "provider": "anthropic",
                    "model": "claude-sonnet-4-6",
                    "firstTokenMs": 420.0,
                    "tokensPerSecond": 82.0,
                    "measuredAtMs": 1_795_555_000_000i64,
                    "samples": 5
                }]
            })
            .to_string()
            .into_bytes(),
        );
        // Community build (official == false) NEVER calls automater.ai.
        assert!(fetch_model_speeds(false, false, &speeds_http, "0.1.0", fixed_now()).is_none());
        assert!(speeds_http.calls().is_empty());
        // Local-only mode NEVER calls automater.ai even in official build.
        assert!(fetch_model_speeds(true, true, &speeds_http, "0.1.0", fixed_now()).is_none());
        assert!(speeds_http.calls().is_empty());

        let news_http = FakeFeedHttp::ok(
            serde_json::json!({
                "articles": [{
                    "slug": "mini-v13",
                    "title": "Mini v13 ships",
                    "publishedAt": "2026-11-24T12:00:00Z"
                }]
            })
            .to_string()
            .into_bytes(),
        );
        assert!(fetch_public_news(false, false, &news_http, "0.1.0", fixed_now()).is_none());
        assert!(news_http.calls().is_empty());
        assert!(fetch_public_news(true, true, &news_http, "0.1.0", fixed_now()).is_none());
        assert!(news_http.calls().is_empty());
    }

    #[test]
    fn model_speeds_maps_publishers_selects_top_12_and_caps_history_and_body() {
        let now = fixed_now();
        let now_ms = now_millis(now);
        let history: Vec<Value> = (0..18)
            .map(|i| {
                serde_json::json!({
                    "atMs": now_ms - (18 - i) * 3_600_000,
                    "tokensPerSecond": 50.0 + i as f64
                })
            })
            .collect();

        let mut rows = vec![
            serde_json::json!({
                "provider": "anthropic", "model": "claude-sonnet-4-6",
                "firstTokenMs": 410.0, "tokensPerSecond": 78.5,
                "measuredAtMs": now_ms - 1000, "samples": 10, "source": "hosted",
                "history": history
            }),
            serde_json::json!({
                "provider": "openai", "model": "gpt-5",
                "firstTokenMs": 320.0, "tokensPerSecond": 92.0,
                "measuredAtMs": now_ms - 1000, "samples": 8, "source": "mixed"
            }),
            serde_json::json!({
                "provider": "google", "model": "gemini-2.5-pro",
                "firstTokenMs": 350.0, "tokensPerSecond": 115.0,
                "measuredAtMs": now_ms - 1000, "samples": 7
            }),
            serde_json::json!({
                "provider": "x-ai", "model": "grok-4",
                "firstTokenMs": 450.0, "tokensPerSecond": 84.0,
                "measuredAtMs": now_ms - 1000, "samples": 4
            }),
            serde_json::json!({
                "provider": "moonshotai", "model": "kimi-k2",
                "firstTokenMs": 500.0, "tokensPerSecond": 66.0,
                "measuredAtMs": now_ms - 1000, "samples": 5
            }),
            serde_json::json!({
                "provider": "z-ai", "model": "glm-4.7",
                "firstTokenMs": 510.0, "tokensPerSecond": 54.0,
                "measuredAtMs": now_ms - 1000, "samples": 3
            }),
        ];
        // Add 20 very fast unmapped models to verify mapped providers are still preserved
        // alongside top overall models up to 12 total!
        for i in 0..20 {
            rows.push(serde_json::json!({
                "provider": "groq",
                "model": format!("fast-model-{i}"),
                "firstTokenMs": 120.0,
                "tokensPerSecond": 200.0 + i as f64,
                "measuredAtMs": now_ms - 1000,
                "samples": 6
            }));
        }
        let body = serde_json::json!({ "status": "ready", "rows": rows })
            .to_string()
            .into_bytes();
        let parsed = parse_model_speeds(&body, now).expect("parsed");
        assert_eq!(parsed.len(), MAX_SELECTED_SPEED_ROWS);

        // Every mapped provider must be present in the 12 selected rows despite faster unmapped models!
        for expected in [
            UsageProviderId::Claude,
            UsageProviderId::Codex,
            UsageProviderId::Antigravity,
            UsageProviderId::Grok,
            UsageProviderId::Kimi,
            UsageProviderId::Zai,
        ] {
            assert!(
                parsed.iter().any(|r| r.usage_provider_id == Some(expected)),
                "missing mapped provider {expected:?}"
            );
        }
        // History is capped to the newest 12 points.
        let claude = parsed
            .iter()
            .find(|r| r.usage_provider_id == Some(UsageProviderId::Claude))
            .expect("claude");
        let pts = claude.history.as_ref().expect("history");
        assert_eq!(pts.len(), MAX_SPEED_HISTORY_POINTS);
        assert_eq!(pts.last().unwrap().tokens_per_second, 67.0);

        // Oversized body (> 512 KiB) is rejected.
        let huge = vec![b' '; MAX_SPEEDS_BODY_BYTES + 1];
        assert!(parse_model_speeds(&huge, now).is_none());
    }

    #[test]
    fn public_news_validates_https_urls_slugs_and_caps_at_12_and_256kib() {
        let now = fixed_now();
        let mut articles = vec![
            serde_json::json!({
                "slug": "valid-story-1",
                "title": "  Valid\tStory\nOne  ",
                "publishedAt": "2026-11-24T22:50:00Z"
            }),
            serde_json::json!({
                "title": "Direct HTTPS Story",
                "source": "Anthropic",
                "url": "https://anthropic.com/news/release",
                "publishedAt": "2026-11-24T22:30:00Z"
            }),
            serde_json::json!({
                "title": "Unsafe URL Story",
                "source": "Bad",
                "url": "javascript:alert(1)"
            }),
            serde_json::json!({
                "title": "HTTP Downgrade Story",
                "url": "http://example.com/news"
            }),
            serde_json::json!({
                "title": "Userinfo URL Story",
                "url": "https://user:pass@automater.ai/news"
            }),
        ];
        for i in 0..15 {
            articles.push(serde_json::json!({
                "slug": format!("extra-story-{i}"),
                "title": format!("Extra Story {i}"),
                "publishedAt": "2026-11-24T22:00:00Z"
            }));
        }
        let body = serde_json::json!({ "articles": articles })
            .to_string()
            .into_bytes();
        let parsed = parse_public_news(&body, now).expect("parsed");
        assert_eq!(parsed.len(), MAX_PUBLIC_NEWS_ITEMS);
        assert_eq!(parsed[0].title, "Valid Story One");
        assert_eq!(parsed[0].source, "Automater News");
        assert_eq!(
            parsed[0].url.as_deref(),
            Some("https://automater.ai/news/valid-story-1/")
        );
        assert_eq!(
            parsed[1].url.as_deref(),
            Some("https://anthropic.com/news/release")
        );
        assert_eq!(parsed[2].url, None);
        assert_eq!(parsed[3].url, None);
        assert_eq!(parsed[4].url, None);

        // Oversized body (> 256 KiB) is rejected.
        let huge = vec![b' '; MAX_NEWS_BODY_BYTES + 1];
        assert!(parse_public_news(&huge, now).is_none());
    }

    #[test]
    fn pollers_enforce_15_min_speeds_and_30_min_news_cache_ttls() {
        let t0 = fixed_now();
        let mut speeds = ModelSpeedsPoller::default();
        assert!(speeds.due(t0));
        speeds.store(t0, Vec::new());
        assert!(!speeds.due(t0 + Duration::from_secs(14 * 60 + 59)));
        assert!(speeds.due(t0 + Duration::from_secs(15 * 60)));

        let mut news = PublicNewsPoller::default();
        assert!(news.due(t0));
        news.store(t0, Vec::new());
        assert!(!news.due(t0 + Duration::from_secs(29 * 60 + 59)));
        assert!(news.due(t0 + Duration::from_secs(30 * 60)));
    }
}
