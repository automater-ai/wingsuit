// SPDX-License-Identifier: MPL-2.0
//! Automater Mini host: one fixed window, a tray icon, settings, the
//! dictation seat and models in the shared dir, dictation from the window or
//! the global hotkey (its own speech worker and microphone) and the dictation
//! history, and agents that talk back through a local speak endpoint.

mod autostart;
mod activity;
mod answers;
mod bar;
mod calibration;
mod capture;
mod chats;
mod commands;
#[cfg(feature = "official")]
mod core_supervisor;
mod corrections;
mod dictation;
mod dictionary;
mod downloads;
mod engine;
mod format_lens;
mod hook;
mod hooks_installer;
mod hotkey;
mod ipc_json;
mod jev;
// Plain code so its tests run on every OS; only Windows listens with it.
#[cfg_attr(not(windows), allow(dead_code))]
mod keys;
mod model_speeds;
mod monitors;
mod own_hand;
mod paste;
mod paths;
mod pill;
mod presence;
mod qa_deliver;
mod settings;
mod settings_window;
mod shared_look;
mod speak;
mod speech;
mod state;
mod tray;
mod usage;
#[cfg(feature = "hosted-optin")]
mod hosted;
mod wingsuit;
mod wingsuit_live;
mod wingsuit_overlay;
mod wingsuit_voice;
#[cfg(feature = "private-updater")]
#[cfg_attr(not(all(windows, feature = "private-updater")), allow(dead_code))]
mod private_update;

use automater_hotkey::{Code, GlobalShortcutManager, Modifiers, Shortcut, ShortcutState};
use std::{sync::mpsc, thread, time::Duration};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

/// `automater-mini hook`: one Claude Code hook document on stdin, spoken
/// through the first Automater app that accepts it. No window, no Tauri.
pub fn run_hook() -> i32 {
    hook::run()
}

/// Headless Recall with a read-only view of Mini's selected usage rings.
pub fn run_mcp() -> i32 {
    fn mcp_snapshot_json() -> automater_json::Value {
        crate::ipc_json::to_automater_value(&usage::mcp_snapshot()).unwrap_or_default()
    }
    let tool = automater_recall_lib::mcp::SnapshotTool {
        name: "automater_usage",
        description: "Read Mini's cached plan usage and reset times for up to six providers selected in Settings. No network requests. Open Mini to refresh stale readings.",
        read: mcp_snapshot_json,
    };
    if let Err(error) = automater_recall_lib::run_mcp_with_snapshot(Some(&tool)) {
        eprintln!("[mini] {error}");
        return 1;
    }
    0
}

/// How often Mini looks at who holds the dictation seat.
const OWNER_POLL: Duration = Duration::from_secs(2);
/// How often Mini samples the foreground app (separate from slow usage/chat polls).
const FOREGROUND_POLL: Duration = Duration::from_secs(1);

/// True when the user is actively recording a new hotkey inside either Mini's
/// main bar or the standalone Settings pop-up window, so global summon chords
/// and the dictation hotkey do not hijack key capture.
fn hotkey_capture_blocks(app: &tauri::AppHandle) -> bool {
    if !app.state::<commands::HotkeyCapture>().active() {
        return false;
    }
    [tray::MAIN_WINDOW, settings_window::SETTINGS_WINDOW]
        .iter()
        .any(|label| {
            app.get_webview_window(label)
                .is_some_and(|window| window.is_focused().unwrap_or(false))
        })
}

/// Pure rising-edge detector for physical Escape polling (shared by the emergency-stop
/// watchers of all systems and unit tests).
#[derive(Default)]
struct EscapeEdgeDetector {
    was_down: bool,
}

impl EscapeEdgeDetector {
    fn reset(&mut self) {
        self.was_down = false;
    }

    fn poll(&mut self, currently_down: bool, pressed_since_last: bool) -> bool {
        let edge = !self.was_down && (currently_down || pressed_since_last);
        self.was_down = currently_down;
        edge
    }
}

