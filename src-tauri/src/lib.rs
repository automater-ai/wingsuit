// SPDX-License-Identifier: MPL-2.0
//! Automater Mini host: one fixed window, a tray icon, settings, the
//! dictation seat and models in the shared dir, dictation from the window or
//! the global hotkey (its own speech worker and microphone) and the dictation
//! history, and agents that talk back through a local speak endpoint.

mod autostart;
mod activity;
mod bar;
mod calibration;
mod capture;
mod chats;
mod commands;
mod corrections;
mod dictation;
mod dictionary;
mod downloads;
mod engine;
mod hook;
mod hooks_installer;
mod hotkey;
// Plain code so its tests run on every OS; only Windows listens with it.
#[cfg_attr(not(windows), allow(dead_code))]
mod keys;
mod paste;
mod paths;
mod pill;
mod presence;
mod settings;
mod shared_look;
mod speak;
mod speech;
mod state;
mod tray;
mod usage;
#[cfg(all(windows, feature = "private-updater"))]
mod private_update;

use std::{sync::mpsc, thread, time::Duration};
use tauri::{Manager, RunEvent, WindowEvent};

/// `automater-mini hook`: one Claude Code hook document on stdin, spoken
/// through the first Automater app that accepts it. No window, no Tauri.
pub fn run_hook() -> i32 {
    hook::run()
}

/// `automater-mini mcp`: standalone Recall MCP server over stdio against the
/// shared local SQLite FTS5 index. No window, no Tauri.
pub fn run_mcp() -> i32 {
    automater_recall_lib::run_cli(&[])
}

/// How often Mini looks at who holds the dictation seat.
const OWNER_POLL: Duration = Duration::from_secs(2);

pub fn run() {
    let builder = tauri::Builder::default()
        // First, so a second launch hands over before it builds anything.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| tray::show_window(app)));
    #[cfg(all(windows, feature = "private-updater"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(autostart::plugin())
        // Folder pickers, called from Rust only (no webview permission).
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            let resource_dir = app.path().resource_dir().ok();
            let version = app.package_info().version.to_string();
            let mut host = state::MiniHost::for_app_data_dir(app_data_dir, resource_dir, version);
            let (keys, key_events) = mpsc::channel();
            let plugin = hotkey::PluginRegistrar { app: app.handle().clone(), keys: keys.clone() };
            // Windows listens beside other apps' hotkeys; elsewhere the plugin registers it.
            #[cfg(windows)]
            let registrar = hotkey::NativeRegistrar::new(plugin, keys);
            #[cfg(not(windows))]
            let registrar = plugin;
            host.hotkey = hotkey::Hotkey::new(Box::new(registrar));
            let bar_state = std::sync::Arc::clone(&host.bar);
            app.manage(host);
            app.manage(commands::HotkeyCapture::default());
            let start_hidden = std::env::args().any(|arg| arg == autostart::START_HIDDEN);
            if let Some(window) = app.get_webview_window(tray::MAIN_WINDOW) {
                app.manage(bar::Bar::new(window, bar_state, start_hidden));
            }
            let handle = app.handle().clone();
            app.state::<state::MiniHost>().speech.on_caption(std::sync::Arc::new(move |caption, generation| {
                bar::agent_caption(&handle, caption, generation);
            }));
            let handle = app.handle().clone();
            app.state::<state::MiniHost>().observe_agent_playback(move |_, _| {
                commands::emit_state(&handle, &handle.state::<state::MiniHost>());
            });
            tray::install(app.handle())?;
            // Hotkey presses start and stop takes here, in order, off the
            // event-loop thread (a start can wait for the microphone). The
            // bar follows a hotkey take, or on Windows the pill when it is on.
            let handle = app.handle().clone();
            thread::Builder::new().name("mini-hotkey".into()).spawn(move || {
                for key in key_events {
                    if key.state == tauri_plugin_global_shortcut::ShortcutState::Pressed
                        && handle.state::<commands::HotkeyCapture>().active()
                        && handle.get_webview_window(tray::MAIN_WINDOW)
                            .is_some_and(|window| window.is_focused().unwrap_or(false))
                    {
                        continue;
                    }
                    let host = handle.state::<state::MiniHost>();
                    let notify = bar::follow(&handle, key.target, commands::notifier(handle.clone()));
                    host.on_key(key, notify);
                }
            })?;
            // Listing input devices can take a moment: off the main thread.
            let handle = app.handle().clone();
            thread::spawn(move || {
                let host = handle.state::<state::MiniHost>();
                host.refresh_mics();
                if host.chats.load_cached_summary() {
                    commands::emit_state(&handle, &host);
                }
                commands::emit_state(&handle, &host);
                if host.poll_chats(false) {
                    commands::emit_state(&handle, &host);
                }
            });
            // Nothing tells Mini when Lite claims or releases the seat, or
            // when Lite or Desktop starts: look now (start-up arms the hotkey
            // when the seat is free or Mini's and neither runs), then every
            // two seconds, arm or disarm, and tell the window.
            let handle = app.handle().clone();
            // It also notices models another app finished downloading, and
            // tells the window whenever the hotkey line changes (the first
            // look included: a refusal at start-up arms nothing).
            thread::spawn(move || {
                let mut watch = state::OwnerWatch::default();
                let mut ready = None;
                let mut heard = None;
                loop {
                    let host = handle.state::<state::MiniHost>();
                    let acted = host.poll_seat();
                    let usage_changed = host.poll_usage(false);
                    let chats_changed = host.poll_chats(false);
                    let changed = watch.changed(host.owner_state());
                    let now_ready = host.models_ready();
                    let flipped = ready.replace(now_ready).is_some_and(|was| was != now_ready);
                    let now_heard = host.hotkey_state();
                    let moved = heard.replace(now_heard) != Some(now_heard);
                    if acted || changed || flipped || moved || usage_changed || chats_changed {
                        commands::emit_state(&handle, &host);
                    }
                    thread::sleep(OWNER_POLL);
                }
            });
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
            Ok(())
        })
        .on_window_event(|window, event| {
            // The OS close (Alt+F4, taskbar) hides to the tray like the
            // window's own Close button; Quit lives in the tray menu. Off
            // this thread: a window query of the bar's waits for it.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let app = window.app_handle().clone();
                app.state::<commands::HotkeyCapture>().set(false);
                let _ = thread::Builder::new().name("mini-close".into()).spawn(move || bar::hide(&app));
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
            commands::mini_hooks_add_project,
            commands::mini_hooks_remove_project,
            commands::mini_models_dir_pick,
            commands::mini_bar_activity,
            commands::mini_bar_size,
            commands::mini_usage_refresh,
            commands::mini_chats_list,
            commands::mini_chats_get,
            commands::mini_chats_refresh,
            commands::mini_search_everything,
            commands::mini_chats_open_folder,
        ])
        .build(tauri::generate_context!())
        .expect("build Automater Mini")
        .run(|app, event| {
            // Quit during a take still gives the seat back, and the speak
            // endpoint takes its file with it.
            if let RunEvent::Exit = event {
                let host = app.state::<state::MiniHost>();
                host.seat.shutdown();
                host.stop_talk_back();
                pill::shutdown();
            }
        });
}
