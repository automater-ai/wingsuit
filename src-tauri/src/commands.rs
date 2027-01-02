// SPDX-License-Identifier: MPL-2.0
//! The IPC surface (`src/contracts/ipc.ts`). Every command returns
//! `Result<T, String>`; after anything changes the host emits
//! [`STATE_EVENT`] with a full `MiniState`.

use crate::{
    activity::RecentActivity,
    bar,
    chats::{SearchScope, UnifiedSearchResult},
    dictation::Notify,
    monitors,
    settings::SettingsPatch,
    state::{MiniHost, MiniState, Take},
};
use automater_local_index::{GetResult, SearchResult};
use std::{
    path::PathBuf,
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    thread,
};
use tauri::{AppHandle, Emitter, Manager, Monitor, State, WebviewWindow};

pub const STATE_EVENT: &str = "mini://state";
pub const HOTKEY_ACTION_EVENT: &str = "mini://hotkey-action";

#[derive(Default)]
pub struct HotkeyCapture(AtomicBool);

impl HotkeyCapture {
    pub fn active(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn set(&self, active: bool) {
        self.0.store(active, Ordering::Relaxed);
    }
}

#[tauri::command]
pub fn mini_hotkey_recording(capture: State<'_, HotkeyCapture>, active: bool) -> Result<(), String> {
    capture.set(active);
    Ok(())
}

/// Keep destinations in the host so the local webview never supplies a URL.
#[derive(Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Destination {
    Desktop,
    Lite,
    Mobile,
    Website,
    Account,
    Downloads,
    MiniInfo,
    MiniConfirm,
    LiteInfo,
    DesktopInfo,
    MobileInfo,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DestinationMenu {
    Usage,
    UsagePopover,
    MoreApps,
    Preview,
}

fn destination_url(destination: &Destination, menu: Option<DestinationMenu>) -> String {
    let base = match destination {
        Destination::Desktop => "https://automater.ai/downloads/?app=desktop",
        Destination::Lite => "https://automater.ai/downloads/",
        Destination::Mobile => "https://automater.ai/downloads/?app=mobile",
        Destination::Website => "https://automater.ai/",
        Destination::Downloads => "https://automater.ai/downloads/",
        Destination::Account => "https://account.automater.ai/",
        // Explicit user action only. No app identifier, referral tags or device data.
        Destination::MiniConfirm => return "https://automater.ai/downloads/?app=mini#confirm-mini".into(),
        Destination::MiniInfo => "https://automater.ai/mini/",
        Destination::LiteInfo => "https://automater.ai/lite/",
        Destination::DesktopInfo => "https://automater.ai/desktop/",
        Destination::MobileInfo => "https://automater.ai/mobile/",
    };
    // Match appSiteLink in the standalone build. The dot keeps the app marker
    // outside the customer referral code alphabet on both Site and Account.
    let surface = match (destination, menu) {
        (Destination::Website | Destination::Account, _) => "quick-menu",
        (Destination::Lite, Some(DestinationMenu::Usage)) => "usage",
        (Destination::Lite, Some(DestinationMenu::UsagePopover)) => "usage-popover",
        (_, Some(DestinationMenu::MoreApps)) => "more-apps",
        (Destination::Lite, Some(DestinationMenu::Preview)) => "preview",
        _ => "settings",
    };
    let mut url = tauri::Url::parse(base).expect("fixed Mini menu URL");
    url.query_pairs_mut()
        .append_pair("ref", "app.mini")
        .append_pair("src", &format!("app-mini-{surface}"))
        .append_pair("utm_source", "automater-mini")
        .append_pair("utm_medium", "referral")
        .append_pair("utm_content", surface);
    url.into()
}

#[tauri::command(async)]
pub fn mini_open_destination(destination: Destination, menu: Option<DestinationMenu>) -> Result<(), String> {
    let url = destination_url(&destination, menu);
    automater_std::open::that_detached(url).map_err(|_| "browser_unavailable".to_string())
}

/// Opens a cached ambient AI News headline by index. The URL always comes from
/// the host's own validated `https://` cache, never directly from the webview.
#[tauri::command(async)]
pub fn mini_open_news_item(app: AppHandle, index: usize) -> Result<(), String> {
    let url = app
        .state::<MiniHost>()
        .ticker_news_url(index)
        .ok_or_else(|| "destination_open_failed".to_string())?;
    automater_std::open::that_detached(&url).map_err(|_| "destination_open_failed".to_string())
}

pub fn emit_state(app: &AppHandle, host: &MiniHost) -> MiniState {
    let state = host.snapshot();
    let _ = app.emit(STATE_EVENT, &state);
    crate::wingsuit_overlay::end_question(app, state.wingsuit.pending_confirm.is_some());
    state
}

/// What a take calls when its state changes: a fresh `mini://state`.
pub fn notifier(app: AppHandle) -> Notify {
    Arc::new(move || {
        let host = app.state::<MiniHost>();
        emit_state(&app, &host);
    })
}

#[tauri::command]
pub fn mini_get_state(host: State<'_, MiniHost>) -> Result<MiniState, String> {
    Ok(host.snapshot())
}

/// The computer-owned look: one bounded read of the report Core saves in the
/// shared dirs (primary first, legacy second — the same resolver as every
/// shared file). The webview asks at boot, when the Appearance page opens
/// and when the opt-in flips; there is no timer and no watching, and the
/// answer is the LAST report Core saved, never a liveness claim.
#[tauri::command]
pub fn mini_shared_look_read(host: State<'_, MiniHost>) -> Result<crate::shared_look::SharedLookRead, String> {
    Ok(crate::shared_look::read_report(&host.shared))
}

/// Off the event-loop thread (`async`): a hotkey change registers, and
/// registering waits for that thread.
#[tauri::command(async)]
pub fn mini_set_settings(app: AppHandle, patch: SettingsPatch) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    let start_at_login = host.current_settings().autostart;
    let before = host.current_settings().usage_providers;
    let width_changed = patch.bar_width.is_some();
    host.set_settings(patch)?;
    if width_changed {
        let cur = host.current_settings();
        bar::sync_saved_width(&app, cur.bar_width, cur.minimal_mode);
    }
    let now = host.current_settings().autostart;
    if now != start_at_login {
        crate::autostart::apply(&app, now);
    }
    let picks_changed = host.current_settings().usage_providers != before;
    let state = emit_state(&app, &host);
    if picks_changed {
        let handle = app.clone();
        let _ = thread::Builder::new().name("mini-usage".into()).spawn(move || {
            let host = handle.state::<MiniHost>();
            if host.poll_usage(true) {
                emit_state(&handle, &host);
            }
        });
    }
    Ok(state)
}

#[tauri::command(async)]
pub fn mini_dictionary_upsert(app: AppHandle, entry: crate::dictionary::Edit) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.dictionary.upsert(entry)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_dictionary_remove(app: AppHandle, id: String) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.dictionary.remove(&id)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command]
pub fn mini_history_recent(host: State<'_, MiniHost>, limit: u32) -> Result<Vec<Take>, String> {
    Ok(recent_takes(&host, limit))
}

/// Newest first; lines that are not a `Take` are skipped.
fn recent_takes(host: &MiniHost, limit: u32) -> Vec<Take> {
    host.activity.recent_takes(limit as usize)
}

#[tauri::command(async)]
pub fn mini_history_purge(app: AppHandle) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let result = host.purge_history();
    emit_state(&app, &host);
    result.map_err(|_| "activity_clear_failed".into())
}

#[tauri::command(async)]
pub fn mini_activity_recent(app: AppHandle, limit: u32) -> Result<RecentActivity, String> {
    let host = app.state::<MiniHost>();
    let limit = limit as usize;
    Ok(RecentActivity { takes: host.activity.recent_takes(limit), agents: host.activity.recent_agents(limit) })
}

#[tauri::command(async)]
pub fn mini_activity_clear(app: AppHandle) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let result = host.clear_all_activity();
    bar::clear_agent(&app);
    emit_state(&app, &host);
    result.map_err(|_| "activity_clear_failed".into())
}

