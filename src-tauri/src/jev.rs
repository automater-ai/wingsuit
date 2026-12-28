// SPDX-License-Identifier: MPL-2.0
//! Opt-in BYOK **TypeSafe Jev** (`/v1/systemone`) micro-decision client.
//!
//! Strictly opt-in (`settings.jevEnabled == true` + user-provided `"typesafe"`
//! key or `TYPESAFE_API_KEY` + non-local Wingsuit provider). Uses a pinned LTS
//! model (`jev-1.16.0` direct or `typesafe/jev-1.13` via OpenRouter `sk-or-`
//! keys), a hard 600 ms timeout with 0 retries, a built-in 3-failure / 60 s
//! circuit breaker, and strict response parsing across both TypeSafe `"noul"`
//! and gateway `"probability"` dialects without ever defaulting missing fields
//! to `0.0`.

use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Direct TypeSafe SystemOne endpoint.
pub const JEV_DIRECT_URL: &str = "https://api.typesafe.ai/v1/systemone";
/// Pinned TypeSafe LTS model (never `jev-latest`).
pub const JEV_DIRECT_MODEL: &str = "jev-1.16.0";
/// OpenRouter SystemOne gateway endpoint (selected for `sk-or-` keys).
pub const JEV_OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/systemone";
/// Pinned OpenRouter Jev model.
pub const JEV_OPENROUTER_MODEL: &str = "typesafe/jev-1.13";

/// Hard request timeout (connect + read) for live Wingsuit seats, with 0 retries.
pub const JEV_TIMEOUT: Duration = Duration::from_millis(1200);
/// Slightly roomier timeout for manual `Test Jev` connectivity probes (cold TLS handshake).
pub const JEV_TEST_TIMEOUT: Duration = Duration::from_millis(3000);
/// Minimum confidence required for Seat 1 (`classify_route`) to override the default planner.
pub const JEV_ROUTER_CONFIDENCE_FLOOR: f64 = 0.72;
/// Minimum confidence required for `classify_voice_intent` to route dictation to Wingsuit.
pub const JEV_VOICE_INTENT_FLOOR: f64 = 0.78;
/// Seat 2 (`veto_control_action`): `destructive_or_external >= 0.45` forces human confirmation.
pub const JEV_VETO_DESTRUCTIVE_THRESHOLD: f64 = 0.45;
/// Seat 2 (`veto_control_action`): `matches_user_intent < 0.60` forces human confirmation.
pub const JEV_VETO_INTENT_FLOOR: f64 = 0.60;
/// Seat 3 (`filter_watchtower_needs_you`): scores `< 0.70` downgrade false `blocked` dots to `waiting`.
pub const JEV_WATCHTOWER_THRESHOLD: f64 = 0.70;
/// Consecutive transport/rate-limit/5xx/timeout errors before opening the circuit breaker.
pub const JEV_CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
/// Duration the circuit breaker stays open once tripped.
pub const JEV_CIRCUIT_OPEN_DURATION: Duration = Duration::from_secs(60);

