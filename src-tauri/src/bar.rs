// SPDX-License-Identifier: MPL-2.0
//! The bar: what shows a hotkey take when the pill does not (Settings has
//! the pill off, or this is not Windows). It is Mini's own window, compact,
//! at the top centre of the screen the app in front is on, above other
//! windows and without the keyboard focus. From the press it shows the head
//! row and the Dictation card; when the take ends, also the newest take with
//! a 5 s countdown, then it fades out and goes back to the tray at its own
//! size and place. The pointer coming in, or a click, wheel or touch, stops
//! the countdown; a click on a tab or "All history", or a key press, makes
//! it the normal window where it is. A window the user opened is never
//! touched.
//!
//! [`Driver`] is plain code over [`BarWindow`] with the time passed in, so
//! tests run it with a fake window and their own clock. [`TauriBar`] is the
//! real window; only its show and hide on Windows and the front window's
//! rectangle are `cfg(windows)`.

use crate::{
    activity::AgentLine,
    dictation::Notify,
    paste::Target,
    settings::Settings,
    state::{DictationPhase, MiniHost},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, WebviewWindow};

/// The countdown on the newest take before the bar fades.
const COUNTDOWN: Duration = Duration::from_secs(5);
/// The fade, drawn by the webview (at once under reduced motion).
const FADE: Duration = Duration::from_millis(200);
/// How long a placed bar waits for the webview to measure it before it
/// shows anyway.
const SHOW_WAIT: Duration = Duration::from_millis(150);
/// How often a running countdown is looked at.
const TICK: Duration = Duration::from_millis(50);
/// The window's fixed width and full height (CSS px).
const WIDTH: f64 = 400.0;
const FULL_HEIGHT: f64 = 560.0;
/// The bar's gap below the top of the work area (CSS px).
const TOP_GAP: f64 = 12.0;
/// The compact height until the webview has measured one.
const FIRST_HEIGHT: f64 = 300.0;
const MIN_HEIGHT: f64 = 80.0;

/// What the bar shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    Take,
    Agent,
}

/// `press`: the head row and the Dictation card. `done`: also the newest take.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BarStage {
    Press,
    Done,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Countdown {
    pub left_ms: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentNotice {
    text: String,
    duration_ms: u64,
    #[serde(skip)]
    generation: u64,
}

/// `MiniState.bar`, while the window is the bar.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarState {
    pub content: Content,
    pub stage: BarStage,
    /// While it runs; gone once the pointer stopped it.
    pub countdown: Option<Countdown>,
    pub fading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentNotice>,
}

/// Where the driver puts what `MiniState.bar` says.
pub type BarCell = Arc<Mutex<Option<BarState>>>;

/// What the webview reports while the window is the bar.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Activity {
    /// The pointer appears to be over the bar; confirm before stopping the countdown.
    Hover,
    /// A click, wheel or touch: the countdown stops.
    Pointer,
    /// A click on a tab or "All history", or a key press: the normal window.
    Open,
}

/// What the driver asks of the window.
pub trait BarWindow: Send + 'static {
    fn is_visible(&self) -> bool;
    fn pointer_over(&self) -> bool;
    /// The window's outer position now (physical px).
    fn position(&self) -> Option<PhysicalPosition<i32>>;
    /// Compact, `height` CSS px tall, at the top centre of the monitor that
    /// holds `front` (else the primary one), on top; still hidden.
    fn place_compact(&self, front: Option<Target>, height: f64);
    /// Shows the placed window without taking the focus.
    fn show_inactive(&self);
    fn set_height(&self, height: f64);
    /// The normal window where it is: full size, not on top, focusable, focused.
    fn expand(&self);
    /// Hidden to the tray at full size, at `position` when given. `compact`:
    /// placed by [`BarWindow::place_compact`] and not expanded since.
    fn hide(&self, compact: bool, position: Option<PhysicalPosition<i32>>);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Press,
    /// The take ended; the countdown runs out at `ends` (none once stopped).
    Done { ends: Option<Instant> },
    Fading { hides: Instant, from: BarStage },
}

/// The bar's state machine. Hotkey takes reach it through [`follow`].
pub struct Driver<W: BarWindow> {
    window: W,
    cell: BarCell,
    /// On screen as the bar, and what it shows.
    showing: Option<(Content, Stage)>,
    agent: Option<AgentNotice>,
    /// The window's position from before the bar moved it, put back the next
    /// time it hides (also after the bar made it the normal window).
    saved: Option<PhysicalPosition<i32>>,
    /// The compact height the webview last measured (CSS px).
    height: f64,
    /// Placed but not shown yet: shown at the webview's first size, or then.
    unshown: Option<Instant>,
    /// What was last published, to the whole second.
    shown: Option<(BarStage, bool, Option<u64>)>,
}