static SINGLE_INSTANCE_APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();
static SINGLE_INSTANCE_GUARD: std::sync::Mutex<
    Option<automater_std::single_instance::SingleInstanceGuard>,
> = std::sync::Mutex::new(None);

/// Releases the process-wide single-instance guard early (idempotent).
/// Called on `RunEvent::Exit`, on `run()` exit via RAII, and before an in-place
/// update restarts Mini so the relaunched instance never races the mutex.
pub(crate) fn release_single_instance() {
    let guard = SINGLE_INSTANCE_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    drop(guard);
}

pub fn run() {
    // First, so a second launch hands over before building Tauri or any webview.
    struct SingleInstanceCleanup;
    impl Drop for SingleInstanceCleanup {
        fn drop(&mut self) {
            release_single_instance();
        }
    }
    let single_instance_guard = automater_std::single_instance::ensure_single_instance(
        "ai.automater.mini",
        |_args, _cwd| {
            if let Some(app) = SINGLE_INSTANCE_APP.get() {
                tray::show_window(app);
            }
        },
    );
    *SINGLE_INSTANCE_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = single_instance_guard;
    let _single_instance_cleanup = SingleInstanceCleanup;

    tauri::Builder::default()
        .setup(|app| {
            let _ = SINGLE_INSTANCE_APP.set(app.handle().clone());
            let app_data_dir = app.path().app_data_dir()?;
            let resource_dir = app.path().resource_dir().ok();
            let version = app.package_info().version.to_string();
            let mut host = state::MiniHost::for_app_data_dir(app_data_dir.clone(), resource_dir, version);
            let (keys, key_events) = mpsc::channel();
            let shortcut_manager = GlobalShortcutManager::new();
            app.manage(shortcut_manager.clone());
            let plugin = hotkey::PluginRegistrar {
                manager: shortcut_manager.clone(),
                keys: keys.clone(),
            };
            // Windows listens beside other apps' hotkeys; elsewhere the shortcut manager registers it.
            #[cfg(windows)]
            let registrar = hotkey::NativeRegistrar::new(plugin, keys);
            #[cfg(not(windows))]
            let registrar = plugin;
            host.hotkey = hotkey::Hotkey::new(Box::new(registrar));
            let bar_state = std::sync::Arc::clone(&host.bar);
            app.manage(host);
            app.manage(commands::HotkeyCapture::default());
            app.manage(settings_window::SettingsWindowTracker::default());
            app.manage(wingsuit_overlay::OverlayState::default());
            let start_hidden = std::env::args().any(|arg| arg == autostart::START_HIDDEN);
            let initial_settings = app.state::<state::MiniHost>().current_settings();
            if let Some(window) = app.get_webview_window(tray::MAIN_WINDOW) {
                app.manage(bar::Bar::new(
                    window,
                    bar_state,
                    start_hidden,
                    initial_settings.window_position,
                    initial_settings.bar_width,
                    initial_settings.minimal_mode,
                ));
            }
            let handle = app.handle().clone();
            app.state::<state::MiniHost>().speech.on_caption(std::sync::Arc::new(move |caption, generation| {
                handle.state::<state::MiniHost>().update_agent_speech(&caption, generation);
                bar::agent_caption(&handle, caption, generation);
            }));
            let handle = app.handle().clone();
            app.state::<state::MiniHost>().observe_agent_playback(move |_, _| {
                commands::emit_state(&handle, &handle.state::<state::MiniHost>());
            });
            let handle = app.handle().clone();
            app.state::<state::MiniHost>().observe_wingsuit_voice_route(move |cmd| {
                handle.state::<state::MiniHost>().play_wingsuit_ack();
                let _ = handle.emit("mini://wingsuit-voice-final", cmd);
            });
            tray::install(app.handle())?;
            #[cfg(feature = "official")]
            {
                let bridge = core_supervisor::start(app.handle(), &app_data_dir);
                app.manage(bridge);
            }
            // Dedicated non-fatal global summon chords (`Ctrl+Alt+W/K/N/V`):
            // - Record registration success in `MiniState.shortcut_status`.
            // - Skip when Mini's hotkey recorder is active in a focused window.
            // - Capture the active external foreground window BEFORE summoning Mini.
            let capture_for_summon = |h: &tauri::AppHandle, pre_obs: Option<paste::ForegroundObservation>| {
                let host = h.state::<state::MiniHost>();
                if let Some(obs) = pre_obs {
                    host.record_foreground(obs, std::time::Instant::now());
                } else {
                    host.capture_foreground_now();
                }
            };

            let summon_handle = app.handle().clone();
            let summon_chord = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyW);
            let wingsuit_ok = shortcut_manager
                .on_shortcut(summon_chord, move |_shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if hotkey_capture_blocks(&summon_handle) {
                            return;
                        }
                        let pre_obs = if cfg!(windows) {
                            Some(paste::observe_foreground())
                        } else {
                            None
                        };
                        let h = summon_handle.clone();
                        let _ = thread::Builder::new().name("mini-wingsuit-summon".into()).spawn(move || {
                            capture_for_summon(&h, pre_obs);
                            bar::summon_compact(&h, true);
                            let _ = h.emit("mini://wingsuit-summon", ());
                        });
                    }
                })
                .is_ok();

            let search_handle = app.handle().clone();
            let search_chord = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyK);
            let search_ok = shortcut_manager
                .on_shortcut(search_chord, move |_shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if hotkey_capture_blocks(&search_handle) {
                            return;
                        }
                        let pre_obs = if cfg!(windows) {
                            Some(paste::observe_foreground())
                        } else {
                            None
                        };
                        let h = search_handle.clone();
                        let _ = thread::Builder::new().name("mini-search-summon".into()).spawn(move || {
                            capture_for_summon(&h, pre_obs);
                            bar::summon_compact(&h, true);
                            let _ = h.emit("mini://search-summon", ());
                        });
                    }
                })
                .is_ok();

            let pad_handle = app.handle().clone();
            let pad_chord = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyN);
            let pad_ok = shortcut_manager
                .on_shortcut(pad_chord, move |_shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if hotkey_capture_blocks(&pad_handle) {
                            return;
                        }
                        let pre_obs = if cfg!(windows) {
                            Some(paste::observe_foreground())
                        } else {
                            None
                        };
                        let h = pad_handle.clone();
                        let _ = thread::Builder::new().name("mini-pad-summon".into()).spawn(move || {
                            capture_for_summon(&h, pre_obs);
                            bar::summon_compact(&h, true);
                            let _ = h.emit("mini://ui-action", "open-pad");
                        });
                    }
                })
                .is_ok();

            let clip_handle = app.handle().clone();
            let clip_chord = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyV);
            let clipboard_ok = shortcut_manager
                .on_shortcut(clip_chord, move |_shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        if hotkey_capture_blocks(&clip_handle) {
                            return;
                        }
                        let pre_obs = if cfg!(windows) {
                            Some(paste::observe_foreground())
                        } else {
                            None
                        };
                        let h = clip_handle.clone();
                        let _ = thread::Builder::new().name("mini-clipboard-summon".into()).spawn(move || {
                            capture_for_summon(&h, pre_obs);
                            bar::summon_compact(&h, true);
                            let _ = h.emit("mini://ui-action", "open-clipboard");
                        });
                    }
                })
                .is_ok();

            app.state::<state::MiniHost>()
                .set_shortcut_status(state::ShortcutStatus {
                    wingsuit: wingsuit_ok,
                    search: search_ok,
                    pad: pad_ok,
                    clipboard: clipboard_ok,
                });

            // Windows global emergency-stop watcher: ONLY polls `VK_ESCAPE` while
            // Wingsuit is active (running, voice, or Live), so double-pressing Esc
            // triggers `wingsuit.on_escape()` even when another app has focus,
            // with zero impact on normal Escape when Wingsuit is idle.
            #[cfg(windows)]
            {
                let esc_handle = app.handle().clone();
                let _ = thread::Builder::new().name("mini-wingsuit-escape".into()).spawn(move || {
                    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
                    const VK_ESCAPE: i32 = 0x1B;
                    let mut detector = EscapeEdgeDetector::default();
                    let mut was_active = false;
                    loop {
                        let active = esc_handle.state::<state::MiniHost>().wingsuit_is_active();
                        if !active {
                            was_active = false;
                            detector.reset();
                            thread::sleep(Duration::from_millis(150));
                            continue;
                        }
                        if !was_active {
                            // Clear any stale pressed-since-last bit accumulated while idle.
                            let _ = unsafe { GetAsyncKeyState(VK_ESCAPE) };
                            detector.reset();
                            was_active = true;
                        }
                        let bits = unsafe { GetAsyncKeyState(VK_ESCAPE) } as u16;
                        let down = (bits & 0x8000) != 0;
                        let pressed_since = (bits & 0x0001) != 0;
                        if detector.poll(down, pressed_since) {
                            let _ = commands::handle_wingsuit_escape(&esc_handle, false);
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                });
            }
            // The same on a Mac and on Linux (X11), which tell every app whether a key is
            // down. A press by hand lasts longer than the pause between two looks.
            #[cfg(not(windows))]
            {
                let esc_handle = app.handle().clone();
                let _ = thread::Builder::new().name("mini-wingsuit-escape".into()).spawn(move || {
                    let mut detector = EscapeEdgeDetector::default();
                    loop {
                        if !esc_handle.state::<state::MiniHost>().wingsuit_is_active() {
                            detector.reset();
                            thread::sleep(Duration::from_millis(150));
                            continue;
                        }
                        if detector.poll(automater_os_control::escape_is_down(), false) {
                            let _ = commands::handle_wingsuit_escape(&esc_handle, false);
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                });
            }
            // Hotkey presses start and stop takes here, in order, off the
            // event-loop thread (a start can wait for the microphone). The
            // bar follows a hotkey take, or on Windows the pill when it is on.
            let handle = app.handle().clone();
            thread::Builder::new().name("mini-hotkey".into()).spawn(move || {
                for key in key_events {
                    if key.state == ShortcutState::Pressed
                        && hotkey_capture_blocks(&handle)
                    {
                        continue;
                    }
                    let host = handle.state::<state::MiniHost>();
                    let action = host.current_settings().default_hotkey_action;
                    let notify = if action == settings::DefaultHotkeyAction::Dictate {
                        bar::follow(&handle, key.target, commands::notifier(handle.clone()))
                    } else {
                        commands::notifier(handle.clone())
                    };
                    let final_handle = handle.clone();
                    let on_wingsuit_final: crate::wingsuit_voice::VoiceFinal =
                        std::sync::Arc::new(move |text| {
                            if !text.trim().is_empty() {
                                final_handle.state::<state::MiniHost>().play_wingsuit_ack();
                            }
                            let _ = final_handle.emit("mini://wingsuit-voice-final", text);
                        });
                    match host.handle_hotkey(key, notify, Some(on_wingsuit_final)) {
                        state::HotkeyDispatch::ControlStart => {
                            bar::summon_compact(&handle, false);
                        }
                        state::HotkeyDispatch::Search => {
                            bar::summon_compact(&handle, true);
                            let _ = handle.emit(
                                commands::HOTKEY_ACTION_EVENT,
                                serde_json::json!({ "action": "search" }),
                            );
                        }
                        state::HotkeyDispatch::Dictate
                        | state::HotkeyDispatch::ControlStop
                        | state::HotkeyDispatch::None => {}
                    }
                }
            })?;
            // Listing input devices can take a moment: off the main thread.
            let handle = app.handle().clone();
            thread::spawn(move || {
                let host = handle.state::<state::MiniHost>();
                host.refresh_mics();
                // Zero cold-start phone-home: never auto-fetch public news or model
                // speeds on startup; fetch only when the user opens those views or opts in.
                let _ = host.poll_lite_presence(true);
                let _ = host.poll_active_app();
                #[cfg(feature = "hosted-optin")]
                if !host.wingsuit.snapshot().local_only {
                    let _ = host.wingsuit.hosted.restore_if_saved();
                }
                if host.chats.load_cached_summary() {
                    commands::emit_state(&handle, &host);
                }
                commands::emit_state(&handle, &host);
                if host.poll_chats(false) {
                    commands::emit_state(&handle, &host);
                }
                // Background pre-warm ONLY when Codex CLI is both installed AND the user's
                // selected Wingsuit provider (never silently spawn `codex app-server`).
                if host.wingsuit.has_codex_cli() && host.wingsuit.is_codex_provider_selected() {
                    let active_mode = host.wingsuit.current_mode();
                    tauri::async_runtime::spawn(async move {
                        let _ = automater_wingsuit_core::warm_codex_app_server_for_mode(active_mode).await;
                    });
                }
                host.prewarm_wingsuit_voice();
            });
            // Isolated 2 s seat & hotkey coordination thread: NEVER blocked by
            // Watchtower, usage HTTP, chat indexing, or X11 helper processes.
            let seat_handle = app.handle().clone();
            thread::Builder::new().name("mini-seat-poll".into()).spawn(move || {
                let mut watch = state::OwnerWatch::default();
                let mut ready = None;
                let mut heard = None;
                loop {
                    let host = seat_handle.state::<state::MiniHost>();
                    let acted = host.poll_seat();
                    let ws_owner_changed = host.wingsuit.poll_seat_changed();
                    let changed = watch.changed(host.owner_state());
                    let now_ready = host.models_ready();
                    let flipped = ready.replace(now_ready).is_some_and(|was| was != now_ready);
                    let now_heard = host.hotkey_state();
                    let moved = heard.replace(now_heard) != Some(now_heard);
                    if acted || changed || flipped || moved || ws_owner_changed {
                        commands::emit_state(&seat_handle, &host);
                    }
                    thread::sleep(OWNER_POLL);
                }
            })?;
            // Dedicated 1 s foreground app awareness thread (bounded helper timeouts).
            let fg_handle = app.handle().clone();
            thread::Builder::new().name("mini-fg-poll".into()).spawn(move || {
                loop {
                    let host = fg_handle.state::<state::MiniHost>();
                    if host.poll_active_app() {
                        commands::emit_state(&fg_handle, &host);
                    }
                    thread::sleep(FOREGROUND_POLL);
                }
            })?;
            // Separate auxiliary background thread for Watchtower (try_lock),
            // usage HTTP, chat indexing, ambient news ticker, and Lite presence.
            let aux_handle = app.handle().clone();
            thread::Builder::new().name("mini-aux-poll".into()).spawn(move || {
                loop {
                    let host = aux_handle.state::<state::MiniHost>();
                    let ws_dots_changed = host.poll_watchtower(false);
                    let usage_changed = host.poll_usage(false);
                    let chats_changed = host.poll_chats(false);
                    let ticker_changed = host.poll_ticker(false);
                    let lite_changed = host.poll_lite_presence(false);
                    if ws_dots_changed || usage_changed || chats_changed || ticker_changed || lite_changed {
                        commands::emit_state(&aux_handle, &host);
                    }
                    thread::sleep(OWNER_POLL);
                }
            })?;
            if let Some(window) = app.get_webview_window(tray::MAIN_WINDOW) {
                window.set_title(&app.package_info().name)?;
                if !start_hidden {
                    window.show()?;
                }
            }
            let start_at_login = app.state::<state::MiniHost>().current_settings().autostart;
            autostart::apply(app.handle(), start_at_login);
            // Talk back left on: the speak endpoint listens again.
            app.state::<state::MiniHost>().resume_talk_back(commands::notifier(app.handle().clone()));
            // A waiting question shows at once, and goes when it is settled.
            app.state::<state::MiniHost>().wingsuit.answers.observe({
                let notify = commands::notifier(app.handle().clone());
                move || notify()
            });
            app.state::<state::MiniHost>().resume_answers();
            Ok(())
        })
        .on_window_event(|window, event| {
            // The OS close (Alt+F4, taskbar) hides to the tray like the
            // window's own Close button; Quit lives in the tray menu. Off
            // this thread: a window query of the bar's waits for it.
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    if window.label() == settings_window::SETTINGS_WINDOW {
                        settings_window::handle_close_requested(window);
                    } else if window.label() == tray::MAIN_WINDOW {
                        let app = window.app_handle().clone();
                        app.state::<commands::HotkeyCapture>().set(false);
                        let _ = thread::Builder::new().name("mini-close".into()).spawn(move || bar::hide(&app));
                    }
                }
                WindowEvent::Moved(pos) if window.label() == tray::MAIN_WINDOW => {
                    bar::on_window_moved(window.app_handle(), *pos);
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::mini_get_state,
            commands::mini_set_settings,
            commands::mini_shared_look_read,
            commands::mini_dictionary_upsert,
            commands::mini_dictionary_remove,
            commands::mini_history_recent,
            commands::mini_history_purge,
            commands::mini_activity_recent,
            commands::mini_activity_clear,
            commands::mini_activity_replay,
            commands::mini_window_hide,
            commands::mini_open_destination,
            commands::mini_open_news_item,
            commands::mini_hotkey_recording,
            commands::mini_dictation_start,
            commands::mini_dictation_stop,
            commands::mini_dictation_cancel,
            commands::mini_owner_take_over,
            commands::mini_models_download_start,
            commands::mini_models_download_pause,
            commands::mini_talkback_set_enabled,
            commands::mini_talkback_set_voice,
            commands::mini_talkback_test,
            commands::mini_talkback_stop,
            commands::mini_model_speeds_refresh,
            commands::mini_news_refresh,
            commands::mini_hooks_add_project,
            commands::mini_hooks_remove_project,
            commands::mini_answers_turn_on,
            commands::mini_models_dir_pick,
            commands::mini_bar_activity,
            commands::mini_bar_size,
            commands::mini_bar_monitor,
            commands::mini_usage_refresh,
            commands::mini_mcp_config,
            commands::mini_chats_list,
            commands::mini_chats_get,
            commands::mini_chats_refresh,
            commands::mini_search_everything,
            commands::mini_chats_open_folder,
            commands::mini_wingsuit_run,
            commands::mini_wingsuit_voice_start,
            commands::mini_wingsuit_voice_stop,
            commands::mini_wingsuit_voice_cancel,
            commands::mini_wingsuit_set_speak_replies,
            commands::mini_wingsuit_set_api_key,
            commands::mini_wingsuit_set_mode,
            commands::mini_wingsuit_set_target,
            commands::mini_wingsuit_choose_app,
            commands::mini_wingsuit_preview_frame,
            commands::mini_wingsuit_account,
            commands::mini_wingsuit_set_provider,
            commands::mini_wingsuit_set_live_voice_mode,
            commands::mini_wingsuit_accept_disclosure,
            commands::mini_wingsuit_toggle_live,
            commands::mini_wingsuit_undo,
            commands::mini_wingsuit_stop,
            commands::mini_wingsuit_confirm,
            commands::mini_wingsuit_reject,
            commands::mini_wingsuit_turn_on_accessibility,
            commands::mini_wingsuit_refresh_watchtower,
            commands::mini_wingsuit_preview_overlay,
            commands::mini_wingsuit_overlay_ready,
            commands::mini_wingsuit_overlay_hide,
            commands::mini_wingsuit_add_note,
            commands::mini_wingsuit_take_over,
            commands::mini_open_lite,
            commands::mini_open_desktop,
            commands::mini_paste_take,
            commands::mini_copy_text,
            commands::mini_set_pad_capture,
            commands::mini_reformat_last_take,
            commands::mini_undo_snippet,
            commands::mini_set_app_voice_profile,
            commands::mini_set_private_mode,
            commands::mini_wingsuit_triage_reply,
            commands::mini_wingsuit_answer_questions,
            commands::mini_jev_test,
            commands::mini_settings_open,
            commands::mini_settings_close,
            commands::mini_reset_window_position,
            commands::mini_bar_horizontal_resize,
        ])
        .build(tauri::generate_context!())
        .expect("build Automater Mini")
        .run(|app, event| {
            // Quit during a take still gives the seat back, and the speak
            // endpoint takes its file with it.
            if let RunEvent::Exit = event {
                #[cfg(feature = "official")]
                if let Some(bridge) = app.try_state::<core_supervisor::OfficialCoreBridge>() {
                    bridge.shutdown();
                }
                settings_window::close(app);
                bar::flush_saved_position(app);
                let host = app.state::<state::MiniHost>();
                // First, so nobody waits for an answer while the rest ends.
                host.stop_answers();
                host.hotkey.disarm();
                if let Some(shortcuts) = app.try_state::<GlobalShortcutManager>() {
                    let _ = shortcuts.unregister_all();
                }
                host.seat.shutdown();
                host.wingsuit_live.stop();
                host.wingsuit.shutdown();
                tauri::async_runtime::block_on(automater_wingsuit_core::shutdown_codex_app_server());
                host.stop_talk_back();
                pill::shutdown();
                release_single_instance();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_edge_detector_fires_once_per_press_and_catches_fast_taps() {
        let mut det = EscapeEdgeDetector::default();
        assert!(!det.poll(false, false));
        // Held press fires once on rising edge, not on repeat polls while held.
        assert!(det.poll(true, true));
        assert!(!det.poll(true, false));
        assert!(!det.poll(false, false));
        // Very brief tap that already released between polls still fires via pressed_since_last.
        assert!(det.poll(false, true));
        assert!(!det.poll(false, false));
        // Resetting while held allows re-arming when Wingsuit becomes active again.
        assert!(det.poll(true, false));
        det.reset();
        assert!(det.poll(true, false));
    }

    #[test]
    fn release_single_instance_drops_stored_guard_and_is_idempotent() {
        use automater_std::single_instance::{acquire_or_forward_in_dir, SingleInstanceOutcome};

        let scratch = paths::tests::Scratch::new("single-instance-release");
        let dir = scratch.0.join("si");
        let outcome = acquire_or_forward_in_dir(
            &dir,
            "ai.automater.mini.test",
            vec!["mini".into()],
            scratch.0.to_string_lossy().into_owned(),
            |_args, _cwd| {},
        )
        .expect("primary single-instance acquisition");
        let guard = match outcome {
            SingleInstanceOutcome::Primary(guard) => guard,
            SingleInstanceOutcome::SecondaryForwarded => panic!("expected primary guard"),
        };
        *SINGLE_INSTANCE_GUARD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);

        release_single_instance();
        // Second call must be a clean no-op.
        release_single_instance();

        // Once released, a successor process (e.g. post-update NSIS relaunch) must
        // immediately acquire primary ownership without racing.
        let successor = acquire_or_forward_in_dir(
            &dir,
            "ai.automater.mini.test",
            vec!["mini".into()],
            scratch.0.to_string_lossy().into_owned(),
            |_args, _cwd| {},
        )
        .expect("successor acquisition after release");
        assert!(
            matches!(successor, SingleInstanceOutcome::Primary(_)),
            "successor must become Primary immediately after release_single_instance()"
        );
    }
}