#[tauri::command(async)]
pub fn mini_activity_replay(app: AppHandle, id: String) -> Result<(), String> {
    app.state::<MiniHost>().replay_agent(&id)
}

/// Close: to the tray, with the size and place the bar took put back. Off
/// the event-loop thread, which a window query of the bar's waits for.
#[tauri::command(async)]
pub fn mini_window_hide(app: AppHandle) -> Result<(), String> {
    app.state::<HotkeyCapture>().set(false);
    bar::hide(&app);
    Ok(())
}

/// The bar's pointer and key activity (`pointer` stops the countdown, `open`
/// makes it the normal window).
#[tauri::command(async)]
pub fn mini_bar_activity(app: AppHandle, kind: bar::Activity) -> Result<(), String> {
    bar::activity(&app, kind);
    Ok(())
}

/// MCP launches the executable directly. Never shell-quote a path in JSON.
#[tauri::command]
pub fn mini_mcp_config() -> Result<String, String> {
    let exe = crate::hooks_installer::mini_executable()
        .filter(|path| path.is_absolute())
        .ok_or("mcp_path_unavailable")?;
    mcp_config_for(&exe)
}

fn mcp_config_for(exe: &std::path::Path) -> Result<String, String> {
    let command = exe.to_str().ok_or("mcp_path_unavailable")?;
    Ok(serde_json::json!({
        "mcpServers": {
            "automater-recall": { "command": command, "args": ["mcp"] }
        }
    }).to_string())
}

/// Re-read Lite's snapshot or check the picked providers.
#[tauri::command]
pub async fn mini_usage_refresh(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        host.poll_usage(true);
        emit_state(&app, &host)
    })
    .await
    .map_err(|_| "usage_refresh_failed".to_string())
}

/// The strip or drawer size in CSS pixels, measured by the webview.
/// Supports Concept C horizontal + vertical morphing (`width`, `height`) as
/// well as legacy height-only and drawer resizes.
#[tauri::command(async)]
pub fn mini_bar_size(
    app: AppHandle,
    width: Option<f64>,
    height: f64,
    drawer: Option<bool>,
) -> Result<(), String> {
    if drawer.unwrap_or(false) {
        bar::resize(&app, height, true);
    } else if let Some(width) = width {
        bar::set_size(&app, width, height);
    } else {
        bar::resize(&app, height, false);
    }
    Ok(())
}

/// The monitor the bar is on.
#[tauri::command]
pub fn mini_bar_monitor(window: WebviewWindow) -> Result<Option<Monitor>, String> {
    Ok(monitors::of_window(&window))
}

/// Edge-anchored live horizontal drag-resize for Mini's floating bar.
/// Keeps the opposite edge pinned while dragging; persists saved width & anchor on `commit`.
#[tauri::command(async)]
pub fn mini_bar_horizontal_resize(
    app: AppHandle,
    width: f64,
    height: f64,
    anchor_edge: String,
    commit: bool,
) -> Result<Option<MiniState>, String> {
    let anchor = bar::HorizontalAnchor::parse(&anchor_edge);
    let _ = bar::horizontal_resize(&app, width, height, anchor, commit);
    if commit {
        let host = app.state::<MiniHost>();
        return Ok(Some(emit_state(&app, &host)));
    }
    Ok(None)
}

/// Starts a take from the window, Catch Pad, or floating pill.
/// Defaults to `Origin::Window` (never auto-pastes). Only constructs `Origin::Pill`
/// when `origin == Some("pill")` AND a fresh, validated external target exists.
#[tauri::command]
pub async fn mini_dictation_start(
    app: AppHandle,
    origin: Option<String>,
) -> Result<(), String> {
    let requested = origin.as_deref().unwrap_or("window");
    let resolved_origin = match requested {
        "window" => crate::dictation::Origin::Window,
        "pad" => crate::dictation::Origin::Pad,
        "pill" => match app.state::<MiniHost>().fresh_external_target() {
            Some(target) => crate::dictation::Origin::Pill { target },
            None => crate::dictation::Origin::Window,
        },
        _ => return Err("invalid_dictation_origin".to_string()),
    };
    let front = match resolved_origin {
        crate::dictation::Origin::Pill { target } => Some(target),
        _ => None,
    };
    let notify = bar::track_take(&app, front, notifier(app.clone()), false);
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        host.start_take_with_origin(notify, resolved_origin)
    })
    .await
    .map_err(|_| "take_failed".to_string())?
}

/// Stop: the take is transcribed and kept. Nothing running: nothing happens.
#[tauri::command]
pub fn mini_dictation_stop(host: State<'_, MiniHost>) -> Result<(), String> {
    host.stop_take();
    Ok(())
}

/// Cancel: the take is thrown away.
#[tauri::command]
pub fn mini_dictation_cancel(host: State<'_, MiniHost>) -> Result<(), String> {
    host.cancel_take();
    Ok(())
}

/// Take over from the app that holds dictation, then arm the hotkey. Off the
/// event-loop thread for the same reason as [`mini_set_settings`].
#[tauri::command(async)]
pub fn mini_owner_take_over(app: AppHandle) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let taken = host.take_over();
    emit_state(&app, &host);
    taken
}

/// Downloads the missing models and answers when the run ends: `Ok` once
/// done or paused, `download_failed`, `download_busy`. Progress arrives as
/// `mini://state`; a second Start while one runs answers at once.
#[tauri::command]
pub async fn mini_models_download_start(app: AppHandle) -> Result<(), String> {
    let Some(done) = app.state::<MiniHost>().start_downloads(notifier(app.clone())) else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || done.recv().unwrap_or_else(|_| Err("download_failed".into())))
        .await
        .map_err(|_| "download_failed".to_string())?
}

/// Pause: the partial file stays and the next Start resumes it.
#[tauri::command]
pub fn mini_models_download_pause(host: State<'_, MiniHost>) -> Result<(), String> {
    host.downloads.pause();
    Ok(())
}

/// Talk back on or off. Off the event-loop thread: it waits for a Settings
/// change that may be registering a hotkey.
#[tauri::command(async)]
pub fn mini_talkback_set_enabled(app: AppHandle, enabled: bool) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let changed = host.set_talk_back_enabled(enabled, notifier(app.clone()));
    emit_state(&app, &host);
    changed
}

/// The Kokoro voice agents speak with; `invalid_voice` for any other id.
#[tauri::command(async)]
pub fn mini_talkback_set_voice(app: AppHandle, voice: String) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let changed = host.set_talk_back_voice(&voice);
    emit_state(&app, &host);
    changed
}

/// Test speak: queues "This is how your agents will sound." in the chosen
/// voice; `voice_missing` until Kokoro is downloaded.
#[tauri::command]
pub fn mini_talkback_test(app: AppHandle, host: State<'_, MiniHost>) -> Result<(), String> {
    host.talk_back_test(notifier(app))
}

/// Immediately silences active talkback audio, clears active `agent_speech`
/// caption, and returns any bar `'agent'` content back to `'home'`.
#[tauri::command(async)]
pub fn mini_talkback_stop(app: AppHandle) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.stop_talkback();
    bar::stop_agent(&app);
    Ok(emit_state(&app, &host))
}

/// Refresh public live Model Speeds (official non-local-only builds).
#[tauri::command]
pub async fn mini_model_speeds_refresh(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let _ = host.poll_model_speeds(true);
        emit_state(&app, &host)
    })
    .await
    .map_err(|_| "model_speeds_refresh_failed".to_string())
}

/// Refresh AI news headlines feed (Lite cache + official non-local-only public news).
#[tauri::command]
pub async fn mini_news_refresh(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let _ = host.refresh_news();
        emit_state(&app, &host)
    })
    .await
    .map_err(|_| "news_refresh_failed".to_string())
}

/// The system folder picker; `folder_not_chosen` when
/// the user closes it. Blocks, so only async commands call it.
fn pick_folder(_app: &AppHandle, _window: &WebviewWindow) -> Result<PathBuf, String> {
    automater_std::dialog::blocking_pick_folder(None)
        .ok_or_else(|| "folder_not_chosen".to_string())
}