impl<W: BarWindow> Driver<W> {
    pub fn new(window: W, cell: BarCell) -> Self {
        Self { window, cell, showing: None, agent: None, saved: None, height: FIRST_HEIGHT, unshown: None, shown: None }
    }

    /// A hotkey take went from `was` to `phase`; `front` is the window that
    /// was in front at its press.
    pub fn changed(&mut self, was: DictationPhase, phase: DictationPhase, front: Option<Target>, now: Instant) {
        use DictationPhase::*;
        match phase {
            Listening => self.press(front, now),
            // A press that could not start: the card says why.
            Error if !matches!(was, Listening | Transcribing) => {
                self.press(front, now);
                self.ended(now);
            }
            Result | Error => self.ended(now),
            // Cancelled, or nothing was heard: nothing to show.
            Idle => self.fade(now),
            Transcribing => {}
        }
        self.publish(now);
    }

    fn press(&mut self, front: Option<Target>, now: Instant) {
        match &mut self.showing {
            Some((content, stage)) => {
                *content = Content::Take;
                *stage = Stage::Press;
                self.agent = None;
            }
            // The user's own window: left as it is.
            None if self.window.is_visible() => {}
            None => {
                if self.saved.is_none() {
                    self.saved = self.window.position();
                }
                self.window.place_compact(front, self.height);
                self.showing = Some((Content::Take, Stage::Press));
                self.unshown = Some(now + SHOW_WAIT);
            }
        }
    }

    fn show_agent(&mut self, line: &AgentLine, generation: u64, front: Option<Target>, now: Instant) {
        match self.showing {
            Some((Content::Take, _)) => return,
            None if self.window.is_visible() => return,
            None => {
                if self.saved.is_none() {
                    self.saved = self.window.position();
                }
                self.window.place_compact(front, MIN_HEIGHT);
                self.unshown = Some(now + SHOW_WAIT);
            }
            Some((Content::Agent, _)) => {}
        }

        let collapsed = line.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = collapsed.chars();
        let mut text: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        self.agent = Some(AgentNotice { text, duration_ms: line.duration_ms, generation });
        self.showing = Some((Content::Agent, Stage::Done { ends: Some(now + COUNTDOWN) }));
        self.publish(now);
    }

    fn clear_agent(&mut self, generation: u64, now: Instant) {
        if self.agent.as_ref().is_some_and(|agent| agent.generation != generation) {
            self.hide(now);
        }
    }

    fn ended(&mut self, now: Instant) {
        if let Some((_, stage)) = &mut self.showing {
            *stage = Stage::Done { ends: Some(now + COUNTDOWN) };
        }
    }

    fn fade(&mut self, now: Instant) {
        if let Some((_, stage)) = &mut self.showing {
            let from = match stage {
                Stage::Press => BarStage::Press,
                Stage::Done { .. } => BarStage::Done,
                Stage::Fading { from, .. } => *from,
            };
            *stage = Stage::Fading { hides: now + FADE, from };
        }
    }

    /// The webview saw the pointer or a key while the window is the bar.
    pub fn activity(&mut self, activity: Activity, now: Instant) {
        let Some((content, stage)) = &mut self.showing else { return };
        match activity {
            Activity::Hover | Activity::Pointer => {
                if *content != Content::Take || !matches!(stage, Stage::Done { ends: Some(_) }) {
                    return;
                }
                if activity == Activity::Hover && !self.window.pointer_over() {
                    return;
                }
                *stage = Stage::Done { ends: None };
            }
            Activity::Open => {
                self.window.expand();
                self.showing = None;
                self.agent = None;
                self.unshown = None;
            }
        }
        self.publish(now);
    }

    /// The tray (or a second launch) asks for the window: a bar becomes the
    /// normal window in place. False when the bar is not showing.
    pub fn open(&mut self, now: Instant) -> bool {
        if self.showing.is_none() {
            return false;
        }
        self.activity(Activity::Open, now);
        true
    }

    /// The webview measured the compact content: the window takes its
    /// height, and a bar waiting to show shows.
    pub fn resize(&mut self, height: f64) {
        if self.showing.is_none() || !height.is_finite() {
            return;
        }
        self.height = height.clamp(MIN_HEIGHT, FULL_HEIGHT);
        self.window.set_height(self.height);
        self.reveal();
    }

