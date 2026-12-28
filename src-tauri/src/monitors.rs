// SPDX-License-Identifier: MPL-2.0
//! Questions about the screens, always asked on the event loop's thread.
//!
//! Tauri finds a monitor on that thread, but reads its numbers on the thread that
//! asked. On Linux this reading calls GDK, which only the event loop's thread may use:
//! done on a Tokio worker it closed Mini about once in 200 openings of a card.

use tauri::{AppHandle, Manager, Monitor, WebviewWindow};

/// The monitor the window is on, or else the primary one.
pub fn of_window(window: &WebviewWindow) -> Option<Monitor> {
    let own = window.clone();
    ask(window.app_handle(), move |app| {
        own.current_monitor().ok().flatten().or_else(|| app.primary_monitor().ok().flatten())
    })
    .flatten()
}

pub fn primary(app: &AppHandle) -> Option<Monitor> {
    ask(app, |app| app.primary_monitor().ok().flatten()).flatten()
}

/// The monitor at a point (physical px).
pub fn at_point(app: &AppHandle, x: f64, y: f64) -> Option<Monitor> {
    ask(app, move |app| app.monitor_from_point(x, y).ok().flatten()).flatten()
}

pub fn all(app: &AppHandle) -> Vec<Monitor> {
    ask(app, |app| app.available_monitors().unwrap_or_default()).unwrap_or_default()
}

/// Runs at once on the event loop's thread; any other thread waits for the answer, as it
/// does for Tauri's own window questions.
fn ask<T: Send + 'static>(
    app: &AppHandle,
    question: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> Option<T> {
    let (answer, answered) = std::sync::mpsc::channel();
    let asked = app.clone();
    app.run_on_main_thread(move || {
        let _ = answer.send(question(&asked));
    })
    .ok()?;
    answered.recv().ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn nobody_else_asks_tauri_for_a_monitor() {
        let mut askers = Vec::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "monitors.rs" {
                continue;
            }
            let code = std::fs::read_to_string(&path).unwrap();
            for question in [".current_monitor(", ".primary_monitor(", ".available_monitors(", ".monitor_from_point("] {
                if code.contains(question) {
                    askers.push(format!("{name} {question})"));
                }
            }
        }
        assert!(askers.is_empty(), "ask through monitors.rs instead: {askers:?}");
    }
}
