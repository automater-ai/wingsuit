// SPDX-License-Identifier: MPL-2.0
//! The IPC surface (`src/contracts/ipc.ts`). Every command returns
//! `Result<T, String>`; after anything changes the host emits
//! [`STATE_EVENT`] with a full `MiniState`.

use crate::{
    activity::RecentActivity,
    bar,
    chats::{SearchScope, UnifiedSearchResult},
    dictation::Notify,
    settings::SettingsPatch,
    state::{MiniHost, MiniState, Take},
};
use automater_local_index::{GetResult, SearchResult};
use std::{
    path::PathBuf,
    sync::{atomic::{AtomicBool, Ordering}, Arc},
    thread,
};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

pub const STATE_EVENT: &str = "mini://state";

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
#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    Desktop,
    Lite,
    Mobile,
    Website,
    Account,
    Downloads,
}

#[tauri::command(async)]
pub fn mini_open_destination(destination: Destination) -> Result<(), String> {
    let url = match destination {
        Destination::Desktop => "https://automater.ai/downloads/?app=desktop",
        Destination::Lite => "https://automater.ai/downloads/",
        Destination::Mobile => "https://automater.ai/downloads/?app=phone",
        Destination::Website => "https://automater.ai/",
        Destination::Downloads => "https://automater.ai/downloads",
        Destination::Account => "https://account.automater.ai/",
    };
    open::that_detached(url).map_err(|_| "browser_unavailable".to_string())
}

pub fn emit_state(app: &AppHandle, host: &MiniHost) -> MiniState {
    let state = host.snapshot();
    let _ = app.emit(STATE_EVENT, &state);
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
    host.set_settings(patch)?;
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
    let result = host.activity.clear_takes();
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
    let result = host.activity.clear();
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

/// The strip or drawer height in CSS pixels, measured by the webview.
#[tauri::command(async)]
pub fn mini_bar_size(app: AppHandle, height: f64, drawer: Option<bool>) -> Result<(), String> {
    bar::resize(&app, height, drawer.unwrap_or(false));
    Ok(())
}

/// Starts a take from the window. Async so the main thread never waits for
/// the microphone to open; refusals answer `models_missing`,
/// `owner_foreign`, `mic_unavailable` or `mic_denied`.
#[tauri::command]
pub async fn mini_dictation_start(app: AppHandle) -> Result<(), String> {
    let notify = bar::track_take(&app, None, notifier(app.clone()), false);
    tauri::async_runtime::spawn_blocking(move || app.state::<MiniHost>().start_take(notify))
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

/// The system folder picker, over Mini's window; `folder_not_chosen` when
/// the user closes it. Blocks, so only async commands call it.
fn pick_folder(app: &AppHandle, window: &WebviewWindow) -> Result<PathBuf, String> {
    app.dialog()
        .file()
        .set_parent(window)
        .blocking_pick_folder()
        .and_then(|picked| picked.into_path().ok())
        .ok_or_else(|| "folder_not_chosen".to_string())
}

/// Add a project folder: the picker, then Mini's three Claude Code hooks in
/// that project's `.claude/settings.local.json` (`hooks_not_installed`).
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
) -> Result<SearchResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<MiniHost>()
            .chats
            .list_sessions(query, provider, project, limit, cursor)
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
) -> Result<GetResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<MiniHost>()
            .chats
            .get_session(session_id, level, around, cursor, max_tokens)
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
        open::that_detached(&folder).map_err(|_| "chat_folder_unavailable".to_string())
    })
    .await
    .map_err(|_| "chat_folder_unavailable".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{activity::{ActivityStore, HISTORY_KEEP}, paths::tests::Scratch};
    use automater_dictation::history;
    use std::fs;
    use automater_dictation::owner_lock::SharedPaths;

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
                &serde_json::json!({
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
        history::append_entry(&scratch.0, &serde_json::json!({ "unrelated": 1 })).expect("append");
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
            engine: "local".to_string(),
            model: "parakeet-tdt-0.6b-v3".to_string(),
            inserted: false,
            duration_ms: None,
            kept: None,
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
}