    fn reveal(&mut self) {
        if self.unshown.take().is_some() {
            self.window.show_inactive();
        }
    }

    /// Close (the window's button or the system's): to the tray, with the
    /// size and place the bar took from it put back.
    pub fn hide(&mut self, now: Instant) {
        let compact = self.showing.take().is_some();
        self.agent = None;
        self.unshown = None;
        self.window.hide(compact, self.saved.take());
        self.publish(now);
    }

    /// Shows a bar the webview never measured, runs the countdown and the
    /// fade; true when what the bar shows changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.unshown.is_some_and(|at| now >= at) {
            self.reveal();
        }
        match self.showing.map(|(_, stage)| stage) {
            Some(Stage::Done { ends: Some(ends) }) if now >= ends => self.fade(now),
            Some(Stage::Fading { hides, .. }) if now >= hides => {
                self.showing = None;
                self.agent = None;
                self.unshown = None;
                self.window.hide(true, self.saved.take());
            }
            _ => {}
        }
        self.publish(now)
    }

    /// A wait to show, a countdown or a fade is under way.
    pub fn running(&self) -> bool {
        self.unshown.is_some() || matches!(self.showing, Some((_, Stage::Done { ends: Some(_) } | Stage::Fading { .. })))
    }

    pub fn state(&self, now: Instant) -> Option<BarState> {
        let (content, stage) = self.showing?;
        let (stage, countdown, fading) = match stage {
            Stage::Press => (BarStage::Press, None, false),
            Stage::Done { ends } => (BarStage::Done, ends.map(|ends| countdown(ends, now)), false),
            Stage::Fading { from, .. } => (from, None, true),
        };
        Some(BarState { content, stage, countdown, fading, agent: self.agent.clone() })
    }

    /// Writes `MiniState.bar`; true when it changed to the whole second.
    fn publish(&mut self, now: Instant) -> bool {
        let state = self.state(now);
        let shown = state.as_ref().map(|bar| (bar.stage, bar.fading, bar.countdown.map(|left| left.left_ms.div_ceil(1000))));
        *lock(&self.cell) = state;
        let changed = shown != self.shown;
        self.shown = shown;
        changed
    }
}

fn countdown(ends: Instant, now: Instant) -> Countdown {
    Countdown { left_ms: ends.saturating_duration_since(now).as_millis() as u64, total_ms: COUNTDOWN.as_millis() as u64 }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The pill shows a hotkey take on Windows while Settings has it on; the
/// bar shows it otherwise.
pub fn shows_bar(settings: &Settings) -> bool {
    !cfg!(windows) || !settings.hud_enabled
}

/// The bar's top-left corner (physical px): centred in a work area
/// `area_width` wide from `area_origin`, [`TOP_GAP`] below its top, at the
/// monitor's `scale`.
fn top_centre(area_origin: PhysicalPosition<i32>, area_width: u32, scale: f64) -> PhysicalPosition<i32> {
    let width = (WIDTH * scale).round() as i32;
    let gap = (TOP_GAP * scale).round() as i32;
    PhysicalPosition::new(area_origin.x + (area_width as i32 - width) / 2, area_origin.y + gap)
}

/// The driver and its countdown, one per process. Never lock it on the
/// event-loop thread: a window query inside waits for that thread.
pub struct Bar {
    driver: Mutex<Driver<TauriBar>>,
    /// A ticker thread runs; read and written under `driver`'s lock only.
    ticking: AtomicBool,
}

impl Bar {
    pub fn new(window: WebviewWindow, cell: BarCell) -> Self {
        let window = TauriBar { window, off_taskbar: AtomicBool::new(false) };
        Self { driver: Mutex::new(Driver::new(window, cell)), ticking: AtomicBool::new(false) }
    }

    /// Runs `step`, then keeps a ticker going while something is under way.
    fn with<T>(&self, app: &AppHandle, step: impl FnOnce(&mut Driver<TauriBar>, Instant) -> T) -> T {
        let mut driver = lock(&self.driver);
        let out = step(&mut *driver, Instant::now());
        if driver.running() && !self.ticking.swap(true, Ordering::SeqCst) {
            let app = app.clone();
            if thread::Builder::new().name("mini-bar".into()).spawn(move || ticker(&app)).is_err() {
                self.ticking.store(false, Ordering::SeqCst);
            }
        }
        out
    }
}

fn ticker(app: &AppHandle) {
    let bar = app.state::<Bar>();
    loop {
        thread::sleep(TICK);
        let (changed, running) = {
            let mut driver = lock(&bar.driver);
            let changed = driver.tick(Instant::now());
            let running = driver.running();
            if !running {
                bar.ticking.store(false, Ordering::SeqCst);
            }
            (changed, running)
        };
        if changed {
            emit(app);
        }
        if !running {
            return;
        }
    }
}

fn emit(app: &AppHandle) {
    crate::commands::emit_state(app, &app.state::<MiniHost>());
}

/// A hotkey take's `notify`: the bar follows the take when it is what shows
/// it; otherwise the pill's (`pill::follow` decides as before).
pub fn follow(app: &AppHandle, front: Option<Target>, notify: Notify) -> Notify {
    if app.try_state::<Bar>().is_none() || !shows_bar(&app.state::<MiniHost>().current_settings()) {
        return crate::pill::follow(app, notify);
    }
    let app = app.clone();
    let was = Mutex::new(DictationPhase::Idle);
    Arc::new(move || {
        let phase = app.state::<MiniHost>().dictation.view().phase;
        {
            let mut was = lock(&was);
            if *was != phase {
                let from = *was;
                app.state::<Bar>().with(&app, |driver, now| driver.changed(from, phase, front, now));
                *was = phase;
            }
        }
        notify();
    })
}

/// A line finished on the speech thread; active takes and their bars get priority.
pub fn agent_notice(app: &AppHandle, line: &AgentLine, generation: u64) {
    if let Some(bar) = app.try_state::<Bar>() {
        let host = app.state::<MiniHost>();
        bar.with(app, |driver, now| {
            if generation == host.activity.agent_generation()
                && shows_bar(&host.current_settings())
                && !host.dictation.is_busy()
            {
                driver.show_agent(line, generation, crate::paste::foreground(), now);
            }
        });
    }
}

pub fn clear_agent(app: &AppHandle) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| driver.clear_agent(app.state::<MiniHost>().activity.agent_generation(), now));
    }
}

