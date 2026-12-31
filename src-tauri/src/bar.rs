// SPDX-License-Identifier: MPL-2.0
//! Mini's floating strip is its home window. A take or agent line briefly
//! replaces the menu in place. When Mini was hidden, a temporary strip on
//! the foreground monitor shows without focus and returns to the tray.
//! An unused drawer folds back to the strip without activating the window.
//!
//! [`Driver`] is plain code over [`BarWindow`] with the time passed in, so
//! tests run it with a fake window and their own clock. [`TauriBar`] is the
//! real window; only its show and hide on Windows and the front window's
//! rectangle are `cfg(windows)`.

use crate::{
    dictation::Notify,
    monitors,
    paste::Target,
    settings::{Settings, WindowPosition},
    speak::NoticeKind,
    speech::Caption,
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
/// Horizon Drift default compact bar width (CSS px).
const WIDTH: f64 = 444.0;
/// Horizon Drift Minimal Mode compact bar dimensions (CSS px).
const MINIMAL_WIDTH: f64 = 352.0;
const MINIMAL_HEIGHT: f64 = 32.0;
/// Compact width bounds (CSS px).
const MIN_COMPACT_WIDTH: f64 = 220.0;
const MAX_COMPACT_WIDTH: f64 = 760.0;
/// Compact height bounds (CSS px): 32px Minimal Mode ⇄ 54px Standard (Airy) ⇄ expanded floating sheets + optional Dev Dock (<=860).
const MIN_COMPACT_HEIGHT: f64 = 30.0;
const MAX_COMPACT_HEIGHT: f64 = 860.0;
/// The bar's gap below the top of the work area (CSS px).
const TOP_GAP: f64 = 12.0;
/// Horizon Drift default compact strip height (CSS px, Balanced spacing default).
const STRIP_HEIGHT: f64 = 52.0;

/// What the bar shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    Home,
    Take,
    Agent,
}

/// `press` shows the ongoing activity. `done` holds the final caption.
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
    kind: NoticeKind,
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
    /// Open an expanded section or the search palette.
    Open,
    /// The user opened the strip menu. Keep the window here while they navigate.
    Menu,
    /// Show the persistent strip at the window's current position.
    Compact,
    /// The pointer left an unused drawer. Fold it without taking focus.
    Leave,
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
    /// Resize the compact bar horizontally and vertically while keeping it anchored on-screen.
    fn set_compact_size(&self, width: f64, height: f64);
    fn set_drawer_height(&mut self, height: f64);
    /// The normal window where it is: full size, not on top, focusable, focused.
    fn expand(&mut self);
    /// Keep the strip here until the user hides it, with accessible controls.
    fn show_home(&mut self, activate: bool);
    /// Hidden to the tray, ready to reopen as a strip, at `position` when given. `compact`:
    /// placed by [`BarWindow::place_compact`] and not expanded since.
    fn hide(&mut self, compact: bool, position: Option<PhysicalPosition<i32>>);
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
    /// A deliberately opened strip returns to its menu when a notice expires.
    resident: bool,
    agent: Option<AgentNotice>,
    /// The window's position from before the bar moved it, put back the next
    /// time it hides (also after the bar made it the normal window).
    saved: Option<PhysicalPosition<i32>>,
    /// The compact width the webview last requested (CSS px).
    width: f64,
    /// The compact height the webview last measured (CSS px).
    height: f64,
    /// Placed but not shown yet: shown at the webview's first size, or then.
    unshown: Option<Instant>,
    /// True after closing/fading to the system tray until explicitly summoned or woken,
    /// preventing delayed WebView2 `pointerleave` / `drawer` resizes from resurrecting a hidden window.
    hidden_to_tray: bool,
    /// What was last published, to the whole second.
    shown: Option<(Content, BarStage, bool, Option<u64>)>,
}

impl<W: BarWindow> Driver<W> {
    pub fn new(window: W, cell: BarCell) -> Self {
        Self {
            window,
            cell,
            showing: None,
            resident: false,
            agent: None,
            saved: None,
            width: WIDTH,
            height: STRIP_HEIGHT,
            unshown: None,
            hidden_to_tray: false,
            shown: None,
        }
    }

    fn home(&mut self, phase: DictationPhase) {
        self.hidden_to_tray = false;
        self.resident = true;
        self.saved = None;
        self.unshown = None;
        self.agent = None;
        let active = matches!(phase, DictationPhase::Listening | DictationPhase::Transcribing);
        self.showing = Some((if active { Content::Take } else { Content::Home }, Stage::Press));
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
            Idle if matches!(self.showing, Some((Content::Take, _))) => self.fade(now),
            Idle => {}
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
            None if !self.hidden_to_tray && self.window.is_visible() => {}
            None => {
                self.hidden_to_tray = false;
                if self.saved.is_none() {
                    self.saved = self.window.position();
                }
                self.window.place_compact(front, self.height);
                self.showing = Some((Content::Take, Stage::Press));
                self.unshown = Some(now + SHOW_WAIT);
            }
        }
    }

    fn caption(&mut self, caption: Caption<'_>, generation: u64, front: Option<Target>, now: Instant) {
        let Caption::Playing { text, duration_ms, kind } = caption else {
            if matches!(self.showing, Some((Content::Agent, Stage::Press)))
                && self.agent.as_ref().is_some_and(|agent| agent.generation == generation)
            {
                if matches!(caption, Caption::Finished { played: true }) {
                    self.showing = Some((Content::Agent, Stage::Done { ends: Some(now + COUNTDOWN) }));
                    self.publish(now);
                } else {
                    self.dismiss(now);
                }
            }
            return;
        };
        match self.showing {
            Some((Content::Take, _)) => return,
            None if !self.hidden_to_tray && self.window.is_visible() => return,
            None => {
                self.hidden_to_tray = false;
                if self.saved.is_none() {
                    self.saved = self.window.position();
                }
                self.window.place_compact(front, STRIP_HEIGHT);
                self.unshown = Some(now + SHOW_WAIT);
            }
            Some((Content::Home | Content::Agent, _)) => {}
        }

        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = collapsed.chars();
        let mut text: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            text.push('…');
        }
        self.agent = Some(AgentNotice { text, duration_ms, kind, generation });
        self.showing = Some((Content::Agent, Stage::Press));
        self.publish(now);
    }

    fn clear_agent(&mut self, generation: u64, now: Instant) {
        if self.agent.as_ref().is_some_and(|agent| agent.generation != generation) {
            self.dismiss(now);
        }
    }

    /// Immediately clears any active spoken agent caption and returns a resident
    /// bar from `'agent'` back to `'home'` (or hides a temporary strip).
    pub fn stop_agent(&mut self, now: Instant) {
        if matches!(self.showing, Some((Content::Agent, _))) {
            self.dismiss(now);
        } else if self.agent.is_some() {
            self.agent = None;
            self.publish(now);
        }
    }

    fn ended(&mut self, now: Instant) {
        if let Some((Content::Take, stage)) = &mut self.showing {
            *stage = Stage::Done { ends: Some(now + COUNTDOWN) };
        }
    }

    fn fade(&mut self, now: Instant) {
        if self.resident {
            self.home(DictationPhase::Idle);
            return;
        }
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
                if self.resident || *content != Content::Take || !matches!(stage, Stage::Done { ends: Some(_) }) {
                    return;
                }
                if activity == Activity::Hover && !self.window.pointer_over() {
                    return;
                }
                *stage = Stage::Done { ends: None };
            }
            Activity::Open => {
                self.hidden_to_tray = false;
                self.window.expand();
                self.resident = false;
                self.showing = None;
                self.agent = None;
                self.unshown = None;
            }
            Activity::Menu if !self.resident => {
                self.hidden_to_tray = false;
                self.resident = true;
                self.saved = None;
                self.unshown = None;
                if matches!(stage, Stage::Fading { .. }) {
                    self.home(DictationPhase::Idle);
                } else if matches!(stage, Stage::Done { ends: None }) {
                    *stage = Stage::Done { ends: Some(now + COUNTDOWN) };
                }
                self.window.show_home(true);
            }
            Activity::Menu => {}
            Activity::Compact | Activity::Leave => return, // compact() also needs the current take phase.
        }
        self.publish(now);
    }

    fn compact(&mut self, phase: DictationPhase, now: Instant) {
        self.home(phase);
        self.window.show_home(true);
        self.publish(now);
    }

    /// Summon Mini directly into its compact floating bar without ever
    /// expanding the tall drawer. Works whether hidden, already compact, or
    /// currently expanded into the drawer.
    pub fn summon_compact(&mut self, phase: DictationPhase, activate: bool, now: Instant) {
        self.home(phase);
        self.window.show_home(activate);
        self.publish(now);
    }

    fn leave(&mut self, phase: DictationPhase, now: Instant) {
        // A delayed pointer exit must never reopen a hidden window or replace a newer notice.
        if !self.hidden_to_tray && self.showing.is_none() && self.window.is_visible() {
            self.home(phase);
            self.window.show_home(false);
            self.publish(now);
        }
    }

    /// The tray (or a second launch) asks for the window: a bar becomes the
    /// normal window in place. False when the bar is not showing.
    #[cfg_attr(not(test), allow(dead_code))]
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
        self.height = height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT);
        self.window.set_height(self.height);
        self.reveal();
    }

    /// The webview requested an explicit Concept C compact width and height (CSS px).
    pub fn resize_size(&mut self, width: f64, height: f64) {
        if self.showing.is_none() || !width.is_finite() || !height.is_finite() {
            return;
        }
        self.width = width.clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH);
        self.height = height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT);
        self.window.set_compact_size(self.width, self.height);
        self.reveal();
    }

    fn resize_drawer(&mut self, height: f64) {
        if height.is_finite()
            && !self.hidden_to_tray
            && self.showing.is_none()
            && self.window.is_visible()
        {
            self.window.set_drawer_height(height.max(STRIP_HEIGHT));
        }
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
        self.hidden_to_tray = true;
        self.resident = false;
        self.agent = None;
        self.unshown = None;
        self.window.hide(compact, self.saved.take());
        self.publish(now);
    }

    fn dismiss(&mut self, now: Instant) {
        if self.resident {
            self.home(DictationPhase::Idle);
            self.publish(now);
        } else {
            self.hide(now);
        }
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
                self.hidden_to_tray = true;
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
        let shown = state.as_ref().map(|bar| (bar.content, bar.stage, bar.fading, bar.countdown.map(|left| left.left_ms.div_ceil(1000))));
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

/// Clamps compact sheet height (CSS px) against the active monitor's logical
/// work area minus top/bottom gaps so small high-DPI displays (e.g. 720p@200%)
/// never push Controls off-screen.
pub(crate) fn clamp_compact_height_to_work_area(
    requested_height: f64,
    work_area_physical_height: u32,
    scale: f64,
) -> f64 {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let logical_work_height = f64::from(work_area_physical_height) / safe_scale;
    let max_fit = (logical_work_height - TOP_GAP * 2.0)
        .floor()
        .max(MIN_COMPACT_HEIGHT);
    let upper = MAX_COMPACT_HEIGHT.min(max_fit);
    requested_height.clamp(MIN_COMPACT_HEIGHT, upper)
}

/// Clamps compact sheet width (CSS px) against the active monitor's logical
/// work area width.
pub(crate) fn clamp_compact_width_to_work_area(
    requested_width: f64,
    work_area_physical_width: u32,
    scale: f64,
) -> f64 {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let logical_work_width = f64::from(work_area_physical_width) / safe_scale;
    let max_fit = logical_work_width.floor().max(MIN_COMPACT_WIDTH);
    let upper = MAX_COMPACT_WIDTH.min(max_fit);
    requested_width.clamp(MIN_COMPACT_WIDTH, upper)
}

/// User's chosen desktop anchor (outer physical position + logical CSS size when placed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct UserAnchor {
    pub pos: PhysicalPosition<i32>,
    pub width: f64,
    pub height: f64,
}

