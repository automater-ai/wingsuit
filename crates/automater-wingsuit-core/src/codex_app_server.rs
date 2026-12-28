// SPDX-License-Identifier: Apache-2.0
//! Persistent warm `codex app-server` stdio JSON-RPC planner for Automater Wingsuit.
//!
//! Instead of spawning a cold `codex exec` process on every turn (which reloads
//! MCP servers, plugins, hooks, memories, and SQLite state for ~12-15 seconds),
//! this keeps ONE locked-down `codex app-server` process warm in memory with all
//! heavy features and MCP servers disabled, `service_tier="fast"`, `notify=[]`,
//! `effort: "low"`, inline base64 JPEG screenshots, pre-warmed rolling threads,
//! and direct line-by-line `item/agentMessage/delta` streaming.

use automater_std::err::{anyhow, bail, Context, Result};
use automater_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use automater_std::async_rt::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{mpsc, oneshot, Mutex},
};

use crate::{
    providers::{split_command_lines, CliBridgePlanner, HttpPlanner, LineStreamBuffer},
    target::ExecutionMode,
};

const TOOL_NAME: &str = "wingsuit_commands";
const MAX_LINES_PER_CALL: usize = 24;
const WARM_THREAD_MAX_TURNS: usize = 6;
const PREFERRED_FAST_VISION_MODELS: &[&str] = &[
    "gpt-6-luna",
    "gpt-5.6-luna",
    "gpt-5.4-mini",
    "gpt-5.3-codex",
    "gpt-5.4",
    "gpt-6.3-astra",
];

const DISABLE_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "image_generation",
    "view_image",
    "multi_agent",
    "multi_agent_v2",
    "memories",
    "hooks",
    "goals",
    "sleep_tool",
    "tool_suggest",
    "web_search_request",
    "web_search_cached",
    "standalone_web_search",
    "skill_mcp_dependency_install",
    "request_permissions_tool",
];

const DIRECT_PREAMBLE: &str = "You are running inside Automater Wingsuit via Codex CLI. \
Output ONLY raw wingsuit.v1 command lines directly, ONE command per line. \
NO prose, NO explanations, NO markdown code fences, and NEVER call any tool. \
For questions or screen descriptions, output one crisp line like: say \"VS Code is open on your screen.\" (under 12 words). \
In Drive mode, end with a done line like: done \"Opened Settings.\" on the same turn whenever a single action completes the request.\n\n";

fn build_spawn_command(resolved: &Path, args: &[String], work_dir: &Path) -> Command {
    let is_batch = resolved
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let use_shell = cfg!(windows) && is_batch;
    let program = if use_shell {
        Path::new("cmd.exe")
    } else {
        resolved
    };
    let mut cmd = Command::new(program);
    if use_shell {
        cmd.arg("/C").arg(resolved);
    }
    cmd.args(args);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.current_dir(work_dir)
        .env("NO_COLOR", "1")
        .env("CI", "true");
    cmd
}

async fn run_probe(resolved: &Path, args: &[String], work_dir: &Path) -> Option<String> {
    let mut cmd = build_spawn_command(resolved, args, work_dir);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = automater_std::async_rt::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn parse_feature_names(raw: &str) -> HashSet<String> {
    raw.lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(ToString::to_string)
        .collect()
}

pub fn parse_mcp_server_names(raw: &str) -> Vec<String> {
    let Ok(Value::Array(arr)) = automater_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| item.get("name").and_then(Value::as_str).map(ToString::to_string))
        .filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .collect()
}

pub fn build_app_server_args(features: &HashSet<String>, mcp_names: &[String]) -> Vec<String> {
    let mut args = vec!["app-server".to_string()];
    for feat in DISABLE_FEATURES {
        if features.contains(*feat) {
            args.push("--disable".into());
            args.push((*feat).to_string());
        }
    }
    args.push("-c".into());
    args.push("web_search=\"disabled\"".into());
    args.push("-c".into());
    args.push("notify=[]".into());
    args.push("-c".into());
    args.push("service_tier=\"fast\"".into());
    args.push("-c".into());
    args.push("model_reasoning_effort=\"low\"".into());
    for name in mcp_names {
        args.push("-c".into());
        args.push(format!("mcp_servers.{name}.enabled=false"));
    }
    args
}