/// `mini_bar_activity`.
pub fn activity(app: &AppHandle, activity: Activity) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| driver.activity(activity, now));
        emit(app);
    }
}

/// `mini_bar_size`.
pub fn resize(app: &AppHandle, height: f64) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, _| driver.resize(height));
    }
}

/// The tray's Show: true when the bar became the normal window.
pub fn open(app: &AppHandle) -> bool {
    let opened = app.try_state::<Bar>().is_some_and(|bar| bar.with(app, |driver, now| driver.open(now)));
    if opened {
        emit(app);
    }
    opened
}

/// Close: the window goes to the tray, with what the bar changed undone.
pub fn hide(app: &AppHandle) {
    match app.try_state::<Bar>() {
        Some(bar) => bar.with(app, |driver, now| driver.hide(now)),
        None => {
            if let Some(window) = app.get_webview_window(crate::tray::MAIN_WINDOW) {
                let _ = window.hide();
            }
        }
    }
    emit(app);
}

/// Mini's main window as the bar.
pub struct TauriBar {
    window: WebviewWindow,
    /// The bar took the window's taskbar button away.
    off_taskbar: AtomicBool,
}

impl TauriBar {
    /// Only gives back a button it took: on Windows a hidden window given
    /// one would show it.
    fn skip_taskbar(&self, skip: bool) {
        if self.off_taskbar.swap(skip, Ordering::SeqCst) != skip {
            let _ = self.window.set_skip_taskbar(skip);
        }
    }
}

impl BarWindow for TauriBar {
    fn is_visible(&self) -> bool {
        self.window.is_visible().unwrap_or(false)
    }