/// Add a project folder: the picker, then Mini's Claude Code hooks in that
/// project's `.claude/settings.local.json` (`hooks_not_installed`). From then
/// on Claude and Codex ask Mini too (`answers_port_unavailable`,
/// `codex_hooks_not_changed`: the project is added all the same).
#[tauri::command(async)]
pub fn mini_hooks_add_project(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    let folder = pick_folder(&app, &window)?;
    let host = app.state::<MiniHost>();
    let added = host.add_hook_project(&folder);
    emit_state(&app, &host);
    added
}

/// Remove: Mini's hooks come out of a saved project, the user's stay.
#[tauri::command(async)]
pub fn mini_hooks_remove_project(app: AppHandle, path: String) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let removed = host.remove_hook_project(&path);
    emit_state(&app, &host);
    removed
}

/// "Turn on answers": the same hooks once more, for a saved project only.
#[tauri::command(async)]
pub fn mini_answers_turn_on(app: AppHandle, path: String) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let turned_on = host.turn_on_answers(&path);
    emit_state(&app, &host);
    turned_on
}

/// Settings "Change" for the models folder: the picker, then Mini's own
/// `settings.modelsDir`. The shared `voice-models.json` is never rewritten.
#[tauri::command(async)]
pub fn mini_models_dir_pick(app: AppHandle, window: WebviewWindow) -> Result<MiniState, String> {
    let folder = pick_folder(&app, &window)?;
    let host = app.state::<MiniHost>();
    host.set_settings(SettingsPatch { models_dir: Some(Some(folder.to_string_lossy().into_owned())), ..SettingsPatch::default() })?;
    Ok(emit_state(&app, &host))
}

/// Query or list local Core-5 chat sessions from the shared SQLite FTS5 index.
#[tauri::command]
pub async fn mini_chats_list(
    app: AppHandle,
    query: Option<String>,
    provider: Option<String>,
    project: Option<String>,
    limit: Option<usize>,
    cursor: Option<usize>,
) -> Result<crate::ipc_json::IpcJson<SearchResult>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<MiniHost>()
            .chats
            .list_sessions(query, provider, project, limit, cursor)
            .map(crate::ipc_json::IpcJson)
    })
    .await
    .map_err(|_| "chats_search_failed".to_string())?
}

/// Read one masked chat session (bounded full transcript or excerpt window).
#[tauri::command]
pub async fn mini_chats_get(
    app: AppHandle,
    session_id: String,
    level: Option<String>,
    around: Option<u32>,
    cursor: Option<u32>,
    max_tokens: Option<usize>,
) -> Result<crate::ipc_json::IpcJson<GetResult>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<MiniHost>()
            .chats
            .get_session(session_id, level, around, cursor, max_tokens)
            .map(crate::ipc_json::IpcJson)
    })
    .await
    .map_err(|_| "chats_read_failed".to_string())?
}

/// Force an incremental refresh of the shared Core-5 chat index and emit state.
#[tauri::command]
pub async fn mini_chats_refresh(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let _ = host.chats.refresh(true)?;
        Ok(emit_state(&app, &host))
    })
    .await
    .map_err(|_| "chats_refresh_failed".to_string())?
}

/// Unified `Ctrl+K` Search Everything: Core-5 chats + dictation takes + agent
/// speech lines + built-in quick actions.
#[tauri::command]
pub async fn mini_search_everything(
    app: AppHandle,
    query: String,
    scope: Option<SearchScope>,
    limit: Option<usize>,
) -> Result<UnifiedSearchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let takes = host.activity.recent_takes(200);
        let agents = host.activity.recent_agents(200);
        host.chats
            .search_everything(query, scope.unwrap_or_default(), limit, takes, agents)
    })
    .await
    .map_err(|_| "chats_search_failed".to_string())?
}

/// Open a chat session's local project folder in the OS file manager.
#[tauri::command]
pub async fn mini_chats_open_folder(app: AppHandle, session_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = app.state::<MiniHost>().chats.session_folder(&session_id)?;
        automater_std::open::that_detached(&folder).map_err(|_| "chat_folder_unavailable".to_string())
    })
    .await
    .map_err(|_| "chat_folder_unavailable".to_string())?
}

#[tauri::command]
pub async fn mini_wingsuit_run(
    app: AppHandle,
    utterance: String,
) -> Result<crate::wingsuit::WingsuitTaskItem, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        host.wingsuit_voice.clear_error();
        let active_app = host.active_app_process();
        let jev_enabled = host.current_settings().jev_enabled;
        if host.wingsuit.disclosure_accepted()
            && matches!(
                crate::wingsuit::match_local_fast_path(&utterance, active_app.as_deref(), &[]),
                Some(crate::wingsuit::LocalFastAction::PanicStop)
            )
        {
            perform_wingsuit_panic_stop(&app);
        }
        let progress_app = app.clone();
        let step_app = app.clone();
        let spoke_midflight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spoke_step = std::sync::Arc::clone(&spoke_midflight);
        match host.wingsuit.run_utterance_with_context(
            &utterance,
            active_app.as_deref(),
            jev_enabled,
            false,
            || {
                let h = progress_app.state::<MiniHost>();
                emit_state(&progress_app, &h);
            },
            move |step, mode| {
                if let Some(payload) = crate::wingsuit_overlay::payload_from_step(&step_app, step, mode) {
                    crate::wingsuit_overlay::show_payload(&step_app, &payload);
                }
                // Speak the first spoken answer immediately mid-flight instead of waiting for turn end.
                let mid_text = match &step.command {
                    automater_wingsuit_core::Command::Say { text } if !text.trim().is_empty() => Some(text.as_str()),
                    automater_wingsuit_core::Command::Draw(
                        automater_wingsuit_core::DrawCommand::Answer { markdown },
                    ) if !markdown.trim().is_empty() => Some(markdown.as_str()),
                    _ => None,
                };
                if let Some(txt) = mid_text {
                    if !spoke_step.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        step_app.state::<MiniHost>().speak_wingsuit_reply(txt);
                    }
                }
            },
        ) {
            Ok((item, report)) => {
                let overlay_payload = crate::wingsuit_overlay::payload_from_report(&app, &report);
                crate::wingsuit_overlay::show_payload(&app, &overlay_payload);
                if item.awaiting_confirm.is_some() {
                    host.play_alert_cue(crate::speech::AlertCue::NeedsYou);
                } else if item.completed && !spoke_midflight.load(std::sync::atomic::Ordering::SeqCst) {
                    host.play_alert_cue(crate::speech::AlertCue::TaskDone);
                }
                if !spoke_midflight.load(std::sync::atomic::Ordering::SeqCst) {
                    if let Some(answer) = item.answer.as_deref() {
                        host.speak_wingsuit_reply(answer);
                    }
                }
                emit_state(&app, &host);
                Ok(item)
            }
            Err(err) => {
                host.play_alert_cue(crate::speech::AlertCue::Error);
                emit_state(&app, &host);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| "wingsuit_run_failed".to_string())?
}

#[tauri::command(async)]
pub fn mini_wingsuit_voice_start(app: AppHandle, for_search: Option<bool>) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let is_search = for_search.unwrap_or(false);
    let notify_app = app.clone();
    let final_app = app.clone();
    let res = host.start_wingsuit_voice_with_prewarm(
        false,
        !is_search,
        std::sync::Arc::new(move || {
            let h = notify_app.state::<MiniHost>();
            emit_state(&notify_app, &h);
        }),
        std::sync::Arc::new(move |text| {
            if !is_search && !text.trim().is_empty() {
                final_app.state::<MiniHost>().play_wingsuit_ack();
            }
            let _ = final_app.emit("mini://wingsuit-voice-final", text);
        }),
    );
    emit_state(&app, &host);
    res
}

#[tauri::command]
pub fn mini_wingsuit_voice_stop(host: State<'_, MiniHost>) -> Result<(), String> {
    host.stop_wingsuit_voice();
    Ok(())
}