impl UserAnchor {
    fn to_window_position(self) -> WindowPosition {
        WindowPosition {
            x: self.pos.x,
            y: self.pos.y,
            width: self.width.round().clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH) as u32,
            height: self.height.round().clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT) as u32,
        }
    }
}

/// Lock-isolated position state shared between `Bar`, `TauriBar`, and `WindowEvent::Moved`.
/// Kept strictly separate from `Bar::driver` so `WindowEvent::Moved` on the event-loop thread
/// never locks `driver` or queries native windows.
pub(crate) struct PositionTracker {
    anchor: Option<UserAnchor>,
    current_size: (f64, f64),
    programmatic: Option<(PhysicalPosition<i32>, Instant)>,
    save_seq: u64,
    last_saved: Option<WindowPosition>,
}

impl PositionTracker {
    pub(crate) fn new(initial_anchor: Option<UserAnchor>, initial_size: (f64, f64)) -> Self {
        let last_saved = initial_anchor.map(UserAnchor::to_window_position);
        Self {
            anchor: initial_anchor,
            current_size: initial_size,
            programmatic: None,
            save_seq: 0,
            last_saved,
        }
    }

    pub(crate) fn record_programmatic(&mut self, pos: PhysicalPosition<i32>, now: Instant) {
        self.programmatic = Some((pos, now + Duration::from_millis(650)));
    }

    /// Processes a native `WindowEvent::Moved`. Ignores Windows minimized sentinel coordinates
    /// (`-32000`) and matches against our own recent programmatic moves so only genuine user
    /// drags update the persistent desktop anchor.
    pub(crate) fn on_moved(&mut self, pos: PhysicalPosition<i32>, now: Instant) -> Option<u64> {
        // Windows emits WM_MOVE(-32000, -32000) when minimizing/hiding windows.
        if pos.x <= -30_000 || pos.y <= -30_000 {
            return None;
        }
        if let Some((target, expires)) = self.programmatic {
            if now <= expires && pos.x.abs_diff(target.x) <= 2 && pos.y.abs_diff(target.y) <= 2 {
                self.programmatic = None;
                return None;
            }
            if now > expires {
                self.programmatic = None;
            }
        }
        let next = UserAnchor { pos, width: self.current_size.0, height: self.current_size.1 };
        if self.anchor.is_some_and(|prev| {
            prev.pos == next.pos
                && (prev.width - next.width).abs() < 0.5
                && (prev.height - next.height).abs() < 0.5
        }) {
            return None;
        }
        self.anchor = Some(next);
        self.save_seq = self.save_seq.wrapping_add(1);
        Some(self.save_seq)
    }

    pub(crate) fn pending_save(&self) -> Option<WindowPosition> {
        let wp = self.anchor?.to_window_position();
        (self.last_saved != Some(wp)).then_some(wp)
    }

    pub(crate) fn mark_saved(&mut self, wp: WindowPosition) {
        self.last_saved = Some(wp);
    }
}

/// Computes the zero-drift outer physical position for resizing to `(new_w, new_h)` CSS px
/// relative to the user's saved `anchor`:
/// - Left-edge placement (within 40 CSS px of work area left) stays left-anchored.
/// - Right-edge placement (within 40 CSS px of work area right) stays right-anchored.
/// - Free interior placement stays centered around the anchor's exact horizontal midpoint,
///   so even temporary edge clamping while wider returns to the exact pixel when collapsing.
/// - Vertical lower-half placement stays bottom-anchored; upper-half stays top-anchored.
pub(crate) fn anchored_resize_position(
    anchor: UserAnchor,
    new_w: f64,
    new_h: f64,
    area_origin: PhysicalPosition<i32>,
    area_width: u32,
    area_height: u32,
    scale: f64,
) -> PhysicalPosition<i32> {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let anchor_pw = (anchor.width * safe_scale).round() as i32;
    let new_pw = (new_w * safe_scale).round() as i32;
    let anchor_ph = (anchor.height * safe_scale).round() as i32;
    let new_ph = (new_h * safe_scale).round() as i32;

    let edge_snap = (40.0 * safe_scale).round() as i32;
    let area_right = area_origin.x + area_width as i32;
    let dist_left = anchor.pos.x - area_origin.x;
    let dist_right = area_right - (anchor.pos.x + anchor_pw);

    let desired_x = if dist_left <= edge_snap {
        anchor.pos.x
    } else if dist_right <= edge_snap {
        anchor.pos.x + anchor_pw - new_pw
    } else {
        (f64::from(anchor.pos.x) + (anchor.width - new_w) * safe_scale / 2.0).round() as i32
    };
    let max_x = area_origin.x + (area_width as i32 - new_pw).max(0);
    let x = desired_x.clamp(area_origin.x, max_x);

    let bar_mid_y = f64::from(anchor.pos.y) + f64::from(anchor_ph) / 2.0;
    let area_mid_y = f64::from(area_origin.y) + f64::from(area_height) / 2.0;
    let desired_y = if bar_mid_y >= area_mid_y {
        anchor.pos.y + anchor_ph - new_ph
    } else {
        anchor.pos.y
    };
    let max_y = area_origin.y + (area_height as i32 - new_ph).max(0);
    let y = desired_y.clamp(area_origin.y, max_y);

    PhysicalPosition::new(x, y)
}