    fn pointer_over(&self) -> bool {
        #[cfg(windows)]
        {
            use windows::Win32::{
                Foundation::POINT,
                UI::WindowsAndMessaging::{GetCursorPos, IsChild, WindowFromPoint},
            };
            let Ok(hwnd) = self.window.hwnd() else { return false };
            let mut cursor = POINT::default();
            // A hidden or moved webview may not have sent pointerleave.
            if unsafe { GetCursorPos(&mut cursor) }.is_err() {
                return false;
            }
            let hit = unsafe { WindowFromPoint(cursor) };
            hit == hwnd || unsafe { IsChild(hwnd, hit) }.as_bool()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    fn position(&self) -> Option<PhysicalPosition<i32>> {
        self.window.outer_position().ok()
    }

    fn place_compact(&self, front: Option<Target>, height: f64) {
        let window = &self.window;
        let monitor = front_point(front)
            .and_then(|(x, y)| window.monitor_from_point(x, y).ok().flatten())
            .or_else(|| window.primary_monitor().ok().flatten());
        let _ = window.set_focusable(false);
        let _ = window.set_always_on_top(true);
        // Elsewhere a hint the window takes when shown; Windows drops a
        // shown window's button (`show_inactive`).
        if !cfg!(windows) {
            self.skip_taskbar(true);
        }
        let size = LogicalSize::new(WIDTH, height);
        let _ = window.set_size(size);
        if let Some(monitor) = monitor {
            let area = monitor.work_area();
            let at = top_centre(area.position, area.size.width, monitor.scale_factor());
            // Twice: a move onto a monitor with another scale resizes the
            // window and can nudge it.
            let _ = window.set_position(at);
            let _ = window.set_size(size);
            let _ = window.set_position(at);
        }
    }

    fn show_inactive(&self) {
        show_inactive(&self.window);
        // After the show: a window shown again gets its button back.
        if cfg!(windows) {
            self.skip_taskbar(true);
        }
    }

    fn set_height(&self, height: f64) {
        let _ = self.window.set_size(LogicalSize::new(WIDTH, height));
    }

    fn expand(&self) {
        let window = &self.window;
        // Through Tauri, so it knows the window is shown (Windows showed it
        // without Tauri).
        let _ = window.show();
        let _ = window.set_focusable(true);
        let _ = window.set_always_on_top(false);
        self.skip_taskbar(false);
        let _ = window.set_size(LogicalSize::new(WIDTH, FULL_HEIGHT));
        let _ = window.unminimize();
        let _ = window.set_focus();
    }

    fn hide(&self, compact: bool, position: Option<PhysicalPosition<i32>>) {
        let window = &self.window;
        if compact {
            // The button back while still shown, then gone with the window.
            self.skip_taskbar(false);
            hide_inactive(window);
            let _ = window.set_always_on_top(false);
            let _ = window.set_focusable(true);
        } else {
            let _ = window.hide();
        }
        let full = LogicalSize::new(WIDTH, FULL_HEIGHT);
        let _ = window.set_size(full);
        if let Some(position) = position {
            let _ = window.set_position(position);
            let _ = window.set_size(full);
            let _ = window.set_position(position);
        }
    }
}

/// Windows: Tauri's show activates the window, which would take the focus
/// from the app in front; `ShowWindow` with `SW_SHOWNOACTIVATE` does not.
/// It runs on the event loop's thread, after the moves queued before it.
/// Tauri does not see this show, so the bar hides the same way.
#[cfg(windows)]
fn show_inactive(window: &WebviewWindow) {
    show_window(window, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE);
}

#[cfg(windows)]
fn hide_inactive(window: &WebviewWindow) {
    show_window(window, windows::Win32::UI::WindowsAndMessaging::SW_HIDE);
}

#[cfg(windows)]
fn show_window(window: &WebviewWindow, command: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::ShowWindow};
    let Ok(hwnd) = window.hwnd() else { return };
    let hwnd = hwnd.0 as isize;
    let _ = window.run_on_main_thread(move || {
        let _ = unsafe { ShowWindow(HWND(hwnd as *mut _), command) };
    });
}

/// The middle of the window in front at the press (physical px).
#[cfg(windows)]
fn front_point(front: Option<Target>) -> Option<(f64, f64)> {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::GetWindowRect,
    };
    let target = front.filter(|target| target.window != 0)?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(HWND(target.window as *mut _), &mut rect) }.ok()?;
    Some((f64::from(rect.left + rect.right) / 2.0, f64::from(rect.top + rect.bottom) / 2.0))
}

/// Elsewhere Tauri does it all: a window that cannot take the focus does
/// not take it when shown.
#[cfg(not(windows))]
fn show_inactive(window: &WebviewWindow) {
    let _ = window.show();
}

#[cfg(not(windows))]
fn hide_inactive(window: &WebviewWindow) {
    let _ = window.hide();
}