#[tauri::command]
pub fn mini_wingsuit_voice_cancel(app: AppHandle, host: State<'_, MiniHost>) -> Result<(), String> {
    host.cancel_wingsuit_voice();
    emit_state(&app, &host);
    Ok(())
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_speak_replies(app: AppHandle, enabled: bool) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.set_speak_replies(enabled)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_mode(
    app: AppHandle,
    mode: crate::ipc_json::IpcJson<automater_wingsuit_core::ExecutionMode>,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.set_mode(mode.into_inner())?;
    Ok(emit_state(&app, &host))
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WingsuitPreviewFrame {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
    pub source: String,
    pub target_label: String,
}

/// Captures a single privacy-guarded JPEG preview thumbnail of what Control works in, for
/// the Control card: its one app (`app`), or the primary display (`screen`).
#[tauri::command]
pub async fn mini_wingsuit_preview_frame(app: AppHandle) -> Result<WingsuitPreviewFrame, String> {
    let host = app.state::<MiniHost>();
    // The page asks every few seconds. In the tray, nobody sees the picture.
    if app.get_webview_window("main").is_some_and(|window| matches!(window.is_visible(), Ok(false))) {
        return Err("wingsuit_preview_unavailable".into());
    }
    let seat = host.wingsuit.seat();
    let (scope, source, target_label, target) = if let Some(shown) = host.wingsuit.picked_app()? {
        let label = crate::paste::app_label(&shown.app_name);
        (shown.scope(), "app".to_string(), label, shown.target(seat))
    } else {
        (
            host.wingsuit.whole_screen(),
            "screen".to_string(),
            "Primary display".to_string(),
            automater_os_control::LocalDesktopTarget::new(
                "mini-preview",
                automater_os_control::NativePlatformDriver::for_seat(seat),
            ),
        )
    };

    let captured = target.refresh_hot_frame(&scope).await.ok().flatten().ok_or("wingsuit_preview_unavailable")?;
    let b64 = automater_std::base64::encode_standard(&captured.jpeg_bytes);
    Ok(WingsuitPreviewFrame {
        data_url: format!("data:image/jpeg;base64,{b64}"),
        width: captured.width,
        height: captured.height,
        source,
        target_label,
    })
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_target(
    app: AppHandle,
    scope: crate::wingsuit::TargetScopeKind,
    private_app: Option<String>,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    let external_target = if scope == crate::wingsuit::TargetScopeKind::PrivateApp {
        host.fresh_external_target().or_else(|| match crate::paste::observe_foreground() {
            crate::paste::ForegroundObservation::External(target) => Some(target),
            _ => None,
        })
    } else {
        None
    };
    host.wingsuit.set_target(scope, private_app, external_target)?;
    Ok(emit_state(&app, &host))
}

/// "Change": in Background, Control works in the next window that the person uses.
#[tauri::command(async)]
pub fn mini_wingsuit_choose_app(app: AppHandle, on: bool) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.choose_app(on);
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_account(
    window: tauri::WebviewWindow, app: AppHandle, action: String, input: String,
) -> Result<MiniState, String> {
    #[cfg(not(feature = "hosted-optin"))]
    {
        let _ = (window, app, action, input);
        Err("mini_hosted_unavailable".into())
    }
    #[cfg(feature = "hosted-optin")]
    {
        if !matches!(window.label(), "settings" | "main") {
            return Err("mini_hosted_unavailable".into());
        }
        let host = app.state::<MiniHost>();
        if host.wingsuit_live.is_running() && action != "refresh" {
            return Err("wingsuit_busy".into());
        }
        let result = host.wingsuit.hosted.action(&action, input.trim());
        let state = emit_state(&app, &host);
        result.map_err(str::to_owned)?;
        Ok(state)
    }
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_provider(app: AppHandle, spec: String) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.set_provider(spec)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_live_voice_mode(
    app: AppHandle,
    mode: crate::wingsuit::LiveVoiceMode,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.set_live_voice_mode(mode)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_accept_disclosure(app: AppHandle) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.accept_disclosure()?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_set_api_key(
    app: AppHandle,
    vendor: String,
    api_key: String,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.set_wingsuit_api_key(&vendor, &api_key)?;
    Ok(emit_state(&app, &host))
}

fn start_hands_free_live(app: &AppHandle, notice: Option<String>) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    host.cancel_wingsuit_voice();
    host.wingsuit.set_live_state(
        Some(automater_wingsuit_core::LiveProvider::LocalLoop),
        automater_wingsuit_core::LivePhase::Listening,
        None,
    );
    host.wingsuit.set_live_notice(notice);
    emit_state(app, &host);

    let listen_app = app.clone();
    let cancel_app = app.clone();
    let is_listen_app = app.clone();
    let is_speak_app = app.clone();
    let run_app = app.clone();
    let phase_app = app.clone();

    host.wingsuit_live
        .start_hands_free(crate::wingsuit_live::HandsFreeConfig {
            start_listen: std::sync::Arc::new(move |on_final| {
                let h = listen_app.state::<MiniHost>();
                let notify_app = listen_app.clone();
                h.start_wingsuit_voice(
                    true,
                    std::sync::Arc::new(move || {
                        let hh = notify_app.state::<MiniHost>();
                        emit_state(&notify_app, &hh);
                    }),
                    on_final,
                )
            }),
            cancel_listen: std::sync::Arc::new(move || {
                cancel_app.state::<MiniHost>().cancel_wingsuit_voice();
            }),
            is_listening: std::sync::Arc::new(move || {
                is_listen_app.state::<MiniHost>().wingsuit_voice.is_busy()
            }),
            is_speaking: std::sync::Arc::new(move || {
                is_speak_app.state::<MiniHost>().speech.is_speaking()
            }),
            run_utterance: std::sync::Arc::new(move |utterance| {
                let h = run_app.state::<MiniHost>();
                h.play_wingsuit_ack();
                let active_app = h.active_app_process();
                let jev_enabled = h.current_settings().jev_enabled;
                if h.wingsuit.disclosure_accepted()
                    && matches!(
                        crate::wingsuit::match_local_fast_path(&utterance, active_app.as_deref(), &[]),
                        Some(crate::wingsuit::LocalFastAction::PanicStop)
                    )
                {
                    perform_wingsuit_panic_stop(&run_app);
                }
                let prog_app = run_app.clone();
                let step_app = run_app.clone();
                let spoke_mid = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let spoke_step = std::sync::Arc::clone(&spoke_mid);
                match h.wingsuit.run_utterance_with_context(
                    &utterance,
                    active_app.as_deref(),
                    jev_enabled,
                    false,
                    || {
                        let hh = prog_app.state::<MiniHost>();
                        emit_state(&prog_app, &hh);
                    },
                    move |step, mode| {
                        if let Some(payload) =
                            crate::wingsuit_overlay::payload_from_step(&step_app, step, mode)
                        {
                            crate::wingsuit_overlay::show_payload(&step_app, &payload);
                        }
                        let mid_text = match &step.command {
                            automater_wingsuit_core::Command::Say { text }
                                if !text.trim().is_empty() =>
                            {
                                Some(text.as_str())
                            }
                            automater_wingsuit_core::Command::Draw(
                                automater_wingsuit_core::DrawCommand::Answer { markdown },
                            ) if !markdown.trim().is_empty() => Some(markdown.as_str()),
                            _ => None,
                        };
                        if let Some(txt) = mid_text {
                            if !spoke_step.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                step_app.state::<MiniHost>().speak_wingsuit_reply(txt);
                            }
                        }
                    },
                ) {
                    Ok((item, report)) => {
                        let overlay_payload =
                            crate::wingsuit_overlay::payload_from_report(&run_app, &report);
                        crate::wingsuit_overlay::show_payload(&run_app, &overlay_payload);
                        if item.awaiting_confirm.is_some() {
                            h.play_alert_cue(crate::speech::AlertCue::NeedsYou);
                        } else if item.completed && !spoke_mid.load(std::sync::atomic::Ordering::SeqCst) {
                            h.play_alert_cue(crate::speech::AlertCue::TaskDone);
                        }
                        if !spoke_mid.load(std::sync::atomic::Ordering::SeqCst) {
                            if let Some(answer) = item.answer.as_deref() {
                                h.speak_wingsuit_reply(answer);
                            }
                        }
                        emit_state(&run_app, &h);
                        Ok(item.answer)
                    }
                    Err(err) => {
                        h.play_alert_cue(crate::speech::AlertCue::Error);
                        emit_state(&run_app, &h);
                        Err(err)
                    }
                }
            }),
            on_phase: std::sync::Arc::new(move |phase, err| {
                let h = phase_app.state::<MiniHost>();
                h.wingsuit.set_live_state(
                    Some(automater_wingsuit_core::LiveProvider::LocalLoop),
                    phase,
                    err,
                );
                if phase == automater_wingsuit_core::LivePhase::Off {
                    crate::wingsuit_overlay::clear_overlay(&phase_app);
                } else {
                    let tone = if phase == automater_wingsuit_core::LivePhase::Acting {
                        "drive"
                    } else {
                        "guide"
                    };
                    crate::wingsuit_overlay::show_live_caption(
                        &phase_app,
                        tone,
                        "Live · Hands-Free",
                        Some(match phase {
                            automater_wingsuit_core::LivePhase::Listening => {
                                "Listening hands-free — speak anytime (Esc ×2 stop)".into()
                            }
                            automater_wingsuit_core::LivePhase::Speaking => "Speaking…".into(),
                            automater_wingsuit_core::LivePhase::Acting => {
                                "Looking at your screen…".into()
                            }
                            _ => "Hands-Free Live active".into(),
                        }),
                    );
                }
                emit_state(&phase_app, &h);
            }),
        })
}

#[tauri::command(async)]
pub fn mini_wingsuit_toggle_live(app: AppHandle, direct: Option<bool>) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    if host.wingsuit_live.is_running() {
        perform_wingsuit_panic_stop(&app);
        return Ok(emit_state(&app, &host));
    }

    let (live_mode, capture_scope) = host.wingsuit.resolve_live_mode()?;
    let snap_before_live = host.wingsuit.snapshot();
    // Explicit HandsFree selection is never overridden to cloud Direct Voice.
    let live_mode = if snap_before_live.live_voice_mode == crate::wingsuit::LiveVoiceMode::HandsFree {
        crate::wingsuit::EffectiveLiveMode::HandsFreeLoop
    } else if direct == Some(true) {
        #[cfg(not(feature = "hosted-optin"))]
        return Err("mini_hosted_unavailable".into());
        #[cfg(feature = "hosted-optin")]
        {
            if snap_before_live.provider_spec != "automater:fast" {
                return Err("mini_hosted_unavailable".into());
            }
            let bearer = host.wingsuit.hosted.audio_bearer().map_err(str::to_owned)?;
            crate::wingsuit::EffectiveLiveMode::CloudRealtime {
                provider: automater_wingsuit_core::LiveProvider::AutomaterAudio,
                api_key: bearer, model: String::new(), from_saved_key: true,
            }
        }
    } else if direct.is_none() {
        #[cfg(feature = "hosted-optin")]
        {
            if snap_before_live.provider_spec == "automater:fast"
                && snap_before_live.live_voice_mode == crate::wingsuit::LiveVoiceMode::Auto
            {
                if let Ok(bearer) = host.wingsuit.hosted.audio_bearer() {
                    crate::wingsuit::EffectiveLiveMode::CloudRealtime {
                        provider: automater_wingsuit_core::LiveProvider::AutomaterAudio,
                        api_key: bearer,
                        model: String::new(),
                        from_saved_key: true,
                    }
                } else {
                    live_mode
                }
            } else {
                live_mode
            }
        }
        #[cfg(not(feature = "hosted-optin"))]
        {
            live_mode
        }
    } else {
        live_mode
    };
    let (provider, api_key, model, from_saved_key) = match live_mode {
        crate::wingsuit::EffectiveLiveMode::HandsFreeLoop => {
            start_hands_free_live(&app, None)?;
            return Ok(emit_state(&app, &host));
        }
        crate::wingsuit::EffectiveLiveMode::CloudRealtime {
            provider,
            api_key,
            model,
            from_saved_key,
        } => (provider, api_key, model, from_saved_key),
    };

    host.cancel_wingsuit_voice();
    host.wingsuit.set_live_state(
        Some(provider),
        automater_wingsuit_core::LivePhase::Connecting,
        None,
    );
    emit_state(&app, &host);

    let phase_app = app.clone();
    let tr_app = app.clone();
    let tool_app = app.clone();
    let find_app = app.clone();
    let delegate_app = app.clone();
    let scale_app = app.clone();
    let view_app = app.clone();
    let provider_tag = match provider {
        automater_wingsuit_core::LiveProvider::GeminiLive => "Live · Gemini 1",
        automater_wingsuit_core::LiveProvider::GeminiDuplex => "Live · Gemini Duplex",
        automater_wingsuit_core::LiveProvider::OpenAiRealtime => "Live · GPT 2.1",
        #[cfg(feature = "hosted-optin")]
        automater_wingsuit_core::LiveProvider::AutomaterAudio => "Automater · Direct voice",
        automater_wingsuit_core::LiveProvider::LocalLoop => "Live · Hands-Free",
    };

    let res = host.wingsuit_live.start(crate::wingsuit_live::LiveBridgeConfig {
        #[cfg(feature = "hosted-optin")]
        hosted: (provider == automater_wingsuit_core::LiveProvider::AutomaterAudio)
            .then(|| std::sync::Arc::clone(&host.wingsuit.hosted)),
        provider,
        api_key,
        model,
        capture_scope,
        view: std::sync::Arc::new(move || view_app.state::<MiniHost>().wingsuit.view()),
        local_only: false,
        seat: host.wingsuit.seat(),
        audio: std::sync::Arc::clone(&host.audio),
        mic_device_id: host.current_settings().mic_device_id,
        on_phase: std::sync::Arc::new(move |phase, err| {
            // If an environment API key (not explicitly pasted by user) is over quota,
            // fall back into Hands-Free Continuous Live ONLY when the host policy still allows it.
            if phase == automater_wingsuit_core::LivePhase::Off
                && !from_saved_key
                && err
                    .as_deref()
                    .is_some_and(|e| e.starts_with("wingsuit_live_quota"))
            {
                let fallback_app = phase_app.clone();
                std::thread::spawn(move || {
                    let h = fallback_app.state::<MiniHost>();
                    let snap = h.wingsuit.snapshot();
                    if snap.disclosure_accepted && !snap.local_only {
                        let _ = start_hands_free_live(
                            &fallback_app,
                            Some("wingsuit_live_quota_fallback".into()),
                        );
                    }
                });
                return;
            }
            let h = phase_app.state::<MiniHost>();
            #[cfg(feature = "hosted-optin")]
            if provider == automater_wingsuit_core::LiveProvider::AutomaterAudio && phase == automater_wingsuit_core::LivePhase::Off {
                h.wingsuit.hosted.audio_finished();
            }
            h.wingsuit.set_live_state(Some(provider), phase, err);
            if phase == automater_wingsuit_core::LivePhase::Off {
                crate::wingsuit_overlay::clear_overlay(&phase_app);
            } else {
                let tone = if phase == automater_wingsuit_core::LivePhase::Acting {
                    "drive"
                } else {
                    "guide"
                };
                crate::wingsuit_overlay::show_live_caption(
                    &phase_app,
                    tone,
                    provider_tag,
                    Some(match phase {
                        automater_wingsuit_core::LivePhase::Connecting => {
                            "Connecting live voice…".into()
                        }
                        automater_wingsuit_core::LivePhase::Listening => {
                            "Listening live — speak anytime (Esc ×2 stop)".into()
                        }
                        automater_wingsuit_core::LivePhase::Speaking => {
                            "Speaking… interrupt anytime".into()
                        }
                        automater_wingsuit_core::LivePhase::Acting => "Acting on screen…".into(),
                        _ => "Live mode active".into(),
                    }),
                );
            }
            emit_state(&phase_app, &h);
        }),
        on_transcript: std::sync::Arc::new(move |text, from_user| {
            let h = tr_app.state::<MiniHost>();
            h.wingsuit.record_live_transcript(text.clone(), from_user);
            if !from_user {
                crate::wingsuit_overlay::show_live_caption(&tr_app, "guide", provider_tag, Some(text));
            }
            emit_state(&tr_app, &h);
        }),
        on_tool_command: std::sync::Arc::new(move |command| {
            let h = tool_app.state::<MiniHost>();
            let mode = h.wingsuit.current_mode();
            let (ok, msg, step) = h.wingsuit.execute_live_command(&command);
            if let Some(st) = step {
                if let Some(payload) = crate::wingsuit_overlay::payload_from_step(&tool_app, &st, mode) {
                    crate::wingsuit_overlay::show_payload(&tool_app, &payload);
                }
            }
            emit_state(&tool_app, &h);
            (ok, msg)
        }),
        on_find_target: std::sync::Arc::new(move |query| {
            let h = find_app.state::<MiniHost>();
            h.wingsuit.find_live_target(&query)
        }),
        on_delegate_task: std::sync::Arc::new(move |task, send_followup| {
            let bg_app = delegate_app.clone();
            let planner_label = {
                let h = delegate_app.state::<MiniHost>();
                h.wingsuit.snapshot().provider_label
            };
            let task_for_bg = task.clone();
            let _ = std::thread::Builder::new()
                .name("mini-wingsuit-live-delegate".into())
                .spawn(move || {
                    let h = bg_app.state::<MiniHost>();
                    let active_app = h.active_app_process();
                    let jev_enabled = h.current_settings().jev_enabled;
                    let prog_app = bg_app.clone();
                    let step_app = bg_app.clone();
                    let outcome = h.wingsuit.run_utterance_with_context(
                        &task_for_bg,
                        active_app.as_deref(),
                        jev_enabled,
                        false,
                        || {
                            let hh = prog_app.state::<MiniHost>();
                            emit_state(&prog_app, &hh);
                        },
                        move |step, mode| {
                            if let Some(payload) =
                                crate::wingsuit_overlay::payload_from_step(&step_app, step, mode)
                            {
                                crate::wingsuit_overlay::show_payload(&step_app, &payload);
                            }
                        },
                    );
                    match outcome {
                        Ok((item, report)) => {
                            let overlay_payload =
                                crate::wingsuit_overlay::payload_from_report(&bg_app, &report);
                            crate::wingsuit_overlay::show_payload(&bg_app, &overlay_payload);
                            emit_state(&bg_app, &h);
                            let summary = item
                                .awaiting_confirm
                                .map(|c| format!("Delegated task paused for confirmation: {c}"))
                                .or(item.answer)
                                .unwrap_or_else(|| format!("Completed delegated task: {task_for_bg}"));
                            send_followup(format!("[Delegated task update] {summary}"));
                        }
                        Err(err) => {
                            emit_state(&bg_app, &h);
                            send_followup(format!("[Delegated task failed: {err}]"));
                        }
                    }
                });
            (
                true,
                format!("Started background task on {planner_label}: {task}"),
            )
        }),
        on_frame_scale: std::sync::Arc::new(move |width, height, scale| {
            scale_app
                .state::<MiniHost>()
                .wingsuit
                .set_live_frame_scale(width, height, scale);
        }),
    });

    if let Err(err) = res {
        host.wingsuit.set_live_state(
            None,
            automater_wingsuit_core::LivePhase::Off,
            Some(err.clone()),
        );
        emit_state(&app, &host);
        return Err(err);
    }

    Ok(emit_state(&app, &host))
}

#[tauri::command]
pub async fn mini_wingsuit_undo(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let _ = host.wingsuit.undo_last()?;
        Ok(emit_state(&app, &host))
    })
    .await
    .map_err(|_| "wingsuit_undo_failed".to_string())?
}

