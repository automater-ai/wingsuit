// SPDX-License-Identifier: MPL-2.0
//! The tray icon: left click or Show brings the window back, Quit exits.

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};

pub const MAIN_WINDOW: &str = "main";

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    #[cfg(all(windows, feature = "private-updater"))]
    menu.insert(
        &MenuItem::with_id(app, "private-update", "Check for updates...", true, None::<&str>)?,
        1,
    )?;
    let mut tray = TrayIconBuilder::with_id("mini")
        .tooltip(app.package_info().name.clone())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_window(app),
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

/// The bar becomes the normal window where it is; otherwise the window
/// comes back as it was. Off the calling thread, which may be the event
/// loop's: a window query of the bar's waits for it.
pub fn show_window(app: &AppHandle) {
    let app = app.clone();
    let _ = std::thread::Builder::new().name("mini-show".into()).spawn(move || {
        if crate::bar::open(&app) {
            return;
        }
        if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    });
}