/// No window in front is known off Windows: the primary monitor.
#[cfg(not(windows))]
fn front_point(_front: Option<Target>) -> Option<(f64, f64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use DictationPhase::*;

    const NOTEPAD: Option<Target> = Some(Target { window: 0x1234, process_id: 4_242 });
    /// Placed over the app in front, then shown without the focus.
    const UP: &str = "compact 300 over Some(4660) | show";
    /// Hidden with its size and place put back.
    const BACK: &str = "hide compact true at Some((300, 200))";

    #[derive(Clone, Default)]
    struct FakeWindow {
        calls: Arc<Mutex<Vec<String>>>,
        visible: Arc<AtomicBool>,
        pointer_over: Arc<AtomicBool>,
    }

    impl FakeWindow {
        fn record(&self, call: String) {
            self.calls.lock().expect("calls").push(call);
        }

        fn log(&self) -> String {
            self.calls.lock().expect("calls").join(" | ")
        }
    }

    impl BarWindow for FakeWindow {
        fn is_visible(&self) -> bool {
            self.visible.load(Ordering::SeqCst)
        }

        fn pointer_over(&self) -> bool {
            self.pointer_over.load(Ordering::SeqCst)
        }

        fn position(&self) -> Option<PhysicalPosition<i32>> {
            Some(PhysicalPosition::new(300, 200))
        }

        fn place_compact(&self, front: Option<Target>, height: f64) {
            self.record(format!("compact {height} over {:?}", front.map(|target| target.window)));
        }

        fn show_inactive(&self) {
            self.visible.store(true, Ordering::SeqCst);
            self.record("show".into());
        }

        fn set_height(&self, height: f64) {
            self.record(format!("height {height}"));
        }

        fn expand(&self) {
            self.record("expand".into());
        }

        fn hide(&self, compact: bool, position: Option<PhysicalPosition<i32>>) {
            self.visible.store(false, Ordering::SeqCst);
            self.record(format!("hide compact {compact} at {:?}", position.map(|at| (at.x, at.y))));
        }
    }

    fn driver(window: &FakeWindow) -> (Driver<FakeWindow>, BarCell) {
        let cell = BarCell::default();
        (Driver::new(window.clone(), Arc::clone(&cell)), cell)
    }

    /// One hotkey take through `phases`, from Idle, all at `at`.
    fn take(driver: &mut Driver<FakeWindow>, phases: &[DictationPhase], at: Instant) {
        let mut was = Idle;
        for &phase in phases {
            driver.changed(was, phase, NOTEPAD, at);
            was = phase;
        }
    }

    /// The same, with the bar on screen before the take moves on (the
    /// webview never measured it here).
    fn shown_take(driver: &mut Driver<FakeWindow>, phases: &[DictationPhase], at: Instant) {
        take(driver, &[Listening], at);
        driver.tick(at + SHOW_WAIT);
        let mut was = Listening;
        for &phase in phases {
            driver.changed(was, phase, NOTEPAD, at);
            was = phase;
        }
    }

    fn shown(cell: &BarCell) -> Option<BarState> {
        lock(cell).clone()
    }

    fn stage(cell: &BarCell) -> Option<(BarStage, Option<u64>, bool)> {
        shown(cell).map(|bar| (bar.stage, bar.countdown.map(|left| left.left_ms), bar.fading))
    }

    #[test]
    fn agent_notice_yields_to_takes_and_leaves_an_open_window_alone() {
        let line = AgentLine {
            id: "agent-1".into(), text: format!("fixture\n{}", "x".repeat(180)), at: String::new(),
            voice: "af_heart".into(), duration_ms: 2100, volume: 1.0,
        };
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        window.visible.store(true, Ordering::SeqCst);
        driver.show_agent(&line, 0, NOTEPAD, now);
        assert!(shown(&cell).is_none());
        assert!(window.log().is_empty());

        window.visible.store(false, Ordering::SeqCst);
        driver.show_agent(&line, 0, NOTEPAD, now);
        driver.tick(now + SHOW_WAIT);
        assert_eq!(window.log(), "compact 80 over Some(4660) | show");
        let bar = shown(&cell).expect("bar");
        assert_eq!(bar.content, Content::Agent);
        let notice = bar.agent.expect("agent line");
        assert!(notice.text.starts_with("fixture "));
        assert!(notice.text.ends_with('…'));
        assert_eq!(notice.duration_ms, 2100);
        driver.activity(Activity::Pointer, now);
        assert!(shown(&cell).expect("bar").countdown.is_some());

        take(&mut driver, &[Listening, Transcribing, Result], now);
        driver.show_agent(&line, 0, NOTEPAD, now);
        let bar = shown(&cell).expect("take bar");
        assert_eq!((bar.content, bar.stage, bar.agent), (Content::Take, BarStage::Done, None));
        driver.tick(now + COUNTDOWN);
        driver.tick(now + COUNTDOWN + FADE);
        assert!(shown(&cell).is_none());
        assert!(window.log().ends_with(BACK));
    }

    #[test]
    fn a_press_with_the_window_in_the_tray_shows_it_compact_on_top_without_the_focus() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        take(&mut driver, &[Listening, Transcribing], start);
        assert_eq!(window.log(), "compact 300 over Some(4660)", "placed over the app in front, hidden");
        assert_eq!(shown(&cell), Some(BarState { content: Content::Take, stage: BarStage::Press, countdown: None, fading: false, agent: None }));
        // It shows once the webview has measured it, without the focus.
        driver.resize(236.0);
        assert_eq!(window.log(), "compact 300 over Some(4660) | height 236 | show");
        driver.resize(250.0);
        assert!(!driver.running(), "nothing counts down while the take runs");
        // The next bar starts at the last height; a size while hidden is ignored.
        driver.hide(start);
        driver.resize(500.0);
        take(&mut driver, &[Listening], start);
        assert!(window.log().ends_with(&format!("height 250 | {BACK} | compact 250 over Some(4660)")), "{}", window.log());
        // A webview that never measures: shown anyway.
        assert!(!driver.tick(start + SHOW_WAIT / 2));
        driver.tick(start + SHOW_WAIT);
        assert!(window.log().ends_with("compact 250 over Some(4660) | show"));
    }

    #[test]
    fn the_bar_sits_12_px_below_the_top_of_the_work_area_in_its_middle_at_the_monitors_scale() {
        assert_eq!(top_centre(PhysicalPosition::new(0, 0), 1920, 1.0), PhysicalPosition::new(760, 12));
        // A second monitor to the right at 150 %, its taskbar along the top.
        assert_eq!(top_centre(PhysicalPosition::new(1920, 48), 2560, 1.5), PhysicalPosition::new(2900, 66));
        // One to the left of the primary monitor at 125 %.
        assert_eq!(top_centre(PhysicalPosition::new(-1280, 0), 1280, 1.25), PhysicalPosition::new(-890, 15));
    }

    #[test]
    fn the_end_of_the_take_adds_a_5_s_countdown_then_it_fades_and_goes_back_to_its_size_and_place() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Transcribing, Result], start);
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(5_000), false)));
        assert_eq!(shown(&cell).and_then(|bar| bar.countdown).map(|left| left.total_ms), Some(5_000));
        assert!(driver.running());
        // Told once a second, as the whole seconds left change.
        assert!(!driver.tick(start + Duration::from_millis(400)));
        assert!(driver.tick(start + Duration::from_millis(1_100)));
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(3_900), false)));
        assert!(driver.tick(start + COUNTDOWN));
        assert_eq!(stage(&cell), Some((BarStage::Done, None, true)), "the fade first");
        assert_eq!(window.log(), UP);
        assert!(!driver.tick(start + COUNTDOWN + FADE / 2));
        assert!(driver.tick(start + COUNTDOWN + FADE));
        assert_eq!(window.log(), format!("{UP} | {BACK}"));
        assert_eq!(shown(&cell), None);
        assert!(!driver.running());
    }

    #[test]
    fn the_pointer_coming_in_stops_the_countdown_for_good_and_keeps_it_compact() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[], start);
        driver.activity(Activity::Pointer, start);
        driver.changed(Listening, Result, NOTEPAD, start);
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(5_000), false)), "the pointer during the take stops nothing");
        driver.activity(Activity::Pointer, start + Duration::from_secs(2));
        assert_eq!(stage(&cell), Some((BarStage::Done, None, false)), "no ring");
        assert!(!driver.running());
        driver.tick(start + Duration::from_secs(60));
        assert_eq!(window.log(), UP, "it stays, compact");
    }

    #[test]
    fn hover_only_stops_the_countdown_while_the_pointer_is_over_the_bar() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Result], start);

        driver.activity(Activity::Hover, start);
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(5_000), false)));

        window.pointer_over.store(true, Ordering::SeqCst);
        driver.activity(Activity::Hover, start);
        assert_eq!(stage(&cell), Some((BarStage::Done, None, false)));
    }

    #[test]
    fn a_click_on_a_tab_makes_it_the_normal_window_whose_close_puts_its_old_place_back() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Transcribing, Result], start);
        driver.activity(Activity::Open, start + Duration::from_secs(1));
        assert_eq!(window.log(), format!("{UP} | expand"));
        assert_eq!(shown(&cell), None);
        assert!(!driver.running());
        // From now on the user's window: the next take leaves it be.
        take(&mut driver, &[Listening, Transcribing, Result], start);
        driver.tick(start + Duration::from_secs(60));
        assert_eq!(window.log(), format!("{UP} | expand"));
        driver.hide(start);
        assert_eq!(window.log(), format!("{UP} | expand | hide compact false at Some((300, 200))"));

        // The tray's Show does the same while the bar is up, and nothing otherwise.
        take(&mut driver, &[Listening], start);
        assert!(driver.open(start));
        assert!(window.log().ends_with("compact 300 over Some(4660) | expand"));
        assert!(!driver.open(start));
    }

    #[test]
    fn a_new_press_in_stage_two_goes_back_to_stage_one_and_drops_the_countdown() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Transcribing, Result], start);
        take(&mut driver, &[Listening], start + Duration::from_secs(3));
        assert_eq!(stage(&cell), Some((BarStage::Press, None, false)));
        assert!(!driver.running());
        driver.tick(start + Duration::from_secs(60));
        assert_eq!(window.log(), UP, "shown once, where it is");
        // A press during the fade too.
        driver.changed(Listening, Result, NOTEPAD, start);
        driver.tick(start + COUNTDOWN);
        assert_eq!(stage(&cell), Some((BarStage::Done, None, true)));
        take(&mut driver, &[Listening], start + COUNTDOWN);
        assert_eq!(stage(&cell), Some((BarStage::Press, None, false)));
        driver.tick(start + Duration::from_secs(60));
        assert_eq!(window.log(), UP);
    }

    #[test]
    fn a_window_the_user_opened_is_left_alone() {
        let window = FakeWindow::default();
        window.visible.store(true, Ordering::SeqCst);
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        take(&mut driver, &[Listening, Transcribing, Result], start);
        take(&mut driver, &[Listening, Idle], start);
        take(&mut driver, &[Error], start);
        driver.activity(Activity::Pointer, start);
        driver.activity(Activity::Open, start);
        assert!(!driver.open(start));
        driver.resize(200.0);
        driver.tick(start + Duration::from_secs(60));
        assert_eq!(window.log(), "");
        assert_eq!(shown(&cell), None);
    }

    #[test]
    fn the_pill_shows_hotkey_takes_on_windows_while_it_is_on_and_the_bar_does_otherwise() {
        let mut settings = Settings::default();
        assert!(shows_bar(&settings), "a fresh settings file has the pill off");
        settings.hud_enabled = true;
        assert_eq!(shows_bar(&settings), !cfg!(windows), "no pill off Windows");
    }

    #[test]
    fn a_cancelled_take_and_one_with_nothing_heard_fade_at_once() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Idle], start);
        assert_eq!(stage(&cell), Some((BarStage::Press, None, true)), "the compact card fades, no takes row");
        assert!(driver.tick(start + FADE));
        assert_eq!(window.log(), format!("{UP} | {BACK}"));

        shown_take(&mut driver, &[Transcribing, Idle], start);
        assert_eq!(stage(&cell), Some((BarStage::Press, None, true)));
        assert!(driver.tick(start + FADE));
        assert_eq!(window.log(), format!("{UP} | {BACK} | {UP} | {BACK}"));
    }

    #[test]
    fn a_failed_take_and_a_refused_press_show_the_card_with_the_countdown() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[Transcribing, Error], start);
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(5_000), false)));
        driver.tick(start + COUNTDOWN);
        driver.tick(start + COUNTDOWN + FADE);
        assert_eq!(window.log(), format!("{UP} | {BACK}"));

        // A press that could not start, with the window in the tray: the
        // card says why, and counts down.
        take(&mut driver, &[Error], start);
        driver.tick(start + SHOW_WAIT);
        assert_eq!(stage(&cell), Some((BarStage::Done, Some(5_000 - 150), false)));
        assert_eq!(window.log(), format!("{UP} | {BACK} | {UP}"));
    }

    #[test]
    fn close_hides_the_bar_at_once_and_a_window_it_never_touched_simply() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let start = Instant::now();
        shown_take(&mut driver, &[], start);
        driver.hide(start);
        assert_eq!(window.log(), format!("{UP} | {BACK}"));
        assert_eq!(shown(&cell), None);
        window.visible.store(true, Ordering::SeqCst);
        driver.hide(start);
        assert_eq!(window.log(), format!("{UP} | {BACK} | hide compact false at None"));
    }
}