/// Atomically stops all active Wingsuit subsystems in strict order:
/// Live loop FIRST (so hands-free listening can never restart), then voice
/// capture, planner cancellation, queued speech, and overlay HUD.
pub fn perform_wingsuit_panic_stop(app: &AppHandle) {
    let host = app.state::<MiniHost>();
    host.wingsuit_live.stop();
    host.cancel_wingsuit_voice();
    host.wingsuit.panic_stop();
    host.speech.clear();
    crate::wingsuit_overlay::clear_overlay(app);
}

/// Routes a physical Escape press through Wingsuit's `1× Esc` clear / `2× Esc`
/// panic kill-switch ONLY while Wingsuit is active (zero impact when idle).
pub fn handle_wingsuit_escape(
    app: &AppHandle,
    injected: bool,
) -> Option<automater_hotkey::EscapeAction> {
    let host = app.state::<MiniHost>();
    if !host.wingsuit_is_active() {
        return None;
    }
    let action = host.wingsuit.on_escape(injected);
    match action {
        Some(automater_hotkey::EscapeAction::ClearDrawings) => {
            crate::wingsuit_overlay::clear_overlay(app);
            emit_state(app, &host);
        }
        Some(automater_hotkey::EscapeAction::PanicKillAll) => {
            perform_wingsuit_panic_stop(app);
            emit_state(app, &host);
        }
        None => {}
    }
    action
}

