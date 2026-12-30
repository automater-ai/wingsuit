// SPDX-License-Identifier: MPL-2.0
//! The tray icon: left click or Show brings the window back, Quit exits.

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter,
};
#[cfg(feature = "official")]
use tauri::Manager;

pub const MAIN_WINDOW: &str = "main";

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(app, "show", "Show Mini", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "open-controls", "Settings…", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "open-wingsuit", "Wingsuit", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "open-pad", "Catch Pad", true, None::<&str>)?)?;
    #[cfg(feature = "official")]
    menu.append(&MenuItem::with_id(app, "open-lite", "Open Automater Lite", true, None::<&str>)?)?;
    #[cfg(all(windows, feature = "private-updater"))]
    menu.append(&MenuItem::with_id(app, "private-update", "Check for updates...", true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?)?;

    let mut tray = TrayIconBuilder::with_id("mini")
        .tooltip(app.package_info().name.clone())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_window(app),
            action @ ("open-controls" | "open-wingsuit" | "open-pad") => {
                let h = app.clone();
                let action = action.to_owned();
                let _ = std::thread::Builder::new().name("mini-tray-action".into()).spawn(move || {
                    crate::bar::summon_compact(&h, true);
                    let _ = h.emit("mini://ui-action", action);
                });
            }
            #[cfg(feature = "official")]
            "open-lite" => {
                let h = app.clone();
                let _ = std::thread::Builder::new().name("mini-tray-lite".into()).spawn(move || {
                    let presence = h.state::<crate::state::MiniHost>().snapshot().lite_presence;
                    let launched = presence != crate::presence::LitePresence::Absent
                        && crate::commands::open_lite_window(&h, Some("home"), None).is_ok();
                    if !launched {
                        let _ = crate::settings_window::open(&h, Some("lite"), false);
                    }
                });
            }
            "quit" => app.exit(0),
            #[cfg(all(windows, feature = "private-updater"))]
            "private-update" => crate::private_update::check(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Summons Mini as its compact floating bar at the user's remembered desktop
/// position. Off the calling thread, which may be the event loop's.
pub fn show_window(app: &AppHandle) {
    let app = app.clone();
    let _ = std::thread::Builder::new().name("mini-show".into()).spawn(move || {
        crate::bar::summon_compact(&app, true);
    });
}

/// Show or hide Mini's own Tauri tray icon without dropping it (preserving
/// Linux D-Bus AppIndicator stability when yielding to Core's single tray icon).
#[cfg(feature = "official")]
pub fn set_visible(app: &AppHandle, visible: bool) {
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(tray) = app_handle.tray_by_id("mini") {
            let _ = tray.set_visible(visible);
        }
    });
}