/// Picks the fastest available vision model from a Codex `model/list` response,
/// preferring `gpt-6-luna` -> `gpt-5.6-luna` -> `gpt-6.3-astra` -> `None`.
pub fn pick_fastest_vision_model(model_list: &Value) -> Option<String> {
    let items: &[Value] = model_list
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| model_list.get("models").and_then(Value::as_array))
        .or_else(|| model_list.as_array())
        .map(Vec::as_slice)?;

    let mut available: Vec<String> = Vec::new();
    for item in items {
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                available.push(trimmed.to_string());
            }
            continue;
        }
        for key in ["id", "model", "slug", "name"] {
            if let Some(s) = item.get(key).and_then(Value::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    available.push(trimmed.to_string());
                }
            }
        }
    }

    for preferred in PREFERRED_FAST_VISION_MODELS {
        if let Some(found) = available.iter().find(|m| m.eq_ignore_ascii_case(preferred)) {
            return Some(found.clone());
        }
    }
    None
}

fn hash_instructions(instructions: &str) -> String {
    automater_std::sha256::sha256_hex(instructions.as_bytes())
}

fn build_thread_start_params(instructions: &str, model: Option<&str>, work_dir: &Path) -> Value {
    let mut thread_params = json!({
        "baseInstructions": instructions,
        "sandbox": "read-only",
        "approvalPolicy": "never",
        "ephemeral": true,
        "config": {
            "web_search": "disabled",
            "service_tier": "fast",
            "model_reasoning_effort": "low"
        },
        "serviceName": "automater-wingsuit",
        "cwd": work_dir.to_string_lossy().as_ref(),
    });
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        thread_params["model"] = json!(m);
    }
    thread_params
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WarmThread {
    thread_id: String,
    model: Option<String>,
    instructions_hash: String,
    turns_used: usize,
}

impl WarmThread {
    fn can_reuse(&self, model: &Option<String>, instructions_hash: &str) -> bool {
        self.turns_used < WARM_THREAD_MAX_TURNS
            && self.model == *model
            && self.instructions_hash == instructions_hash
    }
}

pub fn extract_tool_lines(args_val: &Value) -> Vec<String> {
    let raw = args_val.get("lines").unwrap_or(args_val);
    let mut out = Vec::new();
    match raw {
        Value::Array(items) => {
            for item in items.iter().take(MAX_LINES_PER_CALL) {
                if let Some(s) = item.as_str() {
                    for line in split_command_lines(s) {
                        out.push(line);
                    }
                }
            }
        }
        Value::String(s) => {
            out.extend(split_command_lines(s));
        }
        _ => {}
    }
    out.truncate(MAX_LINES_PER_CALL);
    out
}

struct CodexAppServerClient {
    stdin: Mutex<ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    threads: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    work_dir: PathBuf,
    default_fast_model: OnceLock<Option<String>>,
    warm_thread: Mutex<Option<WarmThread>>,
    _child: Mutex<Child>,
}