#[tauri::command(async)]
pub fn mini_wingsuit_stop(app: AppHandle) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    perform_wingsuit_panic_stop(&app);
    Ok(emit_state(&app, &host))
}

#[tauri::command]
pub async fn mini_wingsuit_confirm(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        match host.wingsuit.confirm_pending() {
            Ok(confirmed) => {
                if confirmed {
                    host.play_alert_cue(crate::speech::AlertCue::TaskDone);
                }
                crate::wingsuit_overlay::clear_overlay(&app);
                Ok(emit_state(&app, &host))
            }
            Err(err) => {
                host.play_alert_cue(crate::speech::AlertCue::Error);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| "wingsuit_confirm_failed".to_string())?
}

#[tauri::command(async)]
pub fn mini_wingsuit_reject(app: AppHandle) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    let _ = host.wingsuit.reject_pending();
    crate::wingsuit_overlay::clear_overlay(&app);
    Ok(emit_state(&app, &host))
}

/// Linux: lets browsers show Control their buttons. The person's own click, never a step.
#[tauri::command]
pub async fn mini_wingsuit_turn_on_accessibility(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        host.wingsuit.turn_on_accessibility()?;
        Ok(emit_state(&app, &host))
    })
    .await
    .map_err(|_| "wingsuit_accessibility_failed".to_string())?
}

#[tauri::command]
pub async fn mini_wingsuit_refresh_watchtower(app: AppHandle) -> Result<MiniState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let host = app.state::<MiniHost>();
        let _ = host.poll_watchtower(true);
        let _ = host.wingsuit.refresh_providers();
        Ok(emit_state(&app, &host))
    })
    .await
    .map_err(|_| "wingsuit_watchtower_failed".to_string())?
}

#[tauri::command(async)]
pub fn mini_wingsuit_preview_overlay(app: AppHandle) -> Result<(), String> {
    crate::wingsuit_overlay::show_demo_preview(&app)
}

#[tauri::command]
pub fn mini_wingsuit_overlay_ready(
    state: State<'_, crate::wingsuit_overlay::OverlayState>,
) -> Option<crate::wingsuit_overlay::OverlayPayload> {
    state.current()
}

#[tauri::command(async)]
pub fn mini_wingsuit_overlay_hide(app: AppHandle) -> Result<(), String> {
    crate::wingsuit_overlay::clear_overlay(&app);
    Ok(())
}

#[tauri::command(async)]
pub fn mini_wingsuit_add_note(
    app: AppHandle,
    app_name: String,
    text: String,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.add_app_note(&app_name, &text)?;
    Ok(emit_state(&app, &host))
}

#[tauri::command(async)]
pub fn mini_wingsuit_take_over(app: AppHandle) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.wingsuit.take_over_seat()?;
    Ok(emit_state(&app, &host))
}

fn build_lite_open_url(tab: Option<&str>, session_id: Option<&str>) -> Result<String, String> {
    let tab = match tab.unwrap_or("home") {
        "home" => "home",
        "usage" => "usage",
        "search" => "search",
        "pro" => "pro",
        "voice" => "voice",
        _ => return Err("invalid_lite_tab".to_string()),
    };
    let mut url = format!("automater-lite://open?tab={tab}");
    if let Some(id) = session_id {
        if !id.is_empty()
            && id.len() <= 512
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
        {
            url.push_str("&session=");
            url.push_str(id);
        }
    }
    Ok(url)
}