/// Validates and clamps a persisted `WindowPosition` against currently connected monitor
/// work areas `(origin, width, height, scale)`, picking the monitor containing or closest
/// to the saved midpoint so Mini restores accurately on multi-monitor rigs and never
/// strands off-screen when a display is disconnected.
pub(crate) fn clamp_saved_position(
    saved: WindowPosition,
    monitors: &[(PhysicalPosition<i32>, u32, u32, f64)],
) -> Option<(PhysicalPosition<i32>, usize)> {
    if monitors.is_empty() {
        return None;
    }
    let best_idx = monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, (origin, w, h, scale))| {
            let safe_scale = if scale.is_finite() && *scale > 0.0 { *scale } else { 1.0 };
            let pw = (f64::from(saved.width) * safe_scale).round() as i32;
            let ph = (f64::from(saved.height) * safe_scale).round() as i32;
            let cx = i64::from(saved.x) + i64::from(pw) / 2;
            let cy = i64::from(saved.y) + i64::from(ph) / 2;
            let min_x = i64::from(origin.x);
            let max_x = i64::from(origin.x) + i64::from(*w);
            let min_y = i64::from(origin.y);
            let max_y = i64::from(origin.y) + i64::from(*h);
            let dx = if cx < min_x { min_x - cx } else if cx > max_x { cx - max_x } else { 0 };
            let dy = if cy < min_y { min_y - cy } else if cy > max_y { cy - max_y } else { 0 };
            dx * dx + dy * dy
        })
        .map(|(idx, _)| idx)?;

    let (origin, w, h, scale) = monitors[best_idx];
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pw = (f64::from(saved.width) * safe_scale).round() as i32;
    let ph = (f64::from(saved.height) * safe_scale).round() as i32;
    let max_x = origin.x + (w as i32 - pw).max(0);
    let max_y = origin.y + (h as i32 - ph).max(0);
    Some((
        PhysicalPosition::new(saved.x.clamp(origin.x, max_x), saved.y.clamp(origin.y, max_y)),
        best_idx,
    ))
}

/// Which horizontal edge stays anchored in place during a user side-edge drag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HorizontalAnchor {
    /// Right handle dragged: left edge stays pinned.
    Left,
    /// Left handle dragged: right edge stays pinned.
    Right,
}

impl HorizontalAnchor {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "right" => Self::Right,
            _ => Self::Left,
        }
    }
}

/// Computes the exact outer physical position and clamped logical `(width, height)` for an
/// edge-anchored horizontal resize drag so the opposite edge never jitters or drifts.
#[allow(clippy::too_many_arguments)]
pub(crate) fn horizontal_resize_rect(
    current: PhysicalPosition<i32>,
    old_w: f64,
    requested_w: f64,
    requested_h: f64,
    anchor: HorizontalAnchor,
    area_origin: PhysicalPosition<i32>,
    area_width: u32,
    area_height: u32,
    scale: f64,
) -> (PhysicalPosition<i32>, f64, f64) {
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let h = clamp_compact_height_to_work_area(requested_h, area_height, safe_scale);
    let area_right = area_origin.x + area_width as i32;
    let old_pw = (old_w * safe_scale).round() as i32;

    let (x, w) = match anchor {
        HorizontalAnchor::Left => {
            let max_room = ((area_right - current.x).max(0) as f64 / safe_scale).floor();
            let upper = clamp_compact_width_to_work_area(MAX_COMPACT_WIDTH, area_width, safe_scale)
                .min(max_room.max(MIN_COMPACT_WIDTH));
            let w = requested_w.clamp(MIN_COMPACT_WIDTH, upper.max(MIN_COMPACT_WIDTH));
            let new_pw = (w * safe_scale).round() as i32;
            let max_x = area_origin.x + (area_width as i32 - new_pw).max(0);
            (current.x.clamp(area_origin.x, max_x), w)
        }
        HorizontalAnchor::Right => {
            let right_edge = (current.x + old_pw).clamp(area_origin.x, area_right);
            let max_room = ((right_edge - area_origin.x).max(0) as f64 / safe_scale).floor();
            let upper = clamp_compact_width_to_work_area(MAX_COMPACT_WIDTH, area_width, safe_scale)
                .min(max_room.max(MIN_COMPACT_WIDTH));
            let w = requested_w.clamp(MIN_COMPACT_WIDTH, upper.max(MIN_COMPACT_WIDTH));
            let new_pw = (w * safe_scale).round() as i32;
            let max_x = area_origin.x + (area_width as i32 - new_pw).max(0);
            let x = (right_edge - new_pw).clamp(area_origin.x, max_x);
            (x, w)
        }
    };

    let new_ph = (h * safe_scale).round() as i32;
    let max_y = area_origin.y + (area_height as i32 - new_ph).max(0);
    let y = current.y.clamp(area_origin.y, max_y);
    (PhysicalPosition::new(x, y), w, h)
}

/// Computes the new outer physical position when the compact bar resizes from
/// `(old_w, old_h)` to `(new_w, new_h)` CSS px at `scale`:
/// - Keeps the pill centered around its horizontal midpoint (clamped to work area).
/// - Anchors the bottom edge when the bar sits in the lower half of the monitor
///   (so upward expansion never clips off the bottom), and the top edge otherwise.
pub(crate) fn compact_resize_position(
    current: PhysicalPosition<i32>,
    old_w: f64,
    old_h: f64,
    new_w: f64,
    new_h: f64,
    area_origin: PhysicalPosition<i32>,
    area_width: u32,
    area_height: u32,
    scale: f64,
) -> PhysicalPosition<i32> {
    let new_pw = (new_w * scale).round() as i32;
    let old_ph = (old_h * scale).round() as i32;
    let new_ph = (new_h * scale).round() as i32;

    let desired_x = (f64::from(current.x) + (old_w - new_w) * scale / 2.0).round() as i32;
    let max_x = area_origin.x + (area_width as i32 - new_pw).max(0);
    let x = desired_x.clamp(area_origin.x, max_x);

    let bar_mid_y = f64::from(current.y) + f64::from(old_ph) / 2.0;
    let area_mid_y = f64::from(area_origin.y) + f64::from(area_height) / 2.0;
    let desired_y = if bar_mid_y >= area_mid_y {
        current.y + old_ph - new_ph
    } else {
        current.y
    };
    let max_y = area_origin.y + (area_height as i32 - new_ph).max(0);
    let y = desired_y.clamp(area_origin.y, max_y);

    PhysicalPosition::new(x, y)
}

/// The driver and its countdown, one per process. Never lock it on the
/// event-loop thread: a window query inside waits for that thread.
pub struct Bar {
    driver: Mutex<Driver<TauriBar>>,
    /// A ticker thread runs; read and written under `driver`'s lock only.
    ticking: AtomicBool,
    /// Persistent desktop position tracker (separate lock, safe on event-loop thread).
    tracker: Arc<Mutex<PositionTracker>>,
}

impl Bar {
    pub fn new(
        window: WebviewWindow,
        cell: BarCell,
        start_hidden: bool,
        saved_position: Option<WindowPosition>,
        saved_bar_width: Option<u32>,
        minimal_mode: bool,
    ) -> Self {
        #[cfg(target_os = "linux")]
        {
            // GTK gives a non-resizable WebKit window a 200 px natural height.
            // Equal size limits keep the smaller strip fixed at its real height.
            let _ = window.set_resizable(true);
            size_window(&window, STRIP_HEIGHT);
        }
        let monitors = collect_monitor_areas(&window);
        let (default_w, default_h) = default_compact_size(minimal_mode);
        let preferred_w = saved_bar_width
            .map(|w| f64::from(w).clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH))
            .unwrap_or(default_w);
        let initial_anchor = saved_position.and_then(|saved| {
            let effective_saved = WindowPosition {
                width: saved_bar_width.unwrap_or(saved.width),
                ..saved
            };
            let (clamped, _) = clamp_saved_position(effective_saved, &monitors)?;
            Some(UserAnchor {
                pos: clamped,
                width: f64::from(effective_saved.width).clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH),
                height: f64::from(saved.height).clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT),
            })
        });
        let initial_size = initial_anchor
            .map(|a| (a.width, a.height))
            .unwrap_or((preferred_w, default_h));
        let tracker = Arc::new(Mutex::new(PositionTracker::new(initial_anchor, initial_size)));
        if let Some(anchor) = initial_anchor {
            lock(&tracker).record_programmatic(anchor.pos, Instant::now());
            size_window_wh(&window, anchor.width, anchor.height);
            let _ = window.set_position(anchor.pos);
            size_window_wh(&window, anchor.width, anchor.height);
            let _ = window.set_position(anchor.pos);
        } else if let Some((origin, area_w, _, scale)) = monitors.first().copied() {
            let width_px = (initial_size.0 * scale).round() as i32;
            let gap = (TOP_GAP * scale).round() as i32;
            let at = PhysicalPosition::new(origin.x + (area_w as i32 - width_px) / 2, origin.y + gap);
            lock(&tracker).record_programmatic(at, Instant::now());
            size_window_wh(&window, initial_size.0, initial_size.1);
            let _ = window.set_position(at);
        }
        let window = TauriBar {
            window,
            off_taskbar: AtomicBool::new(false),
            expansion: None,
            compact_size: Mutex::new(initial_size),
            tracker: Arc::clone(&tracker),
        };
        let mut driver = Driver::new(window, cell);
        driver.width = initial_size.0;
        driver.height = initial_size.1;
        if !start_hidden {
            driver.home(DictationPhase::Idle);
            driver.publish(Instant::now());
        }
        Self { driver: Mutex::new(driver), ticking: AtomicBool::new(false), tracker }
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
    let wake_hidden = shows_bar(&app.state::<MiniHost>().current_settings());
    let resident = app.try_state::<Bar>().is_some_and(|bar| lock(&bar.driver).resident);
    let notify = if wake_hidden || resident { notify } else { crate::pill::follow(app, notify) };
    track_take(app, front, notify, wake_hidden)
}