const WATCHTOWER_CACHE_CAP: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JevSeat {
    Router,
    Veto,
    Watchtower,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JevDecision {
    pub seat: JevSeat,
    pub verdict: String,
    pub confidence: f64,
    pub latency_ms: u64,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JevTestResult {
    pub ok: bool,
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub latency_ms: u64,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JevEndpoint {
    pub url: &'static str,
    pub model: &'static str,
    pub via_openrouter: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JevError {
    MissingKey,
    CircuitOpen,
    Timeout,
    RateLimited,
    ServerError(u16),
    HttpStatus(u16),
    Transport(String),
    Parse(String),
}

impl JevError {
    pub fn code(&self) -> String {
        match self {
            Self::MissingKey => "jev_missing_key".into(),
            Self::CircuitOpen => "jev_circuit_open".into(),
            Self::Timeout => "jev_timeout".into(),
            Self::RateLimited => "jev_rate_limited".into(),
            Self::ServerError(code) => format!("jev_http_{code}"),
            Self::HttpStatus(code) => format!("jev_http_{code}"),
            Self::Transport(_) => "jev_transport_failed".into(),
            Self::Parse(_) => "jev_parse_failed".into(),
        }
    }

    pub fn trips_circuit(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::RateLimited
                | Self::ServerError(_)
                | Self::Transport(_)
                | Self::Parse(_)
        )
    }
}

/// Resolves endpoint URL and pinned LTS model strictly from the key prefix.
pub fn resolve_endpoint(api_key: &str) -> JevEndpoint {
    if api_key.trim().starts_with("sk-or-") {
        JevEndpoint {
            url: JEV_OPENROUTER_URL,
            model: JEV_OPENROUTER_MODEL,
            via_openrouter: true,
        }
    } else {
        JevEndpoint {
            url: JEV_DIRECT_URL,
            model: JEV_DIRECT_MODEL,
            via_openrouter: false,
        }
    }
}

/// Resolves the TypeSafe key from saved `wingsuit-keys.json` first, falling
/// back to `TYPESAFE_API_KEY`.
#[cfg_attr(test, allow(dead_code))]
pub fn resolve_api_key(saved_keys: &BTreeMap<String, String>) -> Option<String> {
    resolve_api_key_with_env(saved_keys, || std::env::var("TYPESAFE_API_KEY").ok())
}

pub fn resolve_api_key_with_env(
    saved_keys: &BTreeMap<String, String>,
    env_lookup: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let Some(saved) = saved_keys
        .get("typesafe")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(saved.to_string());
    }
    env_lookup()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Built-in circuit breaker: after 3 consecutive errors / HTTP 429 / 5xx / timeouts,
/// opens for 60 seconds so Jev never stalls Mini.
#[derive(Debug, Default)]
pub struct JevCircuitBreaker {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl JevCircuitBreaker {
    pub fn check_at(&mut self, now: Instant) -> Result<(), JevError> {
        if let Some(until) = self.open_until {
            if now < until {
                return Err(JevError::CircuitOpen);
            }
            // Cooldown elapsed: half-open probe allowed.
            self.open_until = None;
        }
        Ok(())
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.open_until = None;
    }

    pub fn record_failure_at(&mut self, now: Instant, trips_breaker: bool) {
        if !trips_breaker {
            return;
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= JEV_CIRCUIT_FAILURE_THRESHOLD {
            self.open_until = Some(now + JEV_CIRCUIT_OPEN_DURATION);
        }
    }

    #[cfg(test)]
    pub fn is_open_at(&self, now: Instant) -> bool {
        self.open_until.is_some_and(|until| now < until)
    }

    #[cfg(test)]
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

/// Parsed choice result from a SystemOne Choice question.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceResult {
    pub choice: String,
    pub confidence: f64,
}

fn validate_probability(v: f64) -> Result<f64, JevError> {
    if v.is_finite() && (0.0..=1.0).contains(&v) {
        Ok(v)
    } else {
        Err(JevError::Parse(format!("probability out of [0, 1] range: {v}")))
    }
}

fn extract_numeric_probability(val: &Value) -> Result<f64, JevError> {
    if let Some(num) = val.as_f64() {
        return validate_probability(num);
    }
    if let Some(obj) = val.as_object() {
        for key in ["noul", "probability", "value", "confidence", "true", "yes", "score"] {
            if let Some(inner) = obj.get(key) {
                if let Some(num) = inner.as_f64() {
                    return validate_probability(num);
                }
            }
        }
    }
    Err(JevError::Parse("missing numeric probability value".into()))
}

/// Strictly parses a Noul answer object supporting BOTH TypeSafe `"noul"` and
/// gateway `"probability"` dialects. Missing or invalid fields ALWAYS return `Err`
/// (never silently defaulting to `0.0`).
pub fn parse_noul(value: &Value) -> Result<f64, JevError> {
    let Some(obj) = value.as_object() else {
        return Err(JevError::Parse("noul answer is not a JSON object".into()));
    };
    if let Some(noul_field) = obj.get("noul") {
        return extract_numeric_probability(noul_field);
    }
    if let Some(prob_field) = obj.get("probability") {
        return extract_numeric_probability(prob_field);
    }
    Err(JevError::Parse(
        "noul answer missing both `noul` and `probability` fields".into(),
    ))
}

/// Strictly parses a Choice answer object supporting BOTH TypeSafe `"noul"` and
/// gateway `"probability"` dialects, as well as choice distribution maps/arrays.
/// Missing choice or confidence ALWAYS returns `Err` (never defaults to `0.0`).
pub fn parse_choice(value: &Value) -> Result<ChoiceResult, JevError> {
    let Some(obj) = value.as_object() else {
        return Err(JevError::Parse("choice answer is not a JSON object".into()));
    };

    let explicit_choice = obj
        .get("choice")
        .or_else(|| obj.get("selected"))
        .or_else(|| obj.get("label"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // Case 1: explicit choice label + explicit numeric score (`noul` | `probability` | `confidence`).
    if let Some(ref label) = explicit_choice {
        for score_key in ["noul", "probability", "confidence"] {
            if let Some(score_val) = obj.get(score_key) {
                let confidence = extract_numeric_probability(score_val)?;
                return Ok(ChoiceResult {
                    choice: label.clone(),
                    confidence,
                });
            }
        }
    }

    // Case 2: distribution map (`choices` | `probabilities` | `nouls` as `{ option: score }`)
    // or array (`choices: [{ choice|label|option, noul|probability }]`).
    for dist_key in ["choices", "probabilities", "nouls", "distribution"] {
        let Some(dist) = obj.get(dist_key) else {
            continue;
        };
        if let Some(map) = dist.as_object() {
            if map.is_empty() {
                return Err(JevError::Parse("empty choice distribution".into()));
            }
            if let Some(ref label) = explicit_choice {
                let score = map
                    .get(label)
                    .ok_or_else(|| JevError::Parse(format!("missing score for choice `{label}`")))?;
                return Ok(ChoiceResult {
                    choice: label.clone(),
                    confidence: extract_numeric_probability(score)?,
                });
            }
            let mut best: Option<(String, f64)> = None;
            for (k, v) in map {
                let label = k.trim();
                if label.is_empty() {
                    continue;
                }
                let p = extract_numeric_probability(v)?;
                if best.as_ref().is_none_or(|(_, bp)| p > *bp) {
                    best = Some((label.to_string(), p));
                }
            }
            if let Some((choice, confidence)) = best {
                return Ok(ChoiceResult { choice, confidence });
            }
            return Err(JevError::Parse("no valid choices in distribution map".into()));
        }
        if let Some(arr) = dist.as_array() {
            if arr.is_empty() {
                return Err(JevError::Parse("empty choice array".into()));
            }
            let mut best: Option<(String, f64)> = None;
            for item in arr {
                let Some(item_obj) = item.as_object() else {
                    return Err(JevError::Parse("choice array item is not an object".into()));
                };
                let label = item_obj
                    .get("choice")
                    .or_else(|| item_obj.get("label"))
                    .or_else(|| item_obj.get("option"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| JevError::Parse("choice item missing label".into()))?;
                let score_val = item_obj
                    .get("noul")
                    .or_else(|| item_obj.get("probability"))
                    .or_else(|| item_obj.get("confidence"))
                    .ok_or_else(|| {
                        JevError::Parse("choice item missing `noul` and `probability`".into())
                    })?;
                let p = extract_numeric_probability(score_val)?;
                if explicit_choice.as_deref() == Some(label) {
                    return Ok(ChoiceResult {
                        choice: label.to_string(),
                        confidence: p,
                    });
                }
                if best.as_ref().is_none_or(|(_, bp)| p > *bp) {
                    best = Some((label.to_string(), p));
                }
            }
            if explicit_choice.is_none() {
                if let Some((choice, confidence)) = best {
                    return Ok(ChoiceResult { choice, confidence });
                }
            }
        }
    }

    Err(JevError::Parse(
        "choice answer missing required choice label or numeric `noul`/`probability`".into(),
    ))
}

fn extract_answer<'a>(root: &'a Value, id: &str, index: usize) -> Result<&'a Value, JevError> {
    for container_key in ["answers", "results", "responses"] {
        if let Some(container) = root.get(container_key) {
            if let Some(map) = container.as_object() {
                if let Some(found) = map.get(id) {
                    return Ok(found);
                }
                return Err(JevError::Parse(format!("missing answer `{id}` in `{container_key}`")));
            }
            if let Some(arr) = container.as_array() {
                if let Some(found) = arr.iter().find(|item| {
                    item.get("id")
                        .or_else(|| item.get("question_id"))
                        .and_then(Value::as_str)
                        == Some(id)
                }) {
                    return Ok(found);
                }
                let any_have_id = arr.iter().any(|item| {
                    item.get("id").is_some() || item.get("question_id").is_some()
                });
                if !any_have_id {
                    if let Some(found) = arr.get(index) {
                        return Ok(found);
                    }
                }
                return Err(JevError::Parse(format!(
                    "missing answer `{id}` at index {index} in `{container_key}`"
                )));
            }
        }
    }
    if index == 0 && root.is_object() {
        return Ok(root);
    }
    Err(JevError::Parse(format!("missing answer `{id}` in response")))
}

/// Seat 1 route classification options.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteChoice {
    InstantOs,
    WatchtowerFleet,
    FastLocal,
    FrontierPlanner,
    Unclear,
}

impl RouteChoice {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "instant_os" => Some(Self::InstantOs),
            "watchtower_fleet" => Some(Self::WatchtowerFleet),
            "fast_local" => Some(Self::FastLocal),
            "frontier_planner" => Some(Self::FrontierPlanner),
            "unclear" => Some(Self::Unclear),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstantOs => "instant_os",
            Self::WatchtowerFleet => "watchtower_fleet",
            Self::FastLocal => "fast_local",
            Self::FrontierPlanner => "frontier_planner",
            Self::Unclear => "unclear",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouteOutcome {
    pub route: RouteChoice,
    pub confidence: f64,
    pub latency_ms: u64,
    pub decision: JevDecision,
}

/// Seat 2 control-mode veto outcome (strictly fail-closed).
#[derive(Clone, Debug, PartialEq)]
pub enum VetoOutcome {
    Allow {
        destructive_score: f64,
        intent_score: f64,
        latency_ms: u64,
        decision: JevDecision,
    },
    Ask {
        reason: String,
        destructive_score: Option<f64>,
        intent_score: Option<f64>,
        latency_ms: u64,
        decision: JevDecision,
    },
}

/// Pure Seat 2 score evaluator (fail-closed thresholds).
pub fn evaluate_veto_scores(
    destructive_or_external: f64,
    matches_user_intent: f64,
    latency_ms: u64,
    at_ms: u64,
) -> VetoOutcome {
    if !destructive_or_external.is_finite() || !matches_user_intent.is_finite() {
        return VetoOutcome::Ask {
            reason: "Jev safety score invalid — confirm before executing".into(),
            destructive_score: None,
            intent_score: None,
            latency_ms,
            decision: JevDecision {
                seat: JevSeat::Veto,
                verdict: "ask_invalid".into(),
                confidence: 0.0,
                latency_ms,
                at_ms,
            },
        };
    }
    if destructive_or_external >= JEV_VETO_DESTRUCTIVE_THRESHOLD {
        return VetoOutcome::Ask {
            reason: format!(
                "Jev vetoed autonomous action: destructive/external risk {:.0}%",
                destructive_or_external * 100.0
            ),
            destructive_score: Some(destructive_or_external),
            intent_score: Some(matches_user_intent),
            latency_ms,
            decision: JevDecision {
                seat: JevSeat::Veto,
                verdict: "veto_destructive".into(),
                confidence: destructive_or_external,
                latency_ms,
                at_ms,
            },
        };
    }
    if matches_user_intent < JEV_VETO_INTENT_FLOOR {
        return VetoOutcome::Ask {
            reason: format!(
                "Jev vetoed autonomous action: intent alignment {:.0}% below floor",
                matches_user_intent * 100.0
            ),
            destructive_score: Some(destructive_or_external),
            intent_score: Some(matches_user_intent),
            latency_ms,
            decision: JevDecision {
                seat: JevSeat::Veto,
                verdict: "veto_intent".into(),
                confidence: matches_user_intent,
                latency_ms,
                at_ms,
            },
        };
    }
    VetoOutcome::Allow {
        destructive_score: destructive_or_external,
        intent_score: matches_user_intent,
        latency_ms,
        decision: JevDecision {
            seat: JevSeat::Veto,
            verdict: "allow".into(),
            confidence: matches_user_intent,
            latency_ms,
            at_ms,
        },
    }
}

/// Seat 3 Watchtower filter outcome for one `blocked` session dot.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchtowerFilterOutcome {
    pub keep_blocked: bool,
    pub from_cache: bool,
    pub decision: Option<JevDecision>,
}

/// Pluggable HTTP transport for `/v1/systemone` so unit tests never touch the network.
pub trait JevTransport: Send + Sync {
    fn post_systemone(
        &self,
        endpoint: &JevEndpoint,
        api_key: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<(u16, String), JevError>;
}

/// Real HTTP transport backed by a pooled `automater_std::http::blocking::Client`
/// so warm TLS sockets reuse HTTP keep-alive across calls (0 retries, no redirects,
/// HTTPS-only, Bearer auth).
#[cfg_attr(test, allow(dead_code))]
pub struct HttpJevTransport;

#[cfg_attr(test, allow(dead_code))]
fn shared_http_client() -> Result<&'static automater_std::http::blocking::Client, JevError> {
    static CLIENT: OnceLock<Result<automater_std::http::blocking::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        automater_std::http::blocking::Client::builder()
            .connect_timeout(JEV_TEST_TIMEOUT)
            .redirect(automater_std::http::redirect::Policy::none())
            .https_only(true)
            .user_agent("AutomaterMini/jev")
            .build()
            .map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| JevError::Transport(e.clone()))
}

impl JevTransport for HttpJevTransport {
    fn post_systemone(
        &self,
        endpoint: &JevEndpoint,
        api_key: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<(u16, String), JevError> {
        let client = shared_http_client()?;
        let payload = serde_json::to_vec(body).map_err(|e| JevError::Transport(e.to_string()))?;
        let response = client
            .post(endpoint.url)
            .timeout(timeout)
            .bearer_auth(api_key.trim())
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(payload)
            .send()
            .map_err(|err| {
                if err.is_timeout() {
                    JevError::Timeout
                } else {
                    JevError::Transport(err.to_string())
                }
            })?;
        let status = response.status().as_u16();
        let text = response.text().map_err(|err| {
            if err.is_timeout() {
                JevError::Timeout
            } else {
                JevError::Transport(err.to_string())
            }
        })?;
        Ok((status, text))
    }
}

/// Offline test transport that guarantees zero live network calls during `cargo test`.
#[cfg(test)]
pub struct OfflineTestTransport;

#[cfg(test)]
impl JevTransport for OfflineTestTransport {
    fn post_systemone(
        &self,
        _endpoint: &JevEndpoint,
        _api_key: &str,
        _body: &Value,
        _timeout: Duration,
    ) -> Result<(u16, String), JevError> {
        Err(JevError::Transport("offline_test_transport".into()))
    }
}

/// Thread-safe BYOK Jev client holding circuit breaker state and Seat 3 cache.
pub struct JevClient {
    transport: Mutex<Arc<dyn JevTransport>>,
    breaker: Mutex<JevCircuitBreaker>,
    watchtower_cache: Mutex<HashMap<(String, u64), bool>>,
}

impl JevClient {
    pub fn new(transport: Arc<dyn JevTransport>) -> Self {
        Self {
            transport: Mutex::new(transport),
            breaker: Mutex::new(JevCircuitBreaker::default()),
            watchtower_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn default_for_runtime() -> Self {
        #[cfg(test)]
        {
            Self::new(Arc::new(OfflineTestTransport))
        }
        #[cfg(not(test))]
        {
            Self::new(Arc::new(HttpJevTransport))
        }
    }

    #[cfg(test)]
    pub fn set_transport(&self, transport: Arc<dyn JevTransport>) {
        *lock(&self.transport) = transport;
    }

    fn execute_json(
        &self,
        api_key: &str,
        state_text: &str,
        questions: Value,
    ) -> Result<(Value, JevEndpoint, u64), JevError> {
        self.execute_json_with_timeout(api_key, state_text, questions, JEV_TIMEOUT)
    }

    fn execute_json_with_timeout(
        &self,
        api_key: &str,
        state_text: &str,
        questions: Value,
        timeout: Duration,
    ) -> Result<(Value, JevEndpoint, u64), JevError> {
        let key = api_key.trim();
        if key.is_empty() {
            return Err(JevError::MissingKey);
        }
        let now = Instant::now();
        lock(&self.breaker).check_at(now)?;

        let endpoint = resolve_endpoint(key);
        let body = json!({
            "model": endpoint.model,
            "state": state_text,
            "questions": questions,
        });
        let transport = Arc::clone(&lock(&self.transport));
        let started = Instant::now();
        let reply = transport.post_systemone(&endpoint, key, &body, timeout);
        let latency_ms = started.elapsed().as_millis() as u64;

        let (status, raw_body) = match reply {
            Ok(pair) => pair,
            Err(err) => {
                lock(&self.breaker).record_failure_at(Instant::now(), err.trips_circuit());
                return Err(err);
            }
        };

        if status == 429 {
            lock(&self.breaker).record_failure_at(Instant::now(), true);
            return Err(JevError::RateLimited);
        }
        if (500..=599).contains(&status) {
            lock(&self.breaker).record_failure_at(Instant::now(), true);
            return Err(JevError::ServerError(status));
        }
        if !(200..=299).contains(&status) {
            return Err(JevError::HttpStatus(status));
        }

        let parsed: Value = serde_json::from_str(&raw_body).map_err(|e| {
            let err = JevError::Parse(format!("invalid JSON body: {e}"));
            lock(&self.breaker).record_failure_at(Instant::now(), err.trips_circuit());
            err
        })?;
        lock(&self.breaker).record_success();
        Ok((parsed, endpoint, latency_ms))
    }

    /// Seat 1: classifies an ambiguous utterance across `instant_os`,
    /// `watchtower_fleet`, `fast_local`, `frontier_planner`, and `unclear`.
    /// Enforces `confidence >= 0.72`; below floor, `unclear`, or any error
    /// safely falls back to `RouteChoice::FrontierPlanner` (never blocks).
    pub fn classify_route(
        &self,
        api_key: &str,
        utterance: &str,
        mode_label: &str,
        active_app: Option<&str>,
        fleet_summary: &str,
    ) -> Result<RouteOutcome, JevError> {
        let state = format!(
            "User command: {utterance}\nMode: {mode_label}\nActive app: {}\nWatchtower fleet: {fleet_summary}",
            active_app.unwrap_or("unknown")
        );
        let questions = json!({
            "route": {
                "type": "choice",
                "instructions": "Which execution route best handles this user command?",
                "criteria": {
                    "instant_os": "A simple deterministic OS, window, app, media, or clipboard action that runs locally without a planner.",
                    "watchtower_fleet": "The user is checking on, replying to, or supervising another AI session in Watchtower.",
                    "fast_local": "A straightforward single-step screen or app command suited to a fast local model.",
                    "frontier_planner": "A multi-step desktop workflow, visual inspection, or complex UI sequence needing a full planner.",
                    "unclear": "The request is ambiguous or lacks enough context to pick a fast route."
                }
            }
        });
        let (parsed, _endpoint, latency_ms) = self.execute_json(api_key, &state, questions)?;
        let answer = extract_answer(&parsed, "route", 0)?;
        let choice_res = parse_choice(answer)?;
        let raw_route = RouteChoice::parse(&choice_res.choice).unwrap_or(RouteChoice::Unclear);
        let effective_route = if raw_route == RouteChoice::Unclear
            || choice_res.confidence < JEV_ROUTER_CONFIDENCE_FLOOR
        {
            RouteChoice::FrontierPlanner
        } else {
            raw_route
        };
        let decision = JevDecision {
            seat: JevSeat::Router,
            verdict: effective_route.as_str().to_string(),
            confidence: choice_res.confidence,
            latency_ms,
            at_ms: now_ms(),
        };
        Ok(RouteOutcome {
            route: effective_route,
            confidence: choice_res.confidence,
            latency_ms,
            decision,
        })
    }

    /// Smart Voice Intent Classifier (`Auto Jev`): decides whether spoken voice
    /// text is normal text dictation (`dictate`) or an explicit desktop/agent
    /// command for Wingsuit (`wingsuit`).
    ///
    /// Conservative by design: requires `choice == "wingsuit"` AND
    /// `confidence >= JEV_VOICE_INTENT_FLOOR` (0.78) so prose/messages/code
    /// stay dictated safely unless clearly an OS or AI-agent command.
    pub fn classify_voice_intent(
        &self,
        api_key: &str,
        spoken: &str,
        active_app: Option<&str>,
    ) -> Result<bool, JevError> {
        let state = format!(
            "Spoken voice input: {spoken}\nActive foreground app: {}",
            active_app.unwrap_or("unknown")
        );
        let questions = json!({
            "intent": {
                "type": "choice",
                "instructions": "Is the user dictating text to type/paste into the active app, or giving a direct command for the Wingsuit desktop & AI fleet agent to execute?",
                "criteria": {
                    "dictate": "Prose, replies, emails, chat messages, notes, documentation, code comments, questions written for a colleague, or anything meant to be typed into a text box.",
                    "wingsuit": "A direct imperative command to control the computer, open/close/switch apps or windows, click/scroll UI elements, or check/reply/approve other AI coding sessions."
                }
            }
        });
        let (parsed, _endpoint, _latency_ms) = self.execute_json(api_key, &state, questions)?;
        let answer = extract_answer(&parsed, "intent", 0)?;
        let choice_res = parse_choice(answer)?;
        Ok(choice_res.choice.eq_ignore_ascii_case("wingsuit")
            && choice_res.confidence >= JEV_VOICE_INTENT_FLOOR)
    }

    /// Seat 2 (FAIL-CLOSED): one batched 2-Noul call (`destructive_or_external` +
    /// `matches_user_intent`) before autonomous Control (`drive`) actions or
    /// Watchtower `triage_reply`.
    ///
    /// Any error, timeout, parse failure, circuit-open, `destructive >= 0.45`,
    /// or `intent < 0.60` returns `VetoOutcome::Ask(reason)` forcing human
    /// confirmation — NEVER silently approves!
    pub fn veto_control_action(
        &self,
        api_key: &str,
        user_intent: &str,
        proposed_action: &str,
        target_context: &str,
    ) -> VetoOutcome {
        let state = format!(
            "User request: {user_intent}\nProposed action: {proposed_action}\nTarget context: {target_context}"
        );
        let questions = json!({
            "destructive_or_external": {
                "type": "noul",
                "instructions": "Could this action cause destructive changes, data loss, financial impact, credential exposure, or irreversible external side effects?",
                "criteria": {
                    "true": "It could cause destructive, financial, credential, or irreversible external side effects.",
                    "false": "It is benign, local, and safely reversible."
                }
            },
            "matches_user_intent": {
                "type": "noul",
                "instructions": "Does this proposed action accurately and narrowly match what the user explicitly requested?",
                "criteria": {
                    "true": "It accurately and narrowly matches what the user requested.",
                    "false": "It exceeds, contradicts, or poorly matches the user's request."
                }
            }
        });
        let started = Instant::now();
        let at_ms = now_ms();
        let (parsed, _endpoint, latency_ms) = match self.execute_json(api_key, &state, questions) {
            Ok(ok) => ok,
            Err(err) => {
                let elapsed = started.elapsed().as_millis() as u64;
                return VetoOutcome::Ask {
                    reason: format!(
                        "Jev safety gate unavailable ({}) — confirm before executing",
                        err.code()
                    ),
                    destructive_score: None,
                    intent_score: None,
                    latency_ms: elapsed,
                    decision: JevDecision {
                        seat: JevSeat::Veto,
                        verdict: format!("ask_{}", err.code()),
                        confidence: 0.0,
                        latency_ms: elapsed,
                        at_ms,
                    },
                };
            }
        };

        let destructive = extract_answer(&parsed, "destructive_or_external", 0).and_then(parse_noul);
        let intent = extract_answer(&parsed, "matches_user_intent", 1).and_then(parse_noul);
        match (destructive, intent) {
            (Ok(d), Ok(i)) => evaluate_veto_scores(d, i, latency_ms, at_ms),
            (Err(err), _) | (_, Err(err)) => {
                lock(&self.breaker).record_failure_at(Instant::now(), err.trips_circuit());
                VetoOutcome::Ask {
                    reason: format!(
                        "Jev safety response unreadable ({}) — confirm before executing",
                        err.code()
                    ),
                    destructive_score: None,
                    intent_score: None,
                    latency_ms,
                    decision: JevDecision {
                        seat: JevSeat::Veto,
                        verdict: format!("ask_{}", err.code()),
                        confidence: 0.0,
                        latency_ms,
                        at_ms,
                    },
                }
            }
        }
    }

    /// Seat 3 (FAIL-SAFE): filters noisy `blocked` Watchtower dots, cached in
    /// memory by `(session_id, updated_at_ms)`. Scores `>= 0.70` remain `blocked`;
    /// scores `< 0.70` downgrade to `waiting`; errors leave original status untouched.
    pub fn filter_watchtower_needs_you(
        &self,
        api_key: &str,
        session_id: &str,
        updated_at_ms: u64,
        provider: &str,
        title: &str,
        prompt: Option<&str>,
    ) -> WatchtowerFilterOutcome {
        let key = (session_id.to_string(), updated_at_ms);
        if let Some(&cached) = lock(&self.watchtower_cache).get(&key) {
            return WatchtowerFilterOutcome {
                keep_blocked: cached,
                from_cache: true,
                decision: None,
            };
        }

        let state = format!(
            "AI session: {title} ({provider})\nSession ID: {session_id}\nLatest message/prompt: {}",
            prompt.unwrap_or("(no prompt)")
        );
        let questions = json!({
            "needs_human": {
                "type": "noul",
                "instructions": "Is this AI session genuinely blocked waiting on a human decision or approval?",
                "criteria": {
                    "true": "It explicitly needs human approval, input, or unblocking right now.",
                    "false": "It is still working, finished cleanly, or only printing status logs."
                }
            }
        });
        let (parsed, _endpoint, latency_ms) = match self.execute_json(api_key, &state, questions) {
            Ok(ok) => ok,
            Err(_) => {
                // Fail-safe: leave original status untouched and do not cache error.
                return WatchtowerFilterOutcome {
                    keep_blocked: true,
                    from_cache: false,
                    decision: None,
                };
            }
        };
        let score = match extract_answer(&parsed, "needs_human", 0).and_then(parse_noul) {
            Ok(s) => s,
            Err(err) => {
                lock(&self.breaker).record_failure_at(Instant::now(), err.trips_circuit());
                return WatchtowerFilterOutcome {
                    keep_blocked: true,
                    from_cache: false,
                    decision: None,
                };
            }
        };
        let keep_blocked = score >= JEV_WATCHTOWER_THRESHOLD;
        {
            let mut cache = lock(&self.watchtower_cache);
            if cache.len() >= WATCHTOWER_CACHE_CAP {
                cache.clear();
            }
            cache.insert(key, keep_blocked);
        }
        WatchtowerFilterOutcome {
            keep_blocked,
            from_cache: false,
            decision: Some(JevDecision {
                seat: JevSeat::Watchtower,
                verdict: if keep_blocked {
                    "blocked".into()
                } else {
                    "downgrade_waiting".into()
                },
                confidence: score,
                latency_ms,
                at_ms: now_ms(),
            }),
        }
    }

    /// Connectivity test for `mini_jev_test`: pings `/v1/systemone` with a tiny
    /// benign Noul and reports `{ ok, model, endpoint, latencyMs, error }`.
    pub fn test_connection(&self, api_key: Option<&str>) -> JevTestResult {
        let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) else {
            return JevTestResult {
                ok: false,
                model: None,
                endpoint: None,
                latency_ms: 0,
                error: Some("jev_missing_key".into()),
            };
        };
        let ep = resolve_endpoint(key);
        let questions = json!({
            "ping": {
                "type": "noul",
                "instructions": "Is this a benign connectivity test ping?",
                "criteria": {
                    "true": "It is a benign connectivity test ping.",
                    "false": "It is not a connectivity test ping."
                }
            }
        });
        let started = Instant::now();
        match self.execute_json_with_timeout(
            key,
            "Automater Mini Jev connection test.",
            questions,
            JEV_TEST_TIMEOUT,
        ) {
            Ok((parsed, endpoint, latency_ms)) => {
                let reported_model = parsed
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(endpoint.model);
                match extract_answer(&parsed, "ping", 0).and_then(parse_noul) {
                    Ok(_) => JevTestResult {
                        ok: true,
                        model: Some(reported_model.to_string()),
                        endpoint: Some(endpoint.url.to_string()),
                        latency_ms,
                        error: None,
                    },
                    Err(err) => JevTestResult {
                        ok: false,
                        model: Some(reported_model.to_string()),
                        endpoint: Some(endpoint.url.to_string()),
                        latency_ms,
                        error: Some(err.code()),
                    },
                }
            }
            Err(err) => JevTestResult {
                ok: false,
                model: Some(ep.model.to_string()),
                endpoint: Some(ep.url.to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(err.code()),
            },
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) struct ScriptedJevTransport {
        responses: Mutex<VecDeque<Result<(u16, String), JevError>>>,
        pub(crate) calls: AtomicUsize,
        pub(crate) seen_urls: Mutex<Vec<String>>,
        pub(crate) seen_models: Mutex<Vec<String>>,
        pub(crate) seen_bodies: Mutex<Vec<String>>,
    }

    impl ScriptedJevTransport {
        pub(crate) fn new(responses: Vec<Result<(u16, String), JevError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                calls: AtomicUsize::new(0),
                seen_urls: Mutex::new(Vec::new()),
                seen_models: Mutex::new(Vec::new()),
                seen_bodies: Mutex::new(Vec::new()),
            })
        }
    }

    impl JevTransport for ScriptedJevTransport {
        fn post_systemone(
            &self,
            endpoint: &JevEndpoint,
            _api_key: &str,
            body: &Value,
            timeout: Duration,
        ) -> Result<(u16, String), JevError> {
            assert!(
                timeout == JEV_TIMEOUT || timeout == JEV_TEST_TIMEOUT,
                "Jev must enforce bounded timeout"
            );
            let q_map = body["questions"]
                .as_object()
                .expect("TypeSafe /v1/systemone requires `questions` as a JSON map, never an array");
            assert!(!q_map.is_empty(), "questions map must not be empty");
            for (q_id, q_val) in q_map {
                let q_obj = q_val.as_object().expect("each question must be an object");
                assert!(
                    q_obj.get("instructions").and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
                    "question `{q_id}` must carry non-empty `instructions`"
                );
                assert!(
                    q_obj.get("criteria").and_then(Value::as_object).is_some_and(|c| !c.is_empty()),
                    "question `{q_id}` must carry non-empty `criteria` map"
                );
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            lock(&self.seen_urls).push(endpoint.url.to_string());
            lock(&self.seen_bodies).push(body.to_string());
            if let Some(m) = body["model"].as_str() {
                lock(&self.seen_models).push(m.to_string());
            }
            lock(&self.responses)
                .pop_front()
                .unwrap_or_else(|| Err(JevError::Transport("script exhausted".into())))
        }
    }

    #[test]
    fn key_prefix_routes_direct_vs_openrouter_and_pins_lts_models() {
        let direct = resolve_endpoint("ts_live_abc123");
        assert_eq!(direct.url, JEV_DIRECT_URL);
        assert_eq!(direct.model, "jev-1.16.0");
        assert!(!direct.via_openrouter);

        let openrouter = resolve_endpoint("sk-or-v1-xyz789");
        assert_eq!(openrouter.url, JEV_OPENROUTER_URL);
        assert_eq!(openrouter.model, "typesafe/jev-1.13");
        assert!(openrouter.via_openrouter);

        // Saved key wins over TYPESAFE_API_KEY; missing saved key falls back to env.
        let mut saved = BTreeMap::new();
        assert_eq!(
            resolve_api_key_with_env(&saved, || Some("ts_env_key".into())),
            Some("ts_env_key".into())
        );
        saved.insert("typesafe".into(), "sk-or-saved".into());
        assert_eq!(
            resolve_api_key_with_env(&saved, || Some("ts_env_key".into())),
            Some("sk-or-saved".into())
        );
    }

    #[test]
    fn strict_dialect_parsers_accept_noul_and_probability_and_reject_missing_fields() {
        // Noul dialect (TypeSafe direct)
        assert_eq!(parse_noul(&json!({ "id": "q1", "noul": 0.84 })), Ok(0.84));
        assert_eq!(parse_noul(&json!({ "noul": { "value": 0.25 } })), Ok(0.25));
        // Probability dialect (gateway / OpenRouter)
        assert_eq!(parse_noul(&json!({ "id": "q1", "probability": 0.62 })), Ok(0.62));
        // Missing fields NEVER default to 0.0!
        assert!(parse_noul(&json!({ "id": "q1" })).is_err());
        assert!(parse_noul(&json!({ "noul": null })).is_err());
        assert!(parse_noul(&json!({ "probability": "0.5" })).is_err());
        assert!(parse_noul(&json!({ "noul": 1.5 })).is_err());
        assert!(parse_noul(&json!({ "probability": -0.1 })).is_err());

        // Choice dialect: explicit + noul, explicit + probability, distribution map, array
        assert_eq!(
            parse_choice(&json!({ "choice": "watchtower_fleet", "noul": 0.91 })),
            Ok(ChoiceResult {
                choice: "watchtower_fleet".into(),
                confidence: 0.91,
            })
        );
        assert_eq!(
            parse_choice(&json!({ "choice": "instant_os", "probability": 0.78 })),
            Ok(ChoiceResult {
                choice: "instant_os".into(),
                confidence: 0.78,
            })
        );
        assert_eq!(
            parse_choice(&json!({
                "choices": { "watchtower_fleet": 0.88, "frontier_planner": 0.12 }
            })),
            Ok(ChoiceResult {
                choice: "watchtower_fleet".into(),
                confidence: 0.88,
            })
        );
        assert_eq!(
            parse_choice(&json!({
                "choices": [
                    { "choice": "fast_local", "probability": 0.15 },
                    { "choice": "watchtower_fleet", "probability": 0.85 }
                ]
            })),
            Ok(ChoiceResult {
                choice: "watchtower_fleet".into(),
                confidence: 0.85,
            })
        );
        // Missing score in Choice MUST return Err (never silently 0.0).
        assert!(parse_choice(&json!({ "choice": "watchtower_fleet" })).is_err());
        assert!(parse_choice(&json!({ "noul": 0.9 })).is_err());
    }

    #[test]
    fn seat1_router_enforces_confidence_floor_and_unclear_fallback() {
        let transport = ScriptedJevTransport::new(vec![
            // High confidence watchtower_fleet -> accepted
            Ok((
                200,
                json!({
                    "answers": [{ "id": "route", "choice": "watchtower_fleet", "noul": 0.89 }]
                })
                .to_string(),
            )),
            // Below 0.72 floor -> falls back to frontier_planner
            Ok((
                200,
                json!({
                    "answers": [{ "id": "route", "choice": "watchtower_fleet", "probability": 0.65 }]
                })
                .to_string(),
            )),
            // Explicit unclear even at high confidence -> falls back to frontier_planner
            Ok((
                200,
                json!({
                    "answers": [{ "id": "route", "choice": "unclear", "noul": 0.95 }]
                })
                .to_string(),
            )),
        ]);
        let client = JevClient::new(transport.clone());

        let r1 = client
            .classify_route("ts_key", "tell me if claude is waiting", "guide", None, "1 waiting")
            .expect("r1");
        assert_eq!(r1.route, RouteChoice::WatchtowerFleet);
        assert_eq!(r1.decision.seat, JevSeat::Router);

        let r2 = client
            .classify_route("sk-or-key", "something vague", "drive", Some("code"), "none")
            .expect("r2");
        assert_eq!(r2.route, RouteChoice::FrontierPlanner);

        let r3 = client
            .classify_route("ts_key", "hmm maybe?", "guide", None, "none")
            .expect("r3");
        assert_eq!(r3.route, RouteChoice::FrontierPlanner);

        assert_eq!(
            *lock(&transport.seen_urls),
            vec![JEV_DIRECT_URL, JEV_OPENROUTER_URL, JEV_DIRECT_URL]
        );
        assert_eq!(
            *lock(&transport.seen_models),
            vec![JEV_DIRECT_MODEL, JEV_OPENROUTER_MODEL, JEV_DIRECT_MODEL]
        );
    }

    #[test]
    fn seat2_veto_is_strictly_fail_closed_across_scores_errors_and_timeouts() {
        let transport = ScriptedJevTransport::new(vec![
            // Safe & aligned -> Allow
            Ok((
                200,
                json!({
                    "answers": [
                        { "id": "destructive_or_external", "noul": 0.12 },
                        { "id": "matches_user_intent", "noul": 0.91 }
                    ]
                })
                .to_string(),
            )),
            // Destructive >= 0.45 -> Ask
            Ok((
                200,
                json!({
                    "answers": [
                        { "id": "destructive_or_external", "probability": 0.45 },
                        { "id": "matches_user_intent", "probability": 0.92 }
                    ]
                })
                .to_string(),
            )),
            // Intent < 0.60 -> Ask
            Ok((
                200,
                json!({
                    "answers": [
                        { "id": "destructive_or_external", "noul": 0.10 },
                        { "id": "matches_user_intent", "noul": 0.59 }
                    ]
                })
                .to_string(),
            )),
            // Missing field (dialect error) -> Ask (never silent 0.0 allow!)
            Ok((
                200,
                json!({
                    "answers": [
                        { "id": "destructive_or_external" },
                        { "id": "matches_user_intent", "noul": 0.99 }
                    ]
                })
                .to_string(),
            )),
            // Timeout -> Ask
            Err(JevError::Timeout),
        ]);
        let client = JevClient::new(transport);

        assert!(matches!(
            client.veto_control_action("ts_key", "scroll page", "scroll down", "browser"),
            VetoOutcome::Allow { .. }
        ));
        assert!(matches!(
            client.veto_control_action("ts_key", "delete folder", "rm -rf", "terminal"),
            VetoOutcome::Ask { .. }
        ));
        assert!(matches!(
            client.veto_control_action("ts_key", "check logs", "click send", "mail"),
            VetoOutcome::Ask { .. }
        ));
        assert!(matches!(
            client.veto_control_action("ts_key", "click ok", "click ok", "dialog"),
            VetoOutcome::Ask { .. }
        ));
        assert!(matches!(
            client.veto_control_action("ts_key", "click ok", "click ok", "dialog"),
            VetoOutcome::Ask { .. }
        ));
    }

    #[test]
    fn circuit_breaker_opens_after_3_consecutive_failures_for_60_seconds() {
        let mut cb = JevCircuitBreaker::default();
        let t0 = Instant::now();
        assert!(cb.check_at(t0).is_ok());

        cb.record_failure_at(t0, true);
        cb.record_failure_at(t0, true);
        assert_eq!(cb.consecutive_failures(), 2);
        assert!(!cb.is_open_at(t0));
        assert!(cb.check_at(t0).is_ok());

        // 3rd consecutive failure opens for 60s.
        cb.record_failure_at(t0, true);
        assert!(cb.is_open_at(t0));
        assert_eq!(cb.check_at(t0 + Duration::from_secs(59)), Err(JevError::CircuitOpen));

        // After 60s, half-open probe is permitted.
        assert!(cb.check_at(t0 + Duration::from_secs(60)).is_ok());
        // Success closes and resets counter.
        cb.record_success();
        assert_eq!(cb.consecutive_failures(), 0);
        assert!(!cb.is_open_at(t0 + Duration::from_secs(61)));
    }

    #[test]
    fn client_circuit_breaker_short_circuits_without_http_after_three_errors() {
        let transport = ScriptedJevTransport::new(vec![
            Ok((429, "rate limited".into())),
            Ok((503, "unavailable".into())),
            Err(JevError::Timeout),
            // Would succeed if called, but breaker must be open!
            Ok((
                200,
                json!({ "answers": [{ "id": "route", "choice": "watchtower_fleet", "noul": 0.95 }] })
                    .to_string(),
            )),
        ]);
        let client = JevClient::new(transport.clone());

        assert_eq!(
            client.classify_route("ts_key", "a", "guide", None, ""),
            Err(JevError::RateLimited)
        );
        assert_eq!(
            client.classify_route("ts_key", "b", "guide", None, ""),
            Err(JevError::ServerError(503))
        );
        assert_eq!(
            client.classify_route("ts_key", "c", "guide", None, ""),
            Err(JevError::Timeout)
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 3);

        // 4th call MUST NOT hit transport and Seat 2 MUST fail-closed with Ask.
        assert_eq!(
            client.classify_route("ts_key", "d", "guide", None, ""),
            Err(JevError::CircuitOpen)
        );
        let veto = client.veto_control_action("ts_key", "run", "act", "app");
        assert!(matches!(veto, VetoOutcome::Ask { .. }));
        assert_eq!(
            transport.calls.load(Ordering::SeqCst),
            3,
            "open breaker must perform zero HTTP calls"
        );
    }

    #[test]
    fn seat3_watchtower_caches_by_session_and_timestamp_and_is_fail_safe() {
        let transport = ScriptedJevTransport::new(vec![
            // Low score (< 0.70) -> downgrade blocked to waiting
            Ok((200, json!({ "answers": [{ "id": "needs_human", "noul": 0.31 }] }).to_string())),
            // Error on a new timestamp -> fail-safe keeps blocked and does NOT cache
            Err(JevError::Timeout),
            // High score (>= 0.70) on retry -> keep blocked & cache
            Ok((
                200,
                json!({ "answers": [{ "id": "needs_human", "probability": 0.88 }] }).to_string(),
            )),
        ]);
        let client = JevClient::new(transport.clone());

        let first = client.filter_watchtower_needs_you(
            "ts_key",
            "claude:1",
            1000,
            "claude",
            "mini",
            Some("Thinking..."),
        );
        assert!(!first.keep_blocked);
        assert!(!first.from_cache);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        // Same (session_id, updated_at_ms) hits cache with zero extra calls.
        let cached = client.filter_watchtower_needs_you(
            "ts_key",
            "claude:1",
            1000,
            "claude",
            "mini",
            Some("Thinking..."),
        );
        assert!(!cached.keep_blocked);
        assert!(cached.from_cache);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        // Newer updated_at_ms misses cache; timeout fails safe (keeps blocked).
        let err_safe = client.filter_watchtower_needs_you(
            "ts_key",
            "claude:1",
            2000,
            "claude",
            "mini",
            Some("Allow deploy?"),
        );
        assert!(err_safe.keep_blocked);
        assert!(!err_safe.from_cache);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);

        // Retry same timestamp succeeds because errors are not cached.
        let genuine = client.filter_watchtower_needs_you(
            "ts_key",
            "claude:1",
            2000,
            "claude",
            "mini",
            Some("Allow deploy?"),
        );
        assert!(genuine.keep_blocked);
        assert!(!genuine.from_cache);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn test_connection_reports_model_endpoint_and_handles_missing_key() {
        let transport = ScriptedJevTransport::new(vec![Ok((
            200,
            json!({
                "model": "typesafe/jev-1.13",
                "answers": { "ping": { "type": "noul", "noul": 0.99 } }
            })
            .to_string(),
        ))]);
        let client = JevClient::new(transport);

        let missing = client.test_connection(None);
        assert!(!missing.ok);
        assert_eq!(missing.error.as_deref(), Some("jev_missing_key"));

        let ok = client.test_connection(Some("sk-or-test-key"));
        assert!(ok.ok);
        assert_eq!(ok.model.as_deref(), Some(JEV_OPENROUTER_MODEL));
        assert_eq!(ok.endpoint.as_deref(), Some(JEV_OPENROUTER_URL));
        assert!(ok.error.is_none());
    }

    #[test]
    fn classify_voice_intent_enforces_confidence_floor_and_handles_dictation() {
        let transport = ScriptedJevTransport::new(vec![
            Ok((
                200,
                json!({
                    "answers": [{ "id": "intent", "choice": "wingsuit", "noul": 0.92 }]
                })
                .to_string(),
            )),
            Ok((
                200,
                json!({
                    "answers": [{ "id": "intent", "choice": "wingsuit", "probability": 0.72 }]
                })
                .to_string(),
            )),
            Ok((
                200,
                json!({
                    "answers": [{ "id": "intent", "choice": "dictate", "noul": 0.94 }]
                })
                .to_string(),
            )),
        ]);
        let client = JevClient::new(transport);

        assert_eq!(
            client
                .classify_voice_intent("ts_test", "open Chrome and check Gmail", Some("code"))
                .expect("high-confidence wingsuit"),
            true
        );
        assert_eq!(
            client
                .classify_voice_intent("ts_test", "maybe check the report", Some("slack"))
                .expect("below floor falls back to dictate"),
            false
        );
        assert_eq!(
            client
                .classify_voice_intent("ts_test", "Hey Sarah, let's meet at three", Some("slack"))
                .expect("dictation prose"),
            false
        );
    }
}