pub fn open_lite_window(
    app: &AppHandle,
    tab: Option<&str>,
    session_id: Option<&str>,
) -> Result<(), String> {
    let url = build_lite_open_url(tab, session_id)?;
    let opened = match automater_std::open::that_detached(&url) {
        Ok(()) => true,
        Err(_) => {
            #[cfg(target_os = "linux")]
            {
                let host = app.state::<MiniHost>();
                host.shared
                    .read_dirs
                    .iter()
                    .find_map(|dir| crate::presence::app_wake_lite_executable(dir))
                    .is_some_and(|exe| {
                        std::process::Command::new(exe)
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .is_ok()
                    })
            }
            #[cfg(not(target_os = "linux"))]
            {
                false
            }
        }
    };
    if !opened {
        return Err("lite_open_failed".to_string());
    }
    bar::activity(app, bar::Activity::Compact);
    Ok(())
}

/// Focus or launch Automater Lite onto an allowlisted tab and fold Mini to compact.
#[tauri::command(async)]
pub fn mini_open_lite(
    app: AppHandle,
    tab: Option<String>,
    session_id: Option<String>,
) -> Result<(), String> {
    open_lite_window(&app, tab.as_deref(), session_id.as_deref())
}

/// Focus or launch installed Automater Desktop and fold Mini to compact.
#[tauri::command(async)]
pub fn mini_open_desktop(app: AppHandle) -> Result<(), String> {
    let host = app.state::<MiniHost>();
    let candidate = host
        .shared
        .read_dirs
        .iter()
        .find_map(|dir| crate::presence::app_wake_desktop_executable(dir))
        .or_else(crate::presence::os_desktop_executable);

    let opened = match automater_std::open::that_detached("automater://open") {
        Ok(()) => true,
        Err(_) => {
            if let Some(exe) = candidate {
                #[cfg(target_os = "macos")]
                {
                    std::process::Command::new("open")
                        .arg(exe)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .is_ok()
                }
                #[cfg(not(target_os = "macos"))]
                {
                    std::process::Command::new(exe)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .is_ok()
                }
            } else {
                false
            }
        }
    };
    if !opened {
        return Err("desktop_open_failed".to_string());
    }
    bar::activity(&app, bar::Activity::Compact);
    Ok(())
}

/// Paste a take or Catch Pad snippet into the last active external foreground
/// window; returns a typed [`crate::paste::PasteOutcome`] (`pasted`, `copied`,
/// `blocked`, or `failed`) after verified native delivery or clipboard fallback.
#[tauri::command(async)]
pub fn mini_paste_take(app: AppHandle, text: String) -> Result<crate::paste::PasteOutcome, String> {
    let host = app.state::<MiniHost>();
    let target = host
        .fresh_external_target()
        .or_else(|| match crate::paste::observe_foreground() {
            crate::paste::ForegroundObservation::External(t) => Some(t),
            _ => None,
        });
    Ok(crate::paste::paste_or_copy(target, &text))
}

/// Pure copy-only command: writes `text` to the OS clipboard with zero focus
/// change and zero external paste delivery.
#[tauri::command(async)]
pub fn mini_copy_text(text: String) -> Result<bool, String> {
    if text.trim().is_empty() {
        return Ok(false);
    }
    Ok(crate::paste::copy_to_clipboard(&text))
}

/// Toggles host-owned Dictate -> Pad destination routing (suppresses external
/// paste across hotkey, pill, and pad takes while armed).
#[tauri::command(async)]
pub fn mini_set_pad_capture(app: AppHandle, armed: bool) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.set_pad_capture_armed(armed);
    Ok(emit_state(&app, &host))
}

/// Retroactively reformat the latest take with a local Voice Format Lens.
#[tauri::command(async)]
pub fn mini_reformat_last_take(
    app: AppHandle,
    lens: crate::settings::VoiceLens,
    repaste: Option<bool>,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.reformat_last_take(lens, repaste.unwrap_or(false))?;
    Ok(emit_state(&app, &host))
}

/// Revert the latest spoken snippet expansion back to its raw spoken text.
#[tauri::command(async)]
pub fn mini_undo_snippet(app: AppHandle, repaste: Option<bool>) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.undo_last_snippet(repaste.unwrap_or(false))?;
    Ok(emit_state(&app, &host))
}

/// Save or clear an explicit per-application Voice Format Lens override.
#[tauri::command(async)]
pub fn mini_set_app_voice_profile(
    app: AppHandle,
    process: String,
    lens: Option<crate::settings::VoiceLens>,
) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.set_app_voice_profile(&process, lens)?;
    Ok(emit_state(&app, &host))
}

/// Toggle ephemeral Private Dictation Mode (Incognito) — never persisted to disk.
#[tauri::command(async)]
pub fn mini_set_private_mode(app: AppHandle, enabled: bool) -> Result<MiniState, String> {
    let host = app.state::<MiniHost>();
    host.set_private_mode(enabled);
    Ok(emit_state(&app, &host))
}

/// Send a direct 1-line triage reply/approval to a specific Watchtower AI session.
/// `ask_id` is the waiting question the person had in front of them.
#[tauri::command(async)]
pub fn mini_wingsuit_triage_reply(
    app: AppHandle,
    session_id: String,
    reply: String,
    ask_id: Option<String>,
) -> Result<crate::wingsuit::WingsuitTaskItem, String> {
    let host = app.state::<MiniHost>();
    let res = match host.wingsuit.answer_ask(&session_id, ask_id.as_deref(), &reply) {
        Some(item) => Ok(item),
        None => host.wingsuit.triage_reply(&session_id, &reply, host.current_settings().jev_enabled),
    };
    match &res {
        Ok(item) if item.completed => host.play_alert_cue(crate::speech::AlertCue::TaskDone),
        Ok(_) => host.play_alert_cue(crate::speech::AlertCue::NeedsYou),
        Err(_) => host.play_alert_cue(crate::speech::AlertCue::Error),
    }
    emit_state(&app, &host);
    res
}

/// Deliver structured Q&A answers (Claude AskUserQuestion, Codex request_user_input,
/// Gemini ask_user) to the hook that waits with them, else to the live desktop window
/// via safety-fenced native UIA, falling back honestly to focusing the window if the
/// dialog isn't currently open.
#[tauri::command(async)]
pub fn mini_wingsuit_answer_questions(
    app: AppHandle,
    session_id: String,
    answers: crate::ipc_json::IpcJson<Vec<crate::qa_deliver::QaQuestionAnswer>>,
    ask_id: Option<String>,
) -> Result<crate::ipc_json::IpcJson<crate::qa_deliver::QaAnswerDeliveryResult>, String> {
    let host = app.state::<MiniHost>();
    let res = match host.wingsuit.answer_ask_questions(&session_id, ask_id.as_deref(), &answers) {
        Some(res) => res,
        None => host.wingsuit.answer_questions(&session_id, &answers)?,
    };
    if res.delivered {
        host.play_alert_cue(crate::speech::AlertCue::TaskDone);
    }
    emit_state(&app, &host);
    Ok(crate::ipc_json::IpcJson(res))
}

/// Test the saved TypeSafe Jev (or OpenRouter `sk-or-`) BYOK key against `/v1/systemone`.
#[tauri::command(async)]
pub fn mini_jev_test(app: AppHandle) -> Result<crate::jev::JevTestResult, String> {
    let host = app.state::<MiniHost>();
    let res = host.wingsuit.test_jev();
    emit_state(&app, &host);
    Ok(res)
}

/// Opens, focuses, switches tab on, or toggles closed the standalone floating
/// Settings pop-up window (`520 × 440 px`) without stretching the main bar.
#[tauri::command(async)]
pub fn mini_settings_open(
    app: AppHandle,
    tab: Option<String>,
    toggle: Option<bool>,
) -> Result<bool, String> {
    crate::settings_window::open(&app, tab.as_deref(), toggle.unwrap_or(false))
}