/// A window-initiated take updates an open strip without waking a hidden Mini.
pub fn track_take(app: &AppHandle, front: Option<Target>, notify: Notify, wake_hidden: bool) -> Notify {
    let app = app.clone();
    let was = Mutex::new(DictationPhase::Idle);
    Arc::new(move || {
        let phase = app.state::<MiniHost>().dictation.view().phase;
        {
            let mut was = lock(&was);
            if *was != phase {
                let from = *was;
                if let Some(bar) = app.try_state::<Bar>() {
                    bar.with(&app, |driver, now| {
                        if wake_hidden || driver.resident {
                            driver.changed(from, phase, front, now);
                        }
                    });
                }
                *was = phase;
            }
        }
        notify();
    })
}

/// Captions follow actual playback. Active takes and their results get priority.
pub fn agent_caption(app: &AppHandle, caption: Caption<'_>, generation: u64) {
    if let Some(bar) = app.try_state::<Bar>() {
        let host = app.state::<MiniHost>();
        bar.with(app, |driver, now| {
            if generation == host.activity.agent_generation()
                && (matches!(caption, Caption::Finished { .. })
                    || ((driver.resident || shows_bar(&host.current_settings())) && !host.dictation.is_busy()))
            {
                driver.caption(caption, generation, crate::paste::foreground(), now);
            }
        });
        emit(app);
    }
}

pub fn clear_agent(app: &AppHandle) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| driver.clear_agent(app.state::<MiniHost>().activity.agent_generation(), now));
    }
}

pub fn stop_agent(app: &AppHandle) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| driver.stop_agent(now));
    }
}

/// `mini_bar_activity`.
pub fn activity(app: &AppHandle, activity: Activity) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| {
            match activity {
                Activity::Compact => driver.compact(app.state::<MiniHost>().dictation.view().phase, now),
                Activity::Leave => driver.leave(app.state::<MiniHost>().dictation.view().phase, now),
                _ => driver.activity(activity, now),
            }
        });
        emit(app);
    }
}

/// `mini_bar_size` (height-only or drawer resize).
pub fn resize(app: &AppHandle, height: f64, drawer: bool) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, _| {
            if drawer { driver.resize_drawer(height) } else { driver.resize(height) }
        });
    }
}

/// `mini_bar_size` with explicit Concept C compact width and height (CSS px).
pub fn set_size(app: &AppHandle, width: f64, height: f64) {
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, _| driver.resize_size(width, height));
    }
}

/// Edge-anchored live horizontal drag-resize (`anchor`: left edge pinned when dragging right handle,
/// right edge pinned when dragging left handle). When `commit` is true, atomically saves the chosen
/// bar width and updated desktop anchor to `settings.json`.
pub fn horizontal_resize(
    app: &AppHandle,
    width: f64,
    height: f64,
    anchor: HorizontalAnchor,
    commit: bool,
) -> Option<(u32, Option<WindowPosition>)> {
    let bar = app.try_state::<Bar>()?;
    if !width.is_finite() || !height.is_finite() {
        return None;
    }
    let result = bar.with(app, |driver, now| {
        let current = driver.window.position()?;
        let monitor = monitors::of_window(&driver.window.window);
        let old_w = lock(&driver.window.compact_size).0;
        let (next_pos, clamped_w, clamped_h, scale) = match &monitor {
            Some(display) => {
                let area = display.work_area();
                let scale = display.scale_factor();
                let (pos, w, h) = horizontal_resize_rect(
                    current,
                    old_w,
                    width,
                    height,
                    anchor,
                    area.position,
                    area.size.width,
                    area.size.height,
                    scale,
                );
                (pos, w, h, scale)
            }
            None => (
                current,
                width.clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH),
                height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT),
                1.0,
            ),
        };
        driver.width = clamped_w;
        driver.height = clamped_h;
        *lock(&driver.window.compact_size) = (clamped_w, clamped_h);
        let new_anchor = UserAnchor { pos: next_pos, width: clamped_w, height: clamped_h };
        let wp = new_anchor.to_window_position();
        {
            let mut tracker = lock(&bar.tracker);
            tracker.current_size = (clamped_w, clamped_h);
            tracker.anchor = Some(new_anchor);
            tracker.record_programmatic(next_pos, now);
            if commit {
                tracker.mark_saved(wp);
            }
        }
        #[cfg(windows)]
        {
            if let Ok(raw_hwnd) = driver.window.window.hwnd() {
                let hwnd_val = raw_hwnd.0 as isize;
                let phys_w = (clamped_w * scale).round().max(1.0) as i32;
                let phys_h = (clamped_h * scale).round().max(1.0) as i32;
                let _ = driver.window.window.run_on_main_thread(move || {
                    use windows::Win32::{
                        Foundation::HWND,
                        UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
                    };
                    let _ = unsafe {
                        SetWindowPos(
                            HWND(hwnd_val as *mut _),
                            None,
                            next_pos.x,
                            next_pos.y,
                            phys_w,
                            phys_h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                });
                return Some((clamped_w.round() as u32, Some(wp)));
            }
        }
        let _ = scale;
        size_window_wh(&driver.window.window, clamped_w, clamped_h);
        if current != next_pos {
            let _ = driver.window.window.set_position(next_pos);
        }
        Some((clamped_w.round() as u32, Some(wp)))
    });
    if commit {
        if let Some((saved_w, saved_wp)) = result {
            let _ = app.state::<MiniHost>().set_bar_width_and_position(Some(saved_w), saved_wp);
        }
    }
    result
}

/// Summon Mini directly into its compact floating bar without ever expanding
/// the tall drawer (used by Ctrl+Alt+W Wingsuit and Ctrl+Alt+K Search).
pub fn summon_compact(app: &AppHandle, activate: bool) {
    if let Some(bar) = app.try_state::<Bar>() {
        let phase = app.state::<MiniHost>().dictation.view().phase;
        bar.with(app, |driver, now| driver.summon_compact(phase, activate, now));
        emit(app);
    }
}

/// Tray Show reopens a hidden Mini as a strip, or expands a visible strip.
#[allow(dead_code)]
pub fn open(app: &AppHandle) -> bool {
    let opened = app.try_state::<Bar>().is_some_and(|bar| bar.with(app, |driver, now| {
        if driver.open(now) {
            return true;
        }
        if driver.window.is_visible() {
            return false;
        }
        driver.compact(app.state::<MiniHost>().dictation.view().phase, now);
        true
    }));
    if opened {
        emit(app);
    }
    opened
}

/// Records a native window move from `WindowEvent::Moved` on the main window.
/// Lock-safe on the event-loop thread; debounces atomic settings persistence to disk.
pub fn on_window_moved(app: &AppHandle, pos: PhysicalPosition<i32>) {
    let Some(bar) = app.try_state::<Bar>() else { return };
    let seq = lock(&bar.tracker).on_moved(pos, Instant::now());
    let Some(seq) = seq else { return };
    let app = app.clone();
    let tracker = Arc::clone(&bar.tracker);
    let _ = thread::Builder::new().name("mini-save-pos".into()).spawn(move || {
        thread::sleep(Duration::from_millis(350));
        let wp = {
            let guard = lock(&tracker);
            if guard.save_seq != seq {
                return;
            }
            guard.pending_save()
        };
        if let Some(wp) = wp {
            if app.state::<MiniHost>().set_window_position(Some(wp)).is_ok() {
                lock(&tracker).mark_saved(wp);
            }
        }
    });
}