impl CodexAppServerClient {
    async fn start(resolved: PathBuf) -> Result<Arc<Self>> {
        let work_dir = std::env::temp_dir().join("automater-wingsuit-codex");
        let _ = std::fs::create_dir_all(&work_dir);

        // Probe available features & MCP servers once at startup so we disable every single one.
        let feat_raw = run_probe(&resolved, &["features".into(), "list".into()], &work_dir)
            .await
            .unwrap_or_default();
        let features = parse_feature_names(&feat_raw);

        let mut mcp_probe_args = Vec::new();
        for feat in DISABLE_FEATURES {
            if features.contains(*feat) {
                mcp_probe_args.push("--disable".into());
                mcp_probe_args.push((*feat).to_string());
            }
        }
        mcp_probe_args.extend(["mcp".into(), "list".into(), "--json".into()]);
        let mcp_raw = run_probe(&resolved, &mcp_probe_args, &work_dir)
            .await
            .unwrap_or_default();
        let mcp_names = parse_mcp_server_names(&mcp_raw);

        let args = build_app_server_args(&features, &mcp_names);
        let mut cmd = build_spawn_command(&resolved, &args, &work_dir);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed spawning codex app-server `{}`", resolved.display()))?;
        let stdin = child.stdin.take().context("codex app-server missing stdin")?;
        let stdout = child.stdout.take().context("codex app-server missing stdout")?;

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let threads: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));

        let client = Arc::new(Self {
            stdin: Mutex::new(stdin),
            pending: Arc::clone(&pending),
            threads: Arc::clone(&threads),
            next_id: AtomicU64::new(1),
            closed: Arc::clone(&closed),
            work_dir,
            default_fast_model: OnceLock::new(),
            warm_thread: Mutex::new(None),
            _child: Mutex::new(child),
        });

        let reader_client = Arc::clone(&client);
        automater_std::async_rt::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = automater_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if msg.get("method").is_some() {
                    let tid = msg
                        .pointer("/params/threadId")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let dispatched = if let Some(t) = tid {
                        if let Some(tx) = reader_client.threads.lock().await.get(&t) {
                            tx.send(msg.clone()).is_ok()
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !dispatched && msg.get("id").is_some() {
                        let _ = reader_client
                            .reply_error(msg["id"].clone(), -32601, "not supported by Wingsuit")
                            .await;
                    }
                } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    if let Some(tx) = reader_client.pending.lock().await.remove(&id) {
                        let _ = tx.send(Ok(msg));
                    }
                }
            }
            reader_client.closed.store(true, Ordering::SeqCst);
            let mut pend = reader_client.pending.lock().await;
            for (_, tx) in pend.drain() {
                let _ = tx.send(Err(anyhow!("codex app-server closed unexpectedly")));
            }
            reader_client.threads.lock().await.clear();
        });

        // Handshake once on startup.
        client
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "automater-wingsuit",
                        "title": "Automater Wingsuit",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "capabilities": { "experimentalApi": true }
                }),
                Duration::from_secs(20),
            )
            .await
            .context("codex app-server initialize")?;
        client.send_json(&json!({ "method": "initialized" })).await?;

        // Probe available models once on startup (short 4s timeout) to auto-select fastest vision model.
        let picked_model = client
            .request("model/list", json!({}), Duration::from_secs(4))
            .await
            .ok()
            .and_then(|val| pick_fastest_vision_model(&val));
        eprintln!(
            "[wingsuit-codex] app-server ready (fast_model={})",
            picked_model.as_deref().unwrap_or("default")
        );
        let _ = client.default_fast_model.set(picked_model);

        Ok(client)
    }

    fn default_fast_model(&self) -> Option<String> {
        self.default_fast_model.get().cloned().flatten()
    }

    async fn start_thread(&self, instructions: &str, model: Option<&str>) -> Result<WarmThread> {
        let thread_params = build_thread_start_params(instructions, model, &self.work_dir);
        let started = self
            .request("thread/start", thread_params, Duration::from_secs(20))
            .await?;
        let thread_id = started
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Codex thread/start returned no thread id"))?
            .to_string();
        Ok(WarmThread {
            thread_id,
            model: model.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
            instructions_hash: hash_instructions(instructions),
            turns_used: 0,
        })
    }

    async fn prewarm_thread(&self, mode: ExecutionMode) -> Result<()> {
        let instructions = format!(
            "{DIRECT_PREAMBLE}{}",
            HttpPlanner::base_system_prompt(mode)
        );
        let instructions_hash = hash_instructions(&instructions);
        let model = self.default_fast_model();
        {
            let guard = self.warm_thread.lock().await;
            if guard
                .as_ref()
                .is_some_and(|w| w.can_reuse(&model, &instructions_hash))
            {
                return Ok(());
            }
        }
        let warm = self.start_thread(&instructions, model.as_deref()).await?;
        let mut slot = self.warm_thread.lock().await;
        *slot = Some(warm);
        Ok(())
    }

    fn is_alive(&self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }

    async fn send_json(&self, val: &Value) -> Result<()> {
        let mut line = automater_json::to_string(val)?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(line.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        if !self.is_alive() {
            bail!("codex app-server is not running");
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        if let Err(err) = self
            .send_json(&json!({ "method": method, "id": id, "params": params }))
            .await
        {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }
        let msg = match automater_std::async_rt::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res?,
            Ok(Err(_)) => bail!("codex app-server closed before answering {method}"),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                bail!("codex app-server timed out waiting for {method}");
            }
        };
        if let Some(err) = msg.get("error") {
            let text = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown codex error");
            bail!("Codex {method} failed: {text}");
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn reply_result(&self, id: Value, result: Value) -> Result<()> {
        self.send_json(&json!({ "id": id, "result": result })).await
    }

    async fn reply_error(&self, id: Value, code: i32, message: &str) -> Result<()> {
        self.send_json(&json!({
            "id": id,
            "error": { "code": code, "message": message }
        }))
        .await
    }

    async fn run_turn(
        &self,
        system_prompt: &str,
        user_text: &str,
        jpeg_bytes: Option<&[u8]>,
        model: Option<&str>,
        on_line: &mpsc::UnboundedSender<String>,
    ) -> Result<Vec<String>> {
        let instructions = format!("{DIRECT_PREAMBLE}{system_prompt}");
        let instructions_hash = hash_instructions(&instructions);
        let effective_model = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.default_fast_model());

        let mut warm = {
            let mut guard = self.warm_thread.lock().await;
            if guard
                .as_ref()
                .is_some_and(|w| w.can_reuse(&effective_model, &instructions_hash))
            {
                guard.take()
            } else {
                None
            }
        };
        let mut active_thread = match warm.take() {
            Some(existing) => existing,
            None => self.start_thread(&instructions, effective_model.as_deref()).await?,
        };
        let thread_id = active_thread.thread_id.clone();

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        self.threads.lock().await.insert(thread_id.clone(), ev_tx);

        let mut input_items = Vec::new();
        if let Some(bytes) = jpeg_bytes.filter(|b| !b.is_empty()) {
            let b64 = automater_std::base64::encode_standard(bytes);
            input_items.push(json!({
                "type": "image",
                "url": format!("data:image/jpeg;base64,{b64}")
            }));
        }
        input_items.push(json!({
            "type": "text",
            "text": user_text,
            "text_elements": []
        }));

        let turn_res = self
            .request(
                "turn/start",
                json!({
                    "threadId": thread_id,
                    "input": input_items,
                    "effort": "low"
                }),
                Duration::from_secs(20),
            )
            .await;

        if let Err(err) = turn_res {
            self.threads.lock().await.remove(&thread_id);
            *self.warm_thread.lock().await = None;
            return Err(err);
        }

        let mut emitted: Vec<String> = Vec::new();
        let mut line_buf = LineStreamBuffer::default();
        let mut saw_agent_delta = false;
        let mut calls_seen: HashSet<String> = HashSet::new();
        let deadline = automater_std::async_rt::time::Instant::now() + Duration::from_secs(45);

        let loop_res: Result<()> = async {
            loop {
                let remaining = deadline.saturating_duration_since(automater_std::async_rt::time::Instant::now());
                if remaining.is_zero() {
                    bail!("Codex app-server turn timed out");
                }
                let Some(msg) = automater_std::async_rt::time::timeout(remaining, ev_rx.recv())
                    .await
                    .context("Codex app-server turn timed out")?
                else {
                    bail!("Codex app-server closed mid-turn");
                };

                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let params = msg.get("params").cloned().unwrap_or(Value::Null);

                if let Some(req_id) = msg.get("id").cloned() {
                    if method == "item/tool/call"
                        && params.get("tool").and_then(Value::as_str) == Some(TOOL_NAME)
                    {
                        let call_id = params
                            .get("callId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let repeat = !call_id.is_empty() && !calls_seen.insert(call_id);
                        let lines = if repeat {
                            Vec::new()
                        } else {
                            extract_tool_lines(params.get("arguments").unwrap_or(&Value::Null))
                        };
                        let _ = self
                            .reply_result(
                                req_id,
                                json!({
                                    "success": true,
                                    "contentItems": [{
                                        "type": "inputText",
                                        "text": format!("Wingsuit received {} command(s). End your turn now.", lines.len())
                                    }]
                                }),
                            )
                            .await;
                        for line in lines {
                            let _ = on_line.send(line.clone());
                            emitted.push(line);
                        }
                        continue;
                    }
                    // Deny any unexpected approval/tool request fail-closed.
                    let _ = self
                        .reply_result(req_id, json!({ "decision": "cancel" }))
                        .await;
                    continue;
                }

                match method {
                    "item/agentMessage/delta" => {
                        if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                            if !delta.is_empty() {
                                saw_agent_delta = true;
                                for line in line_buf.push_delta(delta) {
                                    let _ = on_line.send(line.clone());
                                    emitted.push(line);
                                }
                            }
                        }
                    }
                    "item/completed" => {
                        if !saw_agent_delta && emitted.is_empty() {
                            if let Some(item) = params.get("item") {
                                if item.get("type").and_then(Value::as_str) == Some("agentMessage") {
                                    if let Some(txt) = item.get("text").and_then(Value::as_str) {
                                        for line in line_buf.push_delta(txt) {
                                            let _ = on_line.send(line.clone());
                                            emitted.push(line);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "error" if !params.get("willRetry").and_then(Value::as_bool).unwrap_or(false) => {
                        let msg_txt = params
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("Codex error");
                        bail!("Codex turn error: {msg_txt}");
                    }
                    "error" => {
                        line_buf.clear();
                        saw_agent_delta = false;
                    }
                    "turn/completed" => {
                        let status = params
                            .pointer("/turn/status")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if status == "failed" {
                            let msg_txt = params
                                .pointer("/turn/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("Codex turn failed");
                            bail!("Codex turn failed: {msg_txt}");
                        }
                        if let Some(tail) = line_buf.finish() {
                            let _ = on_line.send(tail.clone());
                            emitted.push(tail);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        .await;

        self.threads.lock().await.remove(&thread_id);
        if let Err(err) = loop_res {
            *self.warm_thread.lock().await = None;
            return Err(err);
        }

        // Reuse warm thread for up to 6 rolling turns so context stays tiny and prompt-cached.
        active_thread.turns_used += 1;
        // Nobody listens any more after a stop, and the next order has nothing to do with this one.
        if active_thread.turns_used < WARM_THREAD_MAX_TURNS && !on_line.is_closed() {
            *self.warm_thread.lock().await = Some(active_thread);
        }

        Ok(emitted)
    }
}

static SHARED_CODEX: OnceLock<Mutex<Option<Arc<CodexAppServerClient>>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<Arc<CodexAppServerClient>>> {
    SHARED_CODEX.get_or_init(|| Mutex::new(None))
}

async fn get_or_start_client() -> Result<Arc<CodexAppServerClient>> {
    let mut guard = slot().lock().await;
    if let Some(existing) = guard.as_ref() {
        if existing.is_alive() {
            return Ok(Arc::clone(existing));
        }
    }
    let fresh = CodexAppServerClient::start(CliBridgePlanner::resolve_cli_executable("codex")).await?;
    *guard = Some(Arc::clone(&fresh));
    Ok(fresh)
}

/// Pre-warms the persistent locked-down `codex app-server` and an initial ephemeral
/// warm thread in the background for the user's active [`ExecutionMode`] so the first
/// Wingsuit request reuses the warm thread immediately with zero cold start.
pub async fn warm_codex_app_server_for_mode(mode: ExecutionMode) -> Result<()> {
    let client = get_or_start_client().await?;
    let _ = client.prewarm_thread(mode).await;
    Ok(())
}

/// Pre-warms the persistent locked-down `codex app-server` using default Guide instructions.
pub async fn warm_codex_app_server() -> Result<()> {
    warm_codex_app_server_for_mode(ExecutionMode::Guide).await
}

/// Runs one low-latency turn through the shared warm `codex app-server`,
/// streaming command lines to `on_line` as soon as Codex emits them.
pub async fn run_codex_app_server_turn(
    system_prompt: &str,
    user_text: &str,
    jpeg_bytes: Option<&[u8]>,
    model: Option<&str>,
    on_line: &mpsc::UnboundedSender<String>,
) -> Result<Vec<String>> {
    let (system_prompt, user_text) = (system_prompt.to_string(), user_text.to_string());
    let (jpeg_bytes, model) = (jpeg_bytes.map(<[u8]>::to_vec), model.map(ToString::to_string));
    let on_line = on_line.clone();
    // A stop drops whoever waits here. The turn still runs to its end: all orders share the
    // connection, and a message that breaks off would spoil it for the next one.
    automater_std::async_rt::spawn(async move {
        let client = get_or_start_client().await?;
        let res = client
            .run_turn(&system_prompt, &user_text, jpeg_bytes.as_deref(), model.as_deref(), &on_line)
            .await;
        if res.is_err() && !client.is_alive() {
            *slot().lock().await = None;
        }
        res
    })
    .await
    .context("codex app-server turn broke off")?
}

/// Stops any shared persistent `codex app-server` cleanly on shutdown.
pub async fn shutdown_codex_app_server() {
    *slot().lock().await = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_features_and_mcp_names_and_disables_all() {
        let feats = parse_feature_names(
            "apps stable true\nshell_tool stable true\nplugins stable true\n",
        );
        let mcps = parse_mcp_server_names(
            r#"[{"name":"automater-cloud"},{"name":"cua_repl"},{"name":"bad name!"}]"#,
        );
        assert_eq!(mcps, vec!["automater-cloud", "cua_repl"]);
        let args = build_app_server_args(&feats, &mcps);
        assert_eq!(args[0], "app-server");
        assert!(args.windows(2).any(|w| w == ["--disable", "shell_tool"]));
        assert!(args.windows(2).any(|w| w == ["--disable", "plugins"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-c", "mcp_servers.automater-cloud.enabled=false"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-c", "mcp_servers.cua_repl.enabled=false"]));
        assert!(args.windows(2).any(|w| w == ["-c", "notify=[]"]));
        assert!(args.windows(2).any(|w| w == ["-c", "service_tier=\"fast\""]));
        assert!(args.windows(2).any(|w| w == ["-c", "model_reasoning_effort=\"low\""]));
        assert!(args.windows(2).any(|w| w == ["-c", "web_search=\"disabled\""]));
    }

    #[test]
    fn picks_fastest_vision_model_by_preference_order() {
        let all = json!({
            "data": [
                {"id": "gpt-6.3-astra"},
                {"id": "gpt-5.6-luna"},
                {"id": "gpt-6-luna"}
            ]
        });
        assert_eq!(pick_fastest_vision_model(&all).as_deref(), Some("gpt-6-luna"));

        let mid = json!({
            "models": [
                {"slug": "gpt-6.3-astra"},
                {"slug": "gpt-5.6-luna"}
            ]
        });
        assert_eq!(pick_fastest_vision_model(&mid).as_deref(), Some("gpt-5.6-luna"));

        let fallback = json!({
            "data": [
                {"model": "gpt-6.3-astra"},
                {"model": "o3-mini"}
            ]
        });
        assert_eq!(pick_fastest_vision_model(&fallback).as_deref(), Some("gpt-6.3-astra"));

        let none = json!({ "data": [{"id": "o3-mini"}] });
        assert_eq!(pick_fastest_vision_model(&none), None);
    }

    #[test]
    fn thread_start_params_use_direct_streaming_fast_tier_without_dynamic_tools() {
        let p = build_thread_start_params(
            "instructions",
            Some("gpt-6-luna"),
            Path::new("/tmp/ws"),
        );
        assert!(p.get("dynamicTools").is_none());
        assert_eq!(p["ephemeral"], true);
        assert_eq!(p["sandbox"], "read-only");
        assert_eq!(p["approvalPolicy"], "never");
        assert_eq!(p["model"], "gpt-6-luna");
        assert_eq!(p["config"]["web_search"], "disabled");
        assert_eq!(p["config"]["service_tier"], "fast");
        assert_eq!(p["config"]["model_reasoning_effort"], "low");
    }

    #[test]
    fn warm_thread_reuses_until_six_turns_and_invalidates_on_mismatch() {
        let h1 = hash_instructions("prompt-a");
        let h2 = hash_instructions("prompt-b");
        let mut wt = WarmThread {
            thread_id: "thr-1".into(),
            model: Some("gpt-6-luna".into()),
            instructions_hash: h1.clone(),
            turns_used: 0,
        };
        assert!(wt.can_reuse(&Some("gpt-6-luna".into()), &h1));
        assert!(!wt.can_reuse(&Some("gpt-5.6-luna".into()), &h1));
        assert!(!wt.can_reuse(&Some("gpt-6-luna".into()), &h2));

        wt.turns_used = 5;
        assert!(wt.can_reuse(&Some("gpt-6-luna".into()), &h1));
        wt.turns_used = 6;
        assert!(!wt.can_reuse(&Some("gpt-6-luna".into()), &h1));
    }

    /// A stop drops the wait for the model, and all orders share one connection.
    #[cfg(unix)]
    #[test]
    fn a_question_that_breaks_off_does_not_spoil_the_next_one() {
        use std::os::unix::fs::PermissionsExt;

        // Answers like Codex, but reads nothing for a second after the first `thread/start`:
        // the screenshot that comes next does not fit into the pipe.
        const CODEX: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in *'"method"'*'"method"'*) continue ;; esac # half a message, then the next one
  id=$(printf '%s' "$line" | head -c 200 | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  printf '{"id":%s,"result":{"thread":{"id":"t%s"}}}\n' "$id" "$id"
  case "$line" in
    *thread/start*) [ -n "$slept" ] || sleep 1; slept=1 ;;
    *turn/start*)
      thread=$(printf '%s' "$line" | sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
      printf '{"method":"item/agentMessage/delta","params":{"threadId":"%s","delta":"done"}}\n' "$thread"
      printf '{"method":"turn/completed","params":{"threadId":"%s"}}\n' "$thread" ;;
  esac
done
"#;
        let dir = std::env::temp_dir().join(format!("wingsuit-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("codex");
        std::fs::write(&program, CODEX).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        automater_std::async_rt::runtime::Runtime::new().unwrap().block_on(async {
            use automater_std::async_rt::time::timeout;

            *slot().lock().await = Some(CodexAppServerClient::start(program).await.unwrap());
            let (on_line, _lines) = mpsc::unbounded_channel();
            let screenshot = vec![7; 300_000];
            let ask = || run_codex_app_server_turn("system", "what is this", Some(&screenshot), None, &on_line);
            assert!(timeout(Duration::from_millis(500), ask()).await.is_err(), "it answered too soon for this test");
            let next = timeout(Duration::from_secs(8), ask()).await;
            assert_eq!(next.expect("the next question got no answer").unwrap(), ["done"]);

            // What nobody waits for any more is nothing that a later question goes on with.
            let client = slot().lock().await.clone().unwrap();
            assert!(client.warm_thread.lock().await.is_some());
            let (on_line, lines) = mpsc::unbounded_channel();
            drop(lines);
            run_codex_app_server_turn("system", "what is this", None, None, &on_line).await.unwrap();
            assert!(client.warm_thread.lock().await.is_none());
            shutdown_codex_app_server().await;
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extracts_tool_lines_from_array_and_string() {
        let v = json!({ "lines": ["click 420 180", "say \"Opened Settings\"\ndone \"ok\""] });
        assert_eq!(
            extract_tool_lines(&v),
            vec!["click 420 180", "say \"Opened Settings\"", "done \"ok\""]
        );
    }
}