/// Closes (hides) the standalone floating Settings pop-up window.
#[tauri::command(async)]
pub fn mini_settings_close(app: AppHandle) -> Result<(), String> {
    crate::settings_window::close(&app);
    Ok(())
}

/// Clears Mini's remembered desktop position and re-centers the floating bar.
#[tauri::command(async)]
pub fn mini_reset_window_position(app: AppHandle) -> Result<MiniState, String> {
    bar::reset_position(&app)?;
    let host = app.state::<MiniHost>();
    Ok(host.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{activity::{ActivityStore, HISTORY_KEEP}, paths::tests::Scratch};
    use automater_dictation::history;
    use std::fs;
    use automater_dictation::owner_lock::SharedPaths;

    /// Commands run on Tokio workers. `block_on` panics there, and a panic closes the
    /// released app: await in an `async fn` command instead.
    #[test]
    fn commands_never_block_on_the_async_runtime() {
        let commands = include_str!("commands.rs").split("mod tests {").next().unwrap();
        assert!(!commands.contains("async_runtime::block_on("));
    }

    #[test]
    fn mcp_config_launches_mini_directly_without_shell_quoting() {
        for path in [
            r"C:\Program Files\Automater Mini\automater-mini.exe",
            "/Applications/Automater Mini.app/Contents/MacOS/automater-mini",
            "/opt/Mini \"test\".AppImage",
        ] {
            let config = mcp_config_for(std::path::Path::new(path)).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
            assert_eq!(parsed, serde_json::json!({
                "mcpServers": {"automater-recall": {"command":path, "args":["mcp"]}}
            }));
        }
    }

    #[test]
    fn history_reads_takes_newest_first_and_skips_other_lines() {
        let scratch = Scratch::new("history");
        let host = MiniHost::new(
            scratch.0.clone(),
            SharedPaths { write_dir: scratch.0.join("shared"), read_dirs: vec![] },
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        for n in 0..3 {
            history::append_entry(
                &scratch.0,
                &automater_json::json!({
                    "id": format!("take-{n}"),
                    "text": format!("take {n}"),
                    "at": "2026-11-11T10:00:00Z",
                    "engine": "local",
                    "model": "parakeet-tdt-0.6b-v3",
                    "inserted": true
                }),
            )
            .expect("append");
        }
        history::append_entry(&scratch.0, &automater_json::json!({ "unrelated": 1 })).expect("append");
        let takes = recent_takes(&host, 200);
        assert_eq!(
            takes.iter().map(|take| take.id.as_str()).collect::<Vec<_>>(),
            ["take-2", "take-1", "take-0"]
        );
        assert_eq!(recent_takes(&host, 2).len(), 1, "the limit counts raw lines");
        assert!(takes.iter().all(|take| take.duration_ms.is_none()));

        history::wipe_history(&host.app_data_dir).expect("purge");
        assert!(recent_takes(&host, 200).is_empty());
    }

    #[test]
    fn history_keeps_the_last_200_takes() {
        let scratch = Scratch::new("history-trim");
        let take = |n: usize| Take {
            id: format!("take-{n}"),
            text: format!("take {n}"),
            at: "2026-11-11T10:00:00Z".to_string(),
            ts: None,
            engine: "local".to_string(),
            model: "parakeet-tdt-0.6b-v3".to_string(),
            inserted: false,
            duration_ms: None,
            kept: None,
            raw_text: None,
            dictionary_text: None,
            snippet_triggered: None,
            snippet_warning: None,
            lens: None,
            routed_to_pad: None,
        };
        let rotated = history::history_path(&scratch.0).with_extension("jsonl.1");
        fs::create_dir_all(&scratch.0).expect("dir");
        fs::write(&rotated, "{\"id\":\"older\"}\n").expect("rotated slot");
        let store = ActivityStore::new(scratch.0.clone());
        for n in 0..205 {
            store.append_take(0, &take(n)).expect("append");
        }
        let raw = fs::read_to_string(history::history_path(&scratch.0)).expect("history");
        assert_eq!(raw.lines().count(), HISTORY_KEEP);
        assert!(!rotated.exists(), "the rotated slot holds takes older than the last 200");
        let host = MiniHost::new(
            scratch.0.clone(),
            SharedPaths { write_dir: scratch.0.join("shared"), read_dirs: vec![] },
            scratch.0.join("models"),
            "0.1.0".to_string(),
        );
        let takes = recent_takes(&host, 200);
        assert_eq!(takes.len(), 200);
        assert_eq!(takes[0].id, "take-204");
        assert_eq!(takes[199].id, "take-5");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(history::history_path(&scratch.0)).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn lite_open_url_enforces_tab_allowlist_and_safe_session_ids() {
        assert_eq!(build_lite_open_url(None, None).unwrap(), "automater-lite://open?tab=home");
        for tab in ["home", "usage", "search", "pro", "voice"] {
            assert_eq!(
                build_lite_open_url(Some(tab), None).unwrap(),
                format!("automater-lite://open?tab={tab}")
            );
        }
        assert_eq!(build_lite_open_url(Some("admin"), None), Err("invalid_lite_tab".into()));
        assert_eq!(
            build_lite_open_url(Some("search"), Some("claude-code:sess_1.2")).unwrap(),
            "automater-lite://open?tab=search&session=claude-code:sess_1.2"
        );
        // Unsafe characters or overlong session ids are stripped rather than injected.
        assert_eq!(
            build_lite_open_url(Some("search"), Some("bad&tab=evil")).unwrap(),
            "automater-lite://open?tab=search"
        );
        let too_long = "a".repeat(513);
        assert_eq!(
            build_lite_open_url(Some("home"), Some(&too_long)).unwrap(),
            "automater-lite://open?tab=home"
        );
    }

    #[test]
    fn mini_confirmation_is_a_voluntary_untagged_browser_link() {
        let parsed: Destination = serde_json::from_str(r#""mini-confirm""#).unwrap();
        assert_eq!(
            destination_url(&parsed, None),
            "https://automater.ai/downloads/?app=mini#confirm-mini"
        );
    }

    #[test]
    fn menu_destinations_keep_their_targets_and_identify_mini() {
        let cases = [
            ("website", Destination::Website, "https://automater.ai/"),
            ("account", Destination::Account, "https://account.automater.ai/"),
            ("downloads", Destination::Downloads, "https://automater.ai/downloads/"),
            ("desktop", Destination::Desktop, "https://automater.ai/downloads/?app=desktop"),
            ("lite", Destination::Lite, "https://automater.ai/downloads/"),
            ("mobile", Destination::Mobile, "https://automater.ai/downloads/?app=mobile"),
            ("mini-info", Destination::MiniInfo, "https://automater.ai/mini/"),
            ("lite-info", Destination::LiteInfo, "https://automater.ai/lite/"),
            ("desktop-info", Destination::DesktopInfo, "https://automater.ai/desktop/"),
            ("mobile-info", Destination::MobileInfo, "https://automater.ai/mobile/"),
        ];
        for (raw, expected, url) in cases {
            let parsed: Destination = serde_json::from_str(&format!("\"{raw}\"")).expect(raw);
            assert_eq!(parsed, expected);
            let separator = if url.contains('?') { '&' } else { '?' };
            let menu = if matches!(raw, "website" | "account") { "quick-menu" } else { "settings" };
            assert_eq!(
                destination_url(&parsed, None),
                format!("{url}{separator}ref=app.mini&src=app-mini-{menu}&utm_source=automater-mini&utm_medium=referral&utm_content={menu}")
            );
        }
        assert!(destination_url(&Destination::Lite, Some(DestinationMenu::Usage)).ends_with("utm_content=usage"));
        assert!(destination_url(&Destination::Lite, Some(DestinationMenu::UsagePopover)).ends_with("utm_content=usage-popover"));
        assert!(destination_url(&Destination::Mobile, Some(DestinationMenu::MoreApps)).ends_with("utm_content=more-apps"));
        assert!(destination_url(&Destination::Lite, Some(DestinationMenu::Preview)).ends_with("utm_content=preview"));
    }
}