/// Immediately flushes any pending user-dragged desktop position to `settings.json`.
pub fn flush_saved_position(app: &AppHandle) {
    let Some(bar) = app.try_state::<Bar>() else { return };
    let wp = lock(&bar.tracker).pending_save();
    if let Some(wp) = wp {
        if app.state::<MiniHost>().set_window_position(Some(wp)).is_ok() {
            lock(&bar.tracker).mark_saved(wp);
        }
    }
}

/// Default compact bar `(width, height)` in CSS px (`352 × 32` in Minimal Mode, `408 × 48` standard).
pub(crate) fn default_compact_size(minimal_mode: bool) -> (f64, f64) {
    if minimal_mode {
        (MINIMAL_WIDTH, MINIMAL_HEIGHT)
    } else {
        (WIDTH, STRIP_HEIGHT)
    }
}

/// Updates the remembered anchor width when the user changes `barWidth` via Settings.
pub fn sync_saved_width(app: &AppHandle, width: Option<u32>, minimal_mode: bool) {
    let Some(bar) = app.try_state::<Bar>() else { return };
    let target_w = width
        .map(|w| f64::from(w).clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH))
        .unwrap_or_else(|| default_compact_size(minimal_mode).0);
    let mut tracker = lock(&bar.tracker);
    if let Some(anchor) = tracker.anchor.as_mut() {
        anchor.width = target_w;
    }
    tracker.current_size.0 = target_w;
}

/// Clears any remembered desktop position and smoothly re-centers Mini at the
/// top-center of the primary monitor (preserving any user-chosen bar width).
pub fn reset_position(app: &AppHandle) -> Result<(), String> {
    let settings = app.state::<MiniHost>().current_settings();
    let (default_w, target_h) = default_compact_size(settings.minimal_mode);
    let target_w = settings
        .bar_width
        .map(|w| f64::from(w).clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH))
        .unwrap_or(default_w);
    app.state::<MiniHost>().set_window_position(None)?;
    if let Some(bar) = app.try_state::<Bar>() {
        bar.with(app, |driver, now| {
            driver.width = target_w;
            driver.height = target_h;
            *lock(&driver.window.compact_size) = (target_w, target_h);
            let monitors = collect_monitor_areas(&driver.window.window);
            let mut tracker = lock(&bar.tracker);
            tracker.anchor = None;
            tracker.last_saved = None;
            tracker.current_size = (target_w, target_h);
            if let Some((origin, area_w, _, scale)) = monitors.first().copied() {
                let width_px = (target_w * scale).round() as i32;
                let gap = (TOP_GAP * scale).round() as i32;
                let at = PhysicalPosition::new(origin.x + (area_w as i32 - width_px) / 2, origin.y + gap);
                tracker.record_programmatic(at, now);
                drop(tracker);
                size_window_wh(&driver.window.window, target_w, target_h);
                let _ = driver.window.window.set_position(at);
                size_window_wh(&driver.window.window, target_w, target_h);
                let _ = driver.window.window.set_position(at);
            }
        });
    }
    emit(app);
    Ok(())
}

/// Close: the window goes to the tray, with what the bar changed undone.
pub fn hide(app: &AppHandle) {
    flush_saved_position(app);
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

fn collect_monitor_areas(window: &WebviewWindow) -> Vec<(PhysicalPosition<i32>, u32, u32, f64)> {
    let mut found = monitors::all(window.app_handle());
    if found.is_empty() {
        found.extend(monitors::primary(window.app_handle()));
    }
    found
        .iter()
        .map(|m| {
            let area = m.work_area();
            (area.position, area.size.width, area.size.height, m.scale_factor())
        })
        .collect()
}

/// Mini's main window as the bar.
pub struct TauriBar {
    window: WebviewWindow,
    /// The bar took the window's taskbar button away.
    off_taskbar: AtomicBool,
    expansion: Option<ExpansionPosition>,
    /// Last applied compact logical size `(width, height)` for midpoint-centered morphing.
    compact_size: Mutex<(f64, f64)>,
    tracker: Arc<Mutex<PositionTracker>>,
}

/// Saved only when an expanded panel had to move to fit the work area.
struct ExpansionPosition {
    strip: PhysicalPosition<i32>,
    panel: PhysicalPosition<i32>,
}

impl TauriBar {
    fn take_strip_position(&mut self) -> Option<PhysicalPosition<i32>> {
        let expansion = self.expansion.take()?;
        let current = self.position()?;
        // A deliberate move of the expanded panel also moves the strip.
        let stayed = current.x.abs_diff(expansion.panel.x) <= 1
            && current.y.abs_diff(expansion.panel.y) <= 1;
        stayed.then_some(expansion.strip)
    }

    /// Only gives back a button it took: on Windows a hidden window given
    /// one would show it.
    fn skip_taskbar(&self, skip: bool) {
        if self.off_taskbar.swap(skip, Ordering::SeqCst) != skip {
            let _ = self.window.set_skip_taskbar(skip);
        }
    }
}

fn size_window_wh(window: &WebviewWindow, width: f64, height: f64) {
    #[cfg(target_os = "linux")]
    {
        let width_unit = Some(tauri::LogicalUnit(width).into());
        let height_unit = Some(tauri::LogicalUnit(height).into());
        let _ = window.set_size_constraints(tauri::WindowSizeConstraints {
            min_width: width_unit, max_width: width_unit, min_height: height_unit, max_height: height_unit,
        });
    }
    let _ = window.set_size(LogicalSize::new(width, height));
}

fn size_window(window: &WebviewWindow, height: f64) {
    size_window_wh(window, WIDTH, height);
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
        let _ = window.set_focusable(false);
        let _ = window.set_always_on_top(true);
        // Elsewhere a hint the window takes when shown; Windows drops a
        // shown window's button (`show_inactive`).
        if !cfg!(windows) {
            self.skip_taskbar(true);
        }
        let saved_anchor = lock(&self.tracker).anchor;
        if let Some(anchor) = saved_anchor {
            let monitors = collect_monitor_areas(window);
            let (width, height, at) = if let Some((clamped, idx)) =
                clamp_saved_position(anchor.to_window_position(), &monitors)
            {
                let (origin, area_w, area_h, scale) = monitors[idx];
                let w = clamp_compact_width_to_work_area(anchor.width, area_w, scale);
                let h = clamp_compact_height_to_work_area(height, area_h, scale);
                let effective = UserAnchor { pos: clamped, width: anchor.width, height: anchor.height };
                let at = anchored_resize_position(effective, w, h, origin, area_w, area_h, scale);
                (w, h, Some(at))
            } else {
                (
                    anchor.width.clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH),
                    height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT),
                    Some(anchor.pos),
                )
            };
            *lock(&self.compact_size) = (width, height);
            {
                let mut tracker = lock(&self.tracker);
                tracker.current_size = (width, height);
                if let Some(pos) = at {
                    tracker.record_programmatic(pos, Instant::now());
                }
            }
            size_window_wh(window, width, height);
            if let Some(pos) = at {
                let _ = window.set_position(pos);
                size_window_wh(window, width, height);
                let _ = window.set_position(pos);
            }
            return;
        }
        let monitor = front_point(front)
            .and_then(|(x, y)| monitors::at_point(window.app_handle(), x, y))
            .or_else(|| monitors::primary(window.app_handle()));
        let (width, height) = match &monitor {
            Some(display) => {
                let area = display.work_area();
                let scale = display.scale_factor();
                (
                    clamp_compact_width_to_work_area(WIDTH, area.size.width, scale),
                    clamp_compact_height_to_work_area(height, area.size.height, scale),
                )
            }
            None => (WIDTH, height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT)),
        };
        *lock(&self.compact_size) = (width, height);
        lock(&self.tracker).current_size = (width, height);
        size_window_wh(window, width, height);
        if let Some(monitor) = monitor {
            let area = monitor.work_area();
            let at = top_centre(area.position, area.size.width, monitor.scale_factor());
            lock(&self.tracker).record_programmatic(at, Instant::now());
            // Twice: a move onto a monitor with another scale resizes the
            // window and can nudge it.
            let _ = window.set_position(at);
            size_window_wh(window, width, height);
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
        let width = lock(&self.compact_size).0;
        self.set_compact_size(width, height);
    }

    fn set_compact_size(&self, width: f64, height: f64) {
        let window = &self.window;
        let current = self.position();
        let monitor = monitors::of_window(window);
        let scale = monitor.as_ref().map(|d| d.scale_factor()).unwrap_or(1.0);
        let (width, height) = match &monitor {
            Some(display) => {
                let area = display.work_area();
                (
                    clamp_compact_width_to_work_area(width, area.size.width, scale),
                    clamp_compact_height_to_work_area(height, area.size.height, scale),
                )
            }
            None => (
                width.clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH),
                height.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT),
            ),
        };
        let (old_w, old_h) = {
            let mut size = lock(&self.compact_size);
            let prev = *size;
            *size = (width, height);
            prev
        };
        let anchor = {
            let mut tracker = lock(&self.tracker);
            tracker.current_size = (width, height);
            if tracker.anchor.is_none() {
                if let Some(pos) = current.filter(|p| p.x > -30_000 && p.y > -30_000) {
                    tracker.anchor = Some(UserAnchor { pos, width: old_w, height: old_h });
                }
            }
            tracker.anchor
        };
        let next_pos = match (anchor, current, monitor) {
            (Some(anchor), _, Some(display)) => {
                let area = display.work_area();
                Some(anchored_resize_position(
                    anchor,
                    width,
                    height,
                    area.position,
                    area.size.width,
                    area.size.height,
                    scale,
                ))
            }
            (None, Some(pos), Some(display)) => {
                let area = display.work_area();
                Some(compact_resize_position(
                    pos,
                    old_w,
                    old_h,
                    width,
                    height,
                    area.position,
                    area.size.width,
                    area.size.height,
                    scale,
                ))
            }
            _ => None,
        };
        if let Some(pos) = next_pos {
            lock(&self.tracker).record_programmatic(pos, Instant::now());
        }
        #[cfg(windows)]
        {
            if let Ok(raw_hwnd) = window.hwnd() {
                let hwnd_val = raw_hwnd.0 as isize;
                let phys_w = (width * scale).round().max(1.0) as i32;
                let phys_h = (height * scale).round().max(1.0) as i32;
                let _ = window.run_on_main_thread(move || {
                    use windows::Win32::{
                        Foundation::HWND,
                        UI::WindowsAndMessaging::{
                            SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
                        },
                    };
                    let (x, y, flags) = match next_pos {
                        Some(pos) => (pos.x, pos.y, SWP_NOZORDER | SWP_NOACTIVATE),
                        None => (0, 0, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE),
                    };
                    let _ = unsafe {
                        SetWindowPos(
                            HWND(hwnd_val as *mut _),
                            None,
                            x,
                            y,
                            phys_w,
                            phys_h,
                            flags,
                        )
                    };
                });
                return;
            }
        }
        let growing = width > old_w || height > old_h;
        if growing {
            if let Some(pos) = next_pos {
                if current != Some(pos) {
                    let _ = window.set_position(pos);
                }
            }
            size_window_wh(window, width, height);
            if let Some(pos) = next_pos {
                if self.position() != Some(pos) {
                    let _ = window.set_position(pos);
                }
            }
        } else {
            size_window_wh(window, width, height);
            if let Some(pos) = next_pos {
                if current != Some(pos) {
                    let _ = window.set_position(pos);
                }
            }
        }
    }

    fn expand(&mut self) {
        // The webview measures the new section before we grow the native window.
        let _ = self.window.show();
        let _ = self.window.set_focusable(true);
        let _ = self.window.set_always_on_top(false);
        self.skip_taskbar(false);
        let _ = self.window.unminimize();
        crate::settings_window::focus_webview_window(&self.window);
    }

    fn set_drawer_height(&mut self, height: f64) {
        let current = self.position();
        let anchor = self.take_strip_position().or(current);
        let window = &self.window;
        let monitor = monitors::of_window(window);
        let height = monitor.as_ref().map_or(height, |display| {
            height.min((f64::from(display.work_area().size.height) / display.scale_factor()).floor())
        });
        size_window(window, height);
        if let (Some(at), Some(strip), Some(monitor)) = (current, anchor, monitor) {
            // Keep the open menu under the pointer when a shorter page fits here.
            // The original strip position still belongs to the eventual collapse.
            let area = monitor.work_area();
            let scale = monitor.scale_factor();
            let x = area.position.x + (area.size.width as i32 - (WIDTH * scale).round() as i32).max(0);
            let y = area.position.y + (area.size.height as i32 - (height * scale).round() as i32).max(0);
            let panel = PhysicalPosition::new(at.x.clamp(area.position.x, x), at.y.clamp(area.position.y, y));
            if current != Some(panel) && window.set_position(panel).is_err() {
                return;
            }
            if panel != strip {
                self.expansion = Some(ExpansionPosition { strip, panel });
            }
        }
    }

    fn show_home(&mut self, activate: bool) {
        let position = self.take_strip_position();
        let monitor = monitors::of_window(&self.window);
        let (width, height) = {
            let mut size = lock(&self.compact_size);
            let (w, h) = *size;
            let clamped = match &monitor {
                Some(display) => {
                    let area = display.work_area();
                    let scale = display.scale_factor();
                    (
                        clamp_compact_width_to_work_area(w, area.size.width, scale),
                        clamp_compact_height_to_work_area(h, area.size.height, scale),
                    )
                }
                None => (
                    w.clamp(MIN_COMPACT_WIDTH, MAX_COMPACT_WIDTH),
                    h.clamp(MIN_COMPACT_HEIGHT, MAX_COMPACT_HEIGHT),
                ),
            };
            *size = clamped;
            clamped
        };
        size_window_wh(&self.window, width, height);
        lock(&self.tracker).current_size = (width, height);
        if let Some(position) = position {
            lock(&self.tracker).record_programmatic(position, Instant::now());
            let _ = self.window.set_position(position);
        }
        let _ = self.window.set_focusable(true);
        let _ = self.window.set_always_on_top(true);
        self.skip_taskbar(false);
        if activate {
            let _ = self.window.unminimize();
            let _ = self.window.show();
            crate::settings_window::focus_webview_window(&self.window);
        }
    }

    fn hide(&mut self, compact: bool, position: Option<PhysicalPosition<i32>>) {
        let saved_anchor = lock(&self.tracker).anchor;
        let position = saved_anchor
            .map(|a| a.pos)
            .or(position)
            .or(self.take_strip_position());
        let restore_size = saved_anchor.map(|a| (a.width, a.height)).unwrap_or((WIDTH, STRIP_HEIGHT));
        let window = &self.window;
        if compact {
            self.skip_taskbar(false);
        }
        // CRITICAL (Windows `tao` invariant): Always call `window.hide()` BEFORE any style or
        // flag updates (`set_always_on_top`, `set_focusable`), AND call `hide_inactive` as well.
        // If `window.show()` ran earlier, `tao` holds `WindowFlags::VISIBLE = true`, and `tao`'s
        // `apply_diff` calls `ShowWindow(SW_SHOW)` whenever ANY flag changes while `VISIBLE` is set!
        let _ = window.hide();
        hide_inactive(window);
        if compact {
            let _ = window.set_always_on_top(false);
            let _ = window.set_focusable(true);
        }
        *lock(&self.compact_size) = restore_size;
        {
            let mut tracker = lock(&self.tracker);
            tracker.current_size = restore_size;
            if let Some(pos) = position {
                tracker.record_programmatic(pos, Instant::now());
            }
        }
        size_window_wh(window, restore_size.0, restore_size.1);
        if let Some(position) = position {
            let _ = window.set_position(position);
            size_window_wh(window, restore_size.0, restore_size.1);
            let _ = window.set_position(position);
        }
        let _ = window.hide();
        hide_inactive(window);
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
    const UP: &str = "compact 52 over Some(4660) | show";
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

        fn set_compact_size(&self, width: f64, height: f64) {
            self.record(format!("size {width}x{height}"));
        }

        fn set_drawer_height(&mut self, height: f64) {
            self.record(format!("drawer {height}"));
        }

        fn expand(&mut self) {
            self.record("expand".into());
        }

        fn show_home(&mut self, activate: bool) {
            self.visible.store(true, Ordering::SeqCst);
            self.record(if activate { "home" } else { "fold" }.into());
        }

        fn hide(&mut self, compact: bool, position: Option<PhysicalPosition<i32>>) {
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
    fn resident_strip_reuses_its_position_and_returns_to_the_menu_after_five_seconds() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        driver.compact(Idle, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        take(&mut driver, &[Listening, Transcribing, Result], now);
        driver.activity(Activity::Pointer, now);
        driver.tick(now + COUNTDOWN / 2);
        assert_eq!(shown(&cell).unwrap().content, Content::Take);
        assert!(driver.tick(now + COUNTDOWN));
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert_eq!(window.log(), "home");
        assert!(!driver.running());
        take(&mut driver, &[Listening, Idle], now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert!(driver.open(now));
        assert!(shown(&cell).is_none());
        driver.compact(Transcribing, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Take);
    }

    #[test]
    fn measured_drawers_fit_short_content_and_ignore_late_measurements_after_return() {
        let window = FakeWindow::default();
        let (mut driver, _) = driver(&window);
        let now = Instant::now();
        driver.compact(Idle, now);
        driver.resize_drawer(295.0);
        driver.open(now);
        driver.resize_drawer(185.0);
        driver.resize_drawer(700.0);
        driver.leave(Idle, now);
        driver.resize_drawer(320.0);
        assert_eq!(window.log(), "home | expand | drawer 185 | drawer 700 | fold");
    }

    #[test]
    fn pointer_exit_folds_only_a_visible_drawer_without_activating_it() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        driver.leave(Idle, now);
        assert!(window.log().is_empty());
        driver.compact(Idle, now);
        driver.open(now);
        driver.leave(Listening, now);
        assert_eq!(window.log(), "home | expand | fold");
        assert_eq!(shown(&cell).unwrap().content, Content::Take);
        driver.leave(Idle, now);
        assert_eq!(window.log(), "home | expand | fold");
        assert_eq!(shown(&cell).unwrap().content, Content::Take);
    }

    #[test]
    fn a_late_playback_completion_never_displaces_a_take_or_revives_cleared_text() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        let prompt = || Caption::Playing { text: "Allow this operation?", duration_ms: 2500, kind: NoticeKind::NeedsYou };
        driver.compact(Idle, now);
        driver.caption(prompt(), 1, None, now);
        assert_eq!(shown(&cell).unwrap().agent.unwrap().kind, NoticeKind::NeedsYou);
        assert!(!driver.tick(now + COUNTDOWN));
        driver.clear_agent(2, now);
        driver.caption(Caption::Finished { played: true }, 1, None, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        driver.caption(prompt(), 2, None, now);
        take(&mut driver, &[Listening], now);
        driver.caption(Caption::Finished { played: true }, 2, None, now);
        assert_eq!(stage(&cell), Some((BarStage::Press, None, false)));
        assert_eq!(shown(&cell).unwrap().content, Content::Take);
    }

    #[test]
    fn agent_notice_yields_to_takes_and_leaves_an_open_window_alone() {
        let text = format!("fixture\n{}", "x".repeat(180));
        let playing = || Caption::Playing { text: &text, duration_ms: 2100, kind: NoticeKind::Agent };
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        window.visible.store(true, Ordering::SeqCst);
        driver.caption(playing(), 0, NOTEPAD, now);
        assert!(shown(&cell).is_none());
        assert!(window.log().is_empty());

        window.visible.store(false, Ordering::SeqCst);
        driver.caption(playing(), 0, NOTEPAD, now);
        driver.tick(now + SHOW_WAIT);
        assert_eq!(window.log(), "compact 52 over Some(4660) | show");
        let bar = shown(&cell).expect("bar");
        assert_eq!(bar.content, Content::Agent);
        let notice = bar.agent.expect("agent line");
        assert!(notice.text.starts_with("fixture "));
        assert!(notice.text.ends_with('…'));
        assert_eq!(notice.duration_ms, 2100);
        assert_eq!(bar.stage, BarStage::Press);
        driver.caption(Caption::Finished { played: true }, 0, NOTEPAD, now);
        driver.activity(Activity::Pointer, now);
        assert!(shown(&cell).expect("bar").countdown.is_some());

        take(&mut driver, &[Listening, Transcribing, Result], now);
        driver.caption(playing(), 0, NOTEPAD, now);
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
        assert_eq!(window.log(), "compact 52 over Some(4660)", "placed over the app in front, hidden");
        assert_eq!(shown(&cell), Some(BarState { content: Content::Take, stage: BarStage::Press, countdown: None, fading: false, agent: None }));
        // It shows once the webview has measured it, without the focus.
        driver.resize(236.0);
        assert_eq!(window.log(), "compact 52 over Some(4660) | height 236 | show");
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
    fn stop_agent_immediately_returns_resident_bar_from_agent_to_home() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        driver.compact(Idle, now);
        driver.caption(
            Caption::Playing { text: "Reading summary aloud", duration_ms: 4000, kind: NoticeKind::Agent },
            1,
            None,
            now,
        );
        assert_eq!(shown(&cell).unwrap().content, Content::Agent);
        assert!(shown(&cell).unwrap().agent.is_some());

        driver.stop_agent(now);
        let state = shown(&cell).unwrap();
        assert_eq!(state.content, Content::Home);
        assert_eq!(state.agent, None);
    }

    #[test]
    fn the_bar_sits_12_px_below_the_top_of_the_work_area_in_its_middle_at_the_monitors_scale() {
        assert_eq!(top_centre(PhysicalPosition::new(0, 0), 1920, 1.0), PhysicalPosition::new(738, 12));
        // A second monitor to the right at 150 %, its taskbar along the top.
        assert_eq!(top_centre(PhysicalPosition::new(1920, 48), 2560, 1.5), PhysicalPosition::new(2867, 66));
        // One to the left of the primary monitor at 125 %.
        assert_eq!(top_centre(PhysicalPosition::new(-1280, 0), 1280, 1.25), PhysicalPosition::new(-918, 15));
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
        assert!(window.log().ends_with("compact 52 over Some(4660) | expand"));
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

    #[test]
    fn hide_to_tray_ignores_delayed_webview_leave_and_drawer_resize_until_summoned() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();
        driver.summon_compact(Idle, true, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);

        // User clicks top-right X to hide to tray: even if OS visibility query lags by a few ms
        // while main-thread hide executes, delayed WebView2 `leave` or `resize_drawer` IPCs
        // must NEVER flip Mini back open or resize it to the legacy 504px drawer!
        driver.hide(now);
        assert!(shown(&cell).is_none());
        window.visible.store(true, Ordering::SeqCst);
        driver.leave(Idle, now);
        driver.resize_drawer(663.0);
        assert!(shown(&cell).is_none());
        assert_eq!(window.log(), "home | hide compact true at None");

        // Summoning Mini via shortcut or tray cleanly wakes it back as the compact bar.
        driver.summon_compact(Idle, true, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert_eq!(window.log(), "home | hide compact true at None | home");
    }

    #[test]
    fn summon_compact_opens_or_collapses_without_ever_expanding_the_drawer() {
        let window = FakeWindow::default();
        let (mut driver, cell) = driver(&window);
        let now = Instant::now();

        // Hidden -> compact resident bar (no expand).
        driver.summon_compact(Idle, true, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert_eq!(window.log(), "home");

        // Already compact -> stays compact (no expand).
        driver.summon_compact(Idle, true, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert_eq!(window.log(), "home | home");

        // Expanded drawer -> collapses back to compact (no extra expand).
        driver.open(now);
        assert!(shown(&cell).is_none());
        driver.summon_compact(Idle, true, now);
        assert_eq!(shown(&cell).unwrap().content, Content::Home);
        assert_eq!(window.log(), "home | home | expand | home");
    }

    #[test]
    fn resize_size_clamps_width_and_height_and_ignores_when_in_drawer() {
        let window = FakeWindow::default();
        let (mut driver, _) = driver(&window);
        let now = Instant::now();
        driver.summon_compact(Idle, true, now);
        driver.resize_size(120.0, 20.0);
        driver.resize_size(352.0, 32.0);
        driver.resize_size(384.0, 54.0);
        driver.resize_size(900.0, 920.0);
        driver.open(now);
        driver.resize_size(264.0, 46.0);
        assert_eq!(
            window.log(),
            "home | size 220x30 | size 352x32 | size 384x54 | size 760x860 | expand"
        );
    }

    #[test]
    fn horizon_drift_defaults_and_non_focus_stealing_auto_expand_up_to_560() {
        assert_eq!(default_compact_size(false), (444.0, 52.0));
        assert_eq!(default_compact_size(true), (352.0, 32.0));
        let window = FakeWindow::default();
        let (mut driver, _) = driver(&window);
        let now = Instant::now();
        // Auto-expand via resize_size on a compact bar never calls expand/focus.
        driver.summon_compact(Idle, false, now);
        driver.resize_size(408.0, 560.0);
        assert_eq!(window.log(), "fold | size 408x560");
    }

    #[test]
    fn compact_resize_position_preserves_horizontal_midpoint_and_anchors_bottom_edge_in_lower_half() {
        let area_origin = PhysicalPosition::new(0, 0);
        // Stealth pill (264x46) centered horizontally at top -> expands to 520x58.
        let expanded_top = compact_resize_position(
            PhysicalPosition::new(828, 12),
            264.0,
            46.0,
            520.0,
            58.0,
            area_origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(expanded_top, PhysicalPosition::new(700, 12));

        // Near right edge: clamps cleanly inside work area without clipping.
        let clamped_right = compact_resize_position(
            PhysicalPosition::new(1656, 12),
            264.0,
            46.0,
            520.0,
            58.0,
            area_origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(clamped_right, PhysicalPosition::new(1400, 12));

        // Near left edge: clamps to area_origin.x.
        let clamped_left = compact_resize_position(
            PhysicalPosition::new(20, 12),
            264.0,
            46.0,
            520.0,
            58.0,
            area_origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(clamped_left, PhysicalPosition::new(0, 12));

        // Lower half of screen: expanding search height keeps the bottom edge anchored!
        let search_up = compact_resize_position(
            PhysicalPosition::new(700, 960),
            520.0,
            58.0,
            520.0,
            260.0,
            area_origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(search_up, PhysicalPosition::new(700, 758));
        assert_eq!(search_up.y + 260, 960 + 58);

        // Collapsing search back returns to exact original bottom-anchored y.
        let search_down = compact_resize_position(
            search_up,
            520.0,
            260.0,
            520.0,
            58.0,
            area_origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(search_down, PhysicalPosition::new(700, 960));
    }

    #[test]
    fn compact_height_clamps_to_work_area_on_small_high_dpi_displays() {
        // 720p display at 200% scaling with 40px taskbar -> 680 physical px -> 340 logical px.
        // Minus TOP_GAP * 2 (24px) => 316 logical px max height (Controls 435px stays on-screen).
        assert_eq!(clamp_compact_height_to_work_area(435.0, 680, 2.0), 316.0);
        // Full 1080p@100% allows expanded floating sheets up to MAX_COMPACT_HEIGHT (860).
        assert_eq!(clamp_compact_height_to_work_area(435.0, 1040, 1.0), 435.0);
        assert_eq!(clamp_compact_height_to_work_area(560.0, 1040, 1.0), 560.0);
        assert_eq!(clamp_compact_height_to_work_area(920.0, 1040, 1.0), MAX_COMPACT_HEIGHT);
        // Degenerate/tiny display never panics and floors at MIN_COMPACT_HEIGHT.
        assert_eq!(clamp_compact_height_to_work_area(200.0, 40, 2.0), MIN_COMPACT_HEIGHT);
        // Width clamping protects narrow logical monitors as well.
        assert_eq!(clamp_compact_width_to_work_area(520.0, 800, 2.0), 400.0);
    }

    #[test]
    fn anchored_resize_eliminates_edge_drift_on_hover_and_collapse() {
        let origin = PhysicalPosition::new(0, 0);

        // 1. User drags 286x50 stealth bar to left edge (x=12): widening grows right,
        //    shrinking returns to EXACT x=12 (0px drift instead of walking +97px inward!).
        let left_anchor = UserAnchor { pos: PhysicalPosition::new(12, 24), width: 286.0, height: 50.0 };
        let left_wide = anchored_resize_position(left_anchor, 504.0, 50.0, origin, 1920, 1080, 1.0);
        assert_eq!(left_wide, PhysicalPosition::new(12, 24));
        let left_back = anchored_resize_position(left_anchor, 286.0, 50.0, origin, 1920, 1080, 1.0);
        assert_eq!(left_back, left_anchor.pos);

        // 2. User drags 286x50 stealth bar to right edge (x=1620, right=1906, 14px from edge):
        //    widening grows left keeping right edge glued at 1906; collapsing returns to exact x=1620.
        let right_anchor = UserAnchor { pos: PhysicalPosition::new(1620, 24), width: 286.0, height: 50.0 };
        let right_wide = anchored_resize_position(right_anchor, 504.0, 50.0, origin, 1920, 1080, 1.0);
        assert_eq!(right_wide, PhysicalPosition::new(1402, 24));
        assert_eq!(right_wide.x + 504, right_anchor.pos.x + 286);
        let right_back = anchored_resize_position(right_anchor, 286.0, 50.0, origin, 1920, 1080, 1.0);
        assert_eq!(right_back, right_anchor.pos);

        // 3. User places bar at x=60 (interior, >40px from edge): widening clamps to x=0,
        //    collapsing computes from anchor and returns to EXACT x=60 (zero drift!).
        let near_left = UserAnchor { pos: PhysicalPosition::new(60, 950), width: 286.0, height: 50.0 };
        let clamped_open = anchored_resize_position(near_left, 504.0, 420.0, origin, 1920, 1080, 1.0);
        assert_eq!(clamped_open, PhysicalPosition::new(0, 580));
        let exact_return = anchored_resize_position(near_left, 286.0, 50.0, origin, 1920, 1080, 1.0);
        assert_eq!(exact_return, near_left.pos);
    }

    #[test]
    fn position_tracker_ignores_programmatic_moves_and_windows_minimized_sentinel() {
        let now = Instant::now();
        let mut tracker = PositionTracker::new(None, (286.0, 50.0));
        // Ignore Windows WM_MOVE(-32000, -32000) minimized sentinel.
        assert_eq!(tracker.on_moved(PhysicalPosition::new(-32000, -32000), now), None);
        assert!(tracker.anchor.is_none());

        // Ignore our own programmatic resize move.
        tracker.record_programmatic(PhysicalPosition::new(708, 12), now);
        assert_eq!(tracker.on_moved(PhysicalPosition::new(708, 12), now + Duration::from_millis(50)), None);
        assert!(tracker.anchor.is_none());

        // Capture genuine user drag and mark pending save.
        let seq = tracker.on_moved(PhysicalPosition::new(1420, 910), now + Duration::from_millis(100));
        assert_eq!(seq, Some(1));
        let wp = tracker.pending_save().expect("saved pos");
        assert_eq!(wp, WindowPosition { x: 1420, y: 910, width: 286, height: 50 });
        tracker.mark_saved(wp);
        assert_eq!(tracker.pending_save(), None);
    }

    #[test]
    fn clamp_saved_position_keeps_secondary_monitor_and_recovers_disconnected_monitor() {
        let dual = [
            (PhysicalPosition::new(0, 0), 1920, 1080, 1.0),
            (PhysicalPosition::new(-1920, 0), 1920, 1080, 1.0),
        ];
        let on_left = WindowPosition { x: -1600, y: 900, width: 286, height: 50 };
        assert_eq!(clamp_saved_position(on_left, &dual), Some((PhysicalPosition::new(-1600, 900), 1)));

        // If left monitor is unplugged, clamp cleanly onto primary monitor instead of stranding off-screen.
        let single = [(PhysicalPosition::new(0, 0), 1920, 1080, 1.0)];
        assert_eq!(clamp_saved_position(on_left, &single), Some((PhysicalPosition::new(0, 900), 0)));
    }

    #[test]
    fn horizontal_resize_rect_pins_opposite_edge_and_clamps_to_work_area() {
        let origin = PhysicalPosition::new(0, 0);
        // Right-handle drag (Left edge anchored): x stays pinned at 500 while width grows 384 -> 520.
        let (pos, w, h) = horizontal_resize_rect(
            PhysicalPosition::new(500, 24),
            384.0,
            520.0,
            48.0,
            HorizontalAnchor::Left,
            origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(pos, PhysicalPosition::new(500, 24));
        assert_eq!(w, 520.0);
        assert_eq!(h, 48.0);

        // Left-handle drag (Right edge anchored at 500 + 384 = 884): growing to 500 moves x to 384.
        let (pos_l, w_l, _) = horizontal_resize_rect(
            PhysicalPosition::new(500, 24),
            384.0,
            500.0,
            48.0,
            HorizontalAnchor::Right,
            origin,
            1920,
            1080,
            1.0,
        );
        assert_eq!(pos_l, PhysicalPosition::new(384, 24));
        assert_eq!(pos_l.x + w_l as i32, 884);

        // HiDPI 1.5x left-handle drag near left monitor edge clamps cleanly to x=0 without shifting right edge.
        let (pos_hidpi, w_hidpi, _) = horizontal_resize_rect(
            PhysicalPosition::new(300, 24),
            384.0,
            760.0,
            48.0,
            HorizontalAnchor::Right,
            origin,
            2880,
            1620,
            1.5,
        );
        // Right edge is 300 + round(384 * 1.5) = 876 -> max logical room is floor(876 / 1.5) = 584.
        assert_eq!(w_hidpi, 584.0);
        assert_eq!(pos_hidpi.x, 0);
    }
}
