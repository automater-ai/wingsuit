// SPDX-License-Identifier: Apache-2.0
//! Background on Windows: a step acts on the control itself, through UI Automation.
//!
//! Nothing in here may move the pointer, press a key or give a window the focus. A step
//! that cannot be done that way is refused, and the answer says that it needs Drive.

use automater_wingsuit_core::{Command, MouseButton, SemanticElement};
use std::sync::{Mutex, PoisonError};

#[cfg(windows)]
pub(crate) use controls::{automation, Background, WaitLimit};

/// The app that Background works in: its window, and the controls that the last read showed.
/// The host names the window when an order starts, and an app that the order opens takes over.
#[derive(Default)]
pub struct BackgroundApp {
    place: Mutex<Place>,
    shown: Mutex<Vec<SemanticElement>>,
}

#[derive(Clone, Default)]
enum Place {
    #[default]
    Nowhere,
    Window(u64),
    /// Something was opened. These windows were there before.
    #[cfg_attr(not(windows), allow(dead_code))]
    Opened(Vec<u64>),
}

impl BackgroundApp {
    /// `None`: there is no app to work in.
    pub fn set(&self, window: Option<u64>) {
        self.put(window.map_or(Place::Nowhere, Place::Window));
    }

    /// The window as the host named it, or as the driver found it since.
    pub fn window(&self) -> Option<u64> {
        match self.place() {
            Place::Window(window) => Some(window),
            Place::Nowhere | Place::Opened(_) => None,
        }
    }

    /// The driver tells after every read what it showed.
    pub fn saw(&self, controls: &[SemanticElement]) {
        *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = controls.to_vec();
    }

    pub fn shown(&self) -> Vec<SemanticElement> {
        self.shown.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The control that this step presses, as the last read showed it. "Press Save" arrives as
    /// a click on the middle of a control. `Err`: why Background can never carry out the step,
    /// in words for the person.
    pub fn control_for(&self, command: &Command) -> Result<Option<SemanticElement>, &'static str> {
        let shown = self.shown();
        match step(command) {
            Some(Step::NeedsDrive(why)) => Err(why),
            Some(Step::Press(number)) => Ok(shown.iter().find(|el| el.ref_id == number).cloned()),
            Some(Step::PressAt(x, y)) => {
                let hit = shown.iter().filter(|el| el.bounds.center() == (x, y));
                let smallest = hit.min_by_key(|el| u64::from(el.bounds.width) * u64::from(el.bounds.height));
                smallest.cloned().map(Some).ok_or(NEEDS_MOUSE)
            }
            _ => Ok(None),
        }
    }

    fn put(&self, place: Place) {
        *self.place.lock().unwrap_or_else(PoisonError::into_inner) = place;
    }

    fn place(&self) -> Place {
        self.place.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

// The person reads these. One line in Mini's Control drawer holds about 46 characters.
const NEEDS_KEYBOARD: &str = "This step needs Drive: it uses the keyboard.";
const NEEDS_MOUSE: &str = "This step needs Drive: it uses the mouse.";

/// What Background does instead of sending input.
#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Step<'a> {
    /// Press the control with this number.
    Press(u32),
    /// Press the control at this pixel.
    PressAt(i32, i32),
    /// Write into the field with this number.
    Fill(u32, &'a str),
    /// Scroll by this many wheel units (120 a notch, positive down and right).
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
    /// Take the text that was written last out of its field again.
    Unfill,
    NeedsDrive(&'static str),
}

/// `None`: the command uses neither mouse nor keyboard and runs as in every other mode.
pub(crate) fn step(command: &Command) -> Option<Step<'_>> {
    Some(match command {
        Command::PressElement { ref_id } => Step::Press(*ref_id),
        Command::Click { x, y, button: MouseButton::Left, count: 1 } => Step::PressAt(*x, *y),
        Command::TypeElement { ref_id, text } => Step::Fill(*ref_id, text),
        Command::Scroll { x, y, dx, dy } => Step::Scroll { x: *x, y: *y, dx: *dx, dy: *dy },
        // How the undo list takes typed text back.
        Command::Press { chord } if chord == "ctrl+z" => Step::Unfill,
        // Whoever has the focus gets the keys that the person presses.
        Command::FocusElement { .. }
        | Command::Press { .. }
        | Command::Type { .. }
        | Command::HoldKey { .. }
        | Command::ReleaseKey { .. } => Step::NeedsDrive(NEEDS_KEYBOARD),
        Command::Click { .. }
        | Command::Move { .. }
        | Command::Drag { .. }
        | Command::HoldMouse { .. }
        | Command::ReleaseMouse => Step::NeedsDrive(NEEDS_MOUSE),
        // All of them by name: a new command must not reach the real mouse unnoticed.
        Command::Wait { .. }
        | Command::Open { .. }
        | Command::Inspect { .. }
        | Command::CopyRegion { .. }
        | Command::PointLane { .. }
        | Command::Say { .. }
        | Command::Done { .. }
        | Command::Note { .. }
        | Command::Task { .. }
        | Command::VaultSecret { .. }
        | Command::Draw(_)
        | Command::Boss(_)
        | Command::Dom(_)
        | Command::Surface(_) => return None,
    })
}

#[cfg(windows)]
mod controls {
    use super::{step, BackgroundApp, Place, Step, NEEDS_KEYBOARD, NEEDS_MOUSE};
    use crate::native_driver::win::{describe, walk_controls, window_class, window_title, windows_of};
    use automater_wingsuit_core::{
        ActionResult, ActionVerification, Command, SemanticElement, SemanticTree, VerificationState,
    };
    use std::{
        sync::{Arc, Mutex, MutexGuard, PoisonError},
        time::{Duration, Instant},
    };
    use windows::{
        core::{Error, BSTR},
        Win32::{
            Foundation::HWND,
            System::{
                Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
                Ole::SafeArrayDestroy,
            },
            UI::Accessibility::{
                CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationInvokePattern,
                IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
                IUIAutomationValuePattern,
                ScrollAmount, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement,
                UIA_InvokePatternId, UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
                UIA_ValuePatternId, UIA_E_ELEMENTNOTAVAILABLE, UIA_E_ELEMENTNOTENABLED, UIA_E_TIMEOUT,
            },
        },
    };

    // An app that the person is not using answers slower than the one in front.
    const MOST_CONTROLS: usize = 600;
    const MOST_LISTED: usize = 120;
    const READ_MS: u128 = 800;
    const FIND_MS: u128 = 3_000;
    const SETTLE: Duration = Duration::from_secs(1);
    /// How long the first look at a browser waits for its page.
    const PAGE: Duration = Duration::from_secs(2);
    /// How long an app that was opened may take to show its window.
    const OPENS: Duration = Duration::from_secs(5);
    /// A button that opens a question can keep its app busy until the question is answered.
    const ANSWER_MS: u32 = 4_000;
    /// An app that needs longer than this for its window alone is not answering.
    const SILENCE: Duration = Duration::from_millis(1_500);
    const NO_ANSWER: &str = "The app did not answer. Look there first.";

    pub(crate) struct Background {
        app: Arc<BackgroundApp>,
        state: Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        known: Vec<Known>,
        last_number: u32,
        /// Fields that Background filled, with what they showed right after.
        filled: Vec<(u32, String)>,
    }

    /// A number stands for one control with one name, for good: a step that the person
    /// agreed to never lands on another control, or on one that means something else by now.
    #[derive(Clone)]
    struct Known {
        number: u32,
        window: u64,
        /// Empty where the app gives its control none.
        id: Vec<i32>,
        role: String,
        label: String,
    }

    /// Why a step did not happen, in words for the person.
    enum Refusal {
        NeedsDrive(String),
        Failed(String),
    }

    fn needs_drive<T>(why: impl Into<String>) -> Result<T, Refusal> {
        Err(Refusal::NeedsDrive(why.into()))
    }

    fn failed<T>(why: impl Into<String>) -> Result<T, Refusal> {
        Err(Refusal::Failed(why.into()))
    }

    impl Known {
        fn name(&self) -> String {
            if self.label.is_empty() { "This field".into() } else { format!("“{}”", self.label) }
        }

        fn gone<T>(&self) -> Result<T, Refusal> {
            failed(format!("{} is not there any more.", self.name()))
        }

        fn refused<T>(&self, error: &Error, otherwise: &str) -> Result<T, Refusal> {
            match error.code().0 as u32 {
                UIA_E_ELEMENTNOTAVAILABLE => self.gone(),
                UIA_E_ELEMENTNOTENABLED => failed(format!("{} is switched off right now.", self.name())),
                UIA_E_TIMEOUT => failed(NO_ANSWER),
                _ => needs_drive(format!("{} needs Drive: {otherwise}.", self.name())),
            }
        }
    }

    impl Background {
        pub(crate) fn new(app: Arc<BackgroundApp>) -> Self {
            Self { app, state: Mutex::default() }
        }

        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        pub(crate) fn read(&self) -> SemanticTree {
            let mut tree = SemanticTree::default();
            let mut state = self.state();
            if state.known.len() > 1_000 {
                state.known.drain(..500);
            }
            let Some(uia) = automation() else {
                self.app.saw(&[]);
                return tree;
            };
            let _limit = WaitLimit::new(&uia, ANSWER_MS);
            if let Some(window) = self.window(&uia) {
                tree.target_app = window_title(handle(window));
                // Browsers show a page only some time after somebody first asked for it.
                let started = Instant::now();
                let page_may_follow = window_class(handle(window)).starts_with("Chrome_WidgetWin_")
                    && !state.known.iter().any(|known| known.window == window);
                while let Ok(root) = root(&uia, window) {
                    tree.elements.clear();
                    walk_controls(&uia, root, MOST_CONTROLS, READ_MS, |el| {
                        if let Some(mut found) = describe(el) {
                            if let Some(id) = identity(el) {
                                found.ref_id = state.number(window, id, &found);
                                tree.elements.push(found);
                            }
                        }
                        tree.elements.len() < MOST_LISTED
                    });
                    let has_page = tree.elements.iter().any(|el| el.role == "document");
                    if has_page || !page_may_follow || started.elapsed() > PAGE {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            self.app.saw(&tree.elements);
            tree
        }

        /// What the last read showed. A step never reaches a control that has changed since.
        pub(crate) fn shown(&self) -> SemanticTree {
            SemanticTree { elements: self.app.shown(), ..Default::default() }
        }

        /// Told right before a step opens something.
        pub(crate) fn opens(&self) {
            self.app.put(Place::Opened(windows_of(false)));
        }

        /// The window to work in. After something was opened that is the next new one with
        /// controls in it (a splash screen has none). The one from before would be wrong now.
        fn window(&self, uia: &IUIAutomation2) -> Option<u64> {
            let started = Instant::now();
            loop {
                let before = match self.app.place() {
                    Place::Nowhere => return None,
                    Place::Window(window) => return Some(window),
                    Place::Opened(before) => before,
                };
                let mut new = windows_of(false).into_iter().filter(|window| !before.contains(window));
                let opened = new.find(|window| has_controls(uia, *window));
                if opened.is_some() || started.elapsed() > OPENS {
                    self.app.set(opened);
                    return opened;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        pub(crate) fn run(&self, command: &Command) -> ActionResult {
            let started = Instant::now();
            let done = match (self.app.control_for(command), step(command)) {
                (Err(why), _) => needs_drive(why),
                (Ok(Some(control)), _) => self.act(Step::Press(control.ref_id)),
                (Ok(None), Some(step)) => self.act(step),
                (Ok(None), None) => needs_drive(NEEDS_MOUSE),
            };
            let (ok, message, state, reason) = match done {
                Ok(message) => (true, message, VerificationState::Verified, "background_done"),
                Err(Refusal::NeedsDrive(why)) => (false, why, VerificationState::Unverified, "needs_drive"),
                Err(Refusal::Failed(why)) => (false, why, VerificationState::Unverified, "background_failed"),
            };
            ActionResult {
                ok,
                message,
                verification: ActionVerification { state, reason: reason.into() },
                elapsed_ms: started.elapsed().as_millis() as u64,
            }
        }

        fn act(&self, step: Step<'_>) -> Result<String, Refusal> {
            let mut state = self.state();
            let Some(uia) = &automation() else { return failed(NO_ANSWER) };
            let _limit = WaitLimit::new(uia, ANSWER_MS);
            match step {
                Step::NeedsDrive(why) => needs_drive(why),
                Step::PressAt(..) => needs_drive(NEEDS_MOUSE),
                Step::Press(number) => press(uia, &state.known(number)?),
                Step::Fill(number, text) => {
                    let field = state.known(number)?;
                    let now = fill(uia, &field, text)?;
                    state.filled.push((number, now));
                    Ok(format!("Filled in {}.", field.name()))
                }
                Step::Unfill => {
                    let Some((number, written)) = state.filled.pop() else {
                        return needs_drive(NEEDS_KEYBOARD);
                    };
                    let field = state.known(number)?;
                    unfill(uia, &field, &written)
                }
                Step::Scroll { dx, dy, .. } => scroll(uia, self.window(uia), dx, dy),
            }
        }
    }

    impl State {
        fn number(&mut self, window: u64, id: Vec<i32>, found: &SemanticElement) -> u32 {
            let same = |known: &&Known| {
                known.window == window && known.id == id && known.role == found.role && known.label == found.label
            };
            if let Some(known) = self.known.iter().find(same) {
                return known.number;
            }
            self.last_number += 1;
            let (number, role, label) = (self.last_number, found.role.clone(), found.label.clone());
            self.known.push(Known { number, window, id, role, label });
            number
        }

        fn known(&self, number: u32) -> Result<Known, Refusal> {
            let known = self.known.iter().find(|known| known.number == number);
            known.cloned().map_or_else(|| failed(format!("Number {number} is not there any more.")), Ok)
        }
    }

    fn handle(window: u64) -> HWND {
        HWND(window as usize as *mut _)
    }

    /// UI Automation that leaves the focus where it is. On its own it gives every control
    /// that it acts on the focus, and that pulls the app to the front.
    pub(crate) fn automation() -> Option<IUIAutomation2> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            uia.SetAutoSetFocus(false).ok()?;
            Some(uia)
        }
    }

    /// Waits this many milliseconds at most. That counts for the whole program, so the limit
    /// goes back to what it was.
    pub(crate) struct WaitLimit<'a>(&'a IUIAutomation2, windows::core::Result<u32>);

    impl<'a> WaitLimit<'a> {
        pub(crate) fn new(uia: &'a IUIAutomation2, most: u32) -> Self {
            unsafe {
                let before = uia.TransactionTimeout();
                let _ = uia.SetTransactionTimeout(most);
                Self(uia, before)
            }
        }
    }

    impl Drop for WaitLimit<'_> {
        fn drop(&mut self) {
            if let Ok(before) = self.1 {
                let _ = unsafe { self.0.SetTransactionTimeout(before) };
            }
        }
    }

    fn root(uia: &IUIAutomation2, window: u64) -> Result<IUIAutomationElement, Refusal> {
        let asked = Instant::now();
        let root = unsafe { uia.ElementFromHandle(handle(window)) };
        if asked.elapsed() > SILENCE {
            return failed(NO_ANSWER);
        }
        root.or_else(|_| failed("The app is not there any more."))
    }

    fn has_controls(uia: &IUIAutomation2, window: u64) -> bool {
        let mut any = false;
        if let Ok(root) = root(uia, window) {
            walk_controls(uia, root, MOST_CONTROLS, READ_MS, |el| {
                any = describe(el).is_some();
                !any
            });
        }
        any
    }

    /// The number that UI Automation gives a control for as long as it lives.
    fn identity(el: &IUIAutomationElement) -> Option<Vec<i32>> {
        unsafe {
            let array = el.GetRuntimeId().ok().filter(|array| !array.is_null())?;
            let info = &*array;
            let length = info.rgsabound[0].cElements as usize;
            let sound = info.cDims == 1 && info.cbElements == 4 && (length == 0 || !info.pvData.is_null());
            let id = sound.then(|| match length {
                0 => Vec::new(),
                _ => std::slice::from_raw_parts(info.pvData as *const i32, length).to_vec(),
            });
            let _ = SafeArrayDestroy(array);
            id
        }
    }

    /// The control as it is now, if it still is the one that the number was given to.
    fn find(uia: &IUIAutomation2, known: &Known) -> Result<IUIAutomationElement, Refusal> {
        let fits = |now: &SemanticElement| now.role == known.role && now.label == known.label;
        let nameless = known.id.is_empty();
        let mut found = Vec::new();
        let started = Instant::now();
        walk_controls(uia, root(uia, known.window)?, 2 * MOST_CONTROLS, FIND_MS, |el| {
            let same = identity(el).as_ref() == Some(&known.id);
            if same && (!nameless || describe(el).as_ref().is_some_and(fits)) {
                found.push(el.clone());
            }
            found.len() < if nameless { 2 } else { 1 }
        });
        if found.len() > 1 {
            return needs_drive(format!("{} needs Drive: there are several of it.", known.name()));
        }
        let Some(el) = found.pop() else {
            return if started.elapsed().as_millis() > FIND_MS { failed(NO_ANSWER) } else { known.gone() };
        };
        match describe(&el) {
            Some(now) if !fits(&now) => known.gone(),
            Some(now) if !now.enabled => failed(format!("{} is switched off right now.", known.name())),
            Some(_) => Ok(el),
            None => known.gone(),
        }
    }

    /// Waits for the app to show the change. A control that is gone by then has reacted too,
    /// and only the control itself tells that: the text of a field that is gone reads as empty.
    /// `Err`: the step went out, and nobody can tell what became of it.
    fn settles(
        el: &IUIAutomationElement,
        mut changed: impl FnMut() -> windows::core::Result<bool>,
    ) -> Result<bool, Refusal> {
        let started = Instant::now();
        loop {
            match unsafe { el.CurrentControlType() }.and_then(|_| changed()) {
                Ok(false) if started.elapsed() < SETTLE => std::thread::sleep(Duration::from_millis(25)),
                Ok(changed) => return Ok(changed),
                Err(error) if error.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE => return Ok(true),
                Err(_) => return failed(NO_ANSWER),
            }
        }
    }

    /// Old list boxes and tab rows move their mark when UI Automation selects an item and
    /// tell nobody: the app would go on as if nothing had been pressed.
    fn selects_in_silence(uia: &IUIAutomation2, item: &IUIAutomationElement) -> bool {
        let list = unsafe {
            let list = uia.ControlViewWalker().and_then(|walker| walker.GetParentElement(item));
            list.and_then(|list| list.CurrentNativeWindowHandle())
        };
        let class = list.map(window_class).unwrap_or_default().to_uppercase();
        ["LISTBOX", "COMBOLBOX", "SYSTABCONTROL32"].iter().any(|old| class.contains(old))
    }

    fn press(uia: &IUIAutomation2, known: &Known) -> Result<String, Refusal> {
        enum Way { Invoke, Toggle, Select }
        let ways = match known.role.as_str() {
            "checkbox" => [Way::Toggle, Way::Invoke, Way::Select],
            "radio" | "tab" | "listitem" => [Way::Select, Way::Invoke, Way::Toggle],
            _ => [Way::Invoke, Way::Toggle, Way::Select],
        };
        const CLICK: &str = "it only takes a real click";
        let el = find(uia, known)?;
        let mut unchanged = false;
        // Only the first way that the control offers: a second one could press it twice.
        for way in ways {
            let pressed = unsafe {
                match way {
                    Way::Invoke => {
                        let Ok(invoke) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        else { continue };
                        invoke.Invoke().map(|()| Ok(true))
                    }
                    Way::Toggle => {
                        let Ok(toggle) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        else { continue };
                        toggle.CurrentToggleState().and_then(|before| {
                            toggle.Toggle()?;
                            Ok(settles(&el, || Ok(toggle.CurrentToggleState()? != before)))
                        })
                    }
                    Way::Select => {
                        let Ok(item) =
                            el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                        else { continue };
                        if selects_in_silence(uia, &el) {
                            break;
                        }
                        item.Select().map(|()| settles(&el, || Ok(item.CurrentIsSelected()?.as_bool())))
                    }
                }
            };
            let changed = match pressed {
                Ok(changed) => changed?,
                Err(error) => return known.refused(&error, CLICK),
            };
            if changed {
                return Ok(format!("Pressed {}.", known.name()));
            }
            unchanged = true;
            // Windows Forms ignores the selection of a radio button. Nothing happened, so go
            // on. The next way would open a row of a list instead.
            if known.role != "radio" {
                break;
            }
        }
        if unchanged {
            return needs_drive(format!("{} did not change. Try it in Drive.", known.name()));
        }
        needs_drive(format!("{} needs Drive: {CLICK}.", known.name()))
    }

    const TYPED: &str = "it only takes typed text";

    fn value_of(field: &IUIAutomationValuePattern) -> windows::core::Result<String> {
        Ok(unsafe { field.CurrentValue() }?.to_string().replace("\r\n", "\n").replace('\r', "\n").trim_end().to_string())
    }

    fn value_pattern(known: &Known, el: &IUIAutomationElement) -> Result<IUIAutomationValuePattern, Refusal> {
        unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
            .or_else(|_| needs_drive(format!("{} needs Drive: {TYPED}.", known.name())))
    }

    /// A page hears nothing of text that is put into an editor of its own making, and would
    /// send an empty message. Such an editor has parts, a plain field has none.
    fn is_page_editor(uia: &IUIAutomation2, field: &IUIAutomationElement) -> bool {
        unsafe {
            field.CurrentFrameworkId().is_ok_and(|name| name.to_string() == "Chrome")
                && uia.RawViewWalker().and_then(|walker| walker.GetFirstChildElement(field)).is_ok()
        }
    }

    /// Writes into an empty field and returns what it shows then. Text that is already
    /// there stays: `SetValue` would replace all of it, with its formatting, for good.
    fn fill(uia: &IUIAutomation2, known: &Known, text: &str) -> Result<String, Refusal> {
        if text.trim().is_empty() {
            return failed("There is nothing to write.");
        }
        let el = find(uia, known)?;
        if unsafe { el.CurrentIsPassword() }.map_or(true, |password| password.as_bool()) {
            return failed("Mini does not fill in passwords.");
        }
        let field = value_pattern(known, &el)?;
        if unsafe { field.CurrentIsReadOnly() }.is_ok_and(|locked| locked.as_bool()) {
            return failed(format!("{} cannot be changed.", known.name()));
        }
        match value_of(&field) {
            Ok(before) if before.is_empty() => {}
            Ok(_) => return needs_drive(format!("{} needs Drive: it already has text.", known.name())),
            Err(error) => return known.refused(&error, TYPED),
        }
        if is_page_editor(uia, &el) {
            return needs_drive(format!("{} needs Drive: {TYPED}.", known.name()));
        }
        if let Err(error) = unsafe { field.SetValue(&BSTR::from(text)) } {
            return known.refused(&error, TYPED);
        }
        let mut now = String::new();
        let reacted = settles(&el, || {
            now = value_of(&field)?;
            Ok(!now.is_empty())
        })?;
        if reacted && now.is_empty() {
            return known.gone();
        }
        // An empty editor shows its parts only once it has text.
        let unheard = is_page_editor(uia, &el);
        if unheard {
            let _ = unsafe { field.SetValue(&BSTR::new()) };
        }
        if now.is_empty() || unheard {
            return needs_drive(format!("{} needs Drive: {TYPED}.", known.name()));
        }
        Ok(now)
    }

    fn unfill(uia: &IUIAutomation2, known: &Known, written: &str) -> Result<String, Refusal> {
        let el = find(uia, known)?;
        let field = value_pattern(known, &el)?;
        if value_of(&field).map_or(true, |now| now != written) {
            return needs_drive(format!("{} needs Drive: its text has changed.", known.name()));
        }
        if let Err(error) = unsafe { field.SetValue(&BSTR::new()) } {
            return known.refused(&error, TYPED);
        }
        if !settles(&el, || Ok(value_of(&field)?.is_empty()))? {
            return failed(format!("{} did not change.", known.name()));
        }
        Ok(format!("Emptied {}.", known.name()))
    }

    /// Scrolls the largest part that can move, of those that show, three small steps a notch.
    fn scroll(uia: &IUIAutomation2, window: Option<u64>, dx: i32, dy: i32) -> Result<String, Refusal> {
        let mut largest: Option<(i64, IUIAutomationElement, IUIAutomationScrollPattern)> = None;
        if let Some(window) = window {
            walk_controls(uia, root(uia, window)?, MOST_CONTROLS, READ_MS, |el| unsafe {
                let pattern = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId);
                let shows = el.CurrentIsOffscreen().is_ok_and(|hidden| !hidden.as_bool());
                if let (true, Ok(pattern), Ok(rect)) = (shows, pattern, el.CurrentBoundingRectangle()) {
                    let moves = if dy != 0 { pattern.CurrentVerticallyScrollable() } else { pattern.CurrentHorizontallyScrollable() };
                    let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
                    if moves.is_ok_and(|moves| moves.as_bool()) && largest.as_ref().map_or(true, |(size, ..)| area > *size) {
                        largest = Some((area, el.clone(), pattern));
                    }
                }
                true
            });
        }
        let Some((_, el, area)) = largest else { return needs_drive(NEEDS_MOUSE) };
        let amount = |units: i32| match units.signum() {
            1 => ScrollAmount_SmallIncrement,
            -1 => ScrollAmount_SmallDecrement,
            _ => ScrollAmount_NoAmount,
        };
        let (across, down): (ScrollAmount, ScrollAmount) = (amount(dx), amount(dy));
        let place = || unsafe {
            if dy != 0 { area.CurrentVerticalScrollPercent() } else { area.CurrentHorizontalScrollPercent() }
        };
        const NO_FURTHER: &str = "It does not scroll any further.";
        let Ok(before) = place() else { return needs_drive(NEEDS_MOUSE) };
        let at_its_end = if (if dy != 0 { dy } else { dx }) > 0 { before > 99.9 } else { before < 0.1 };
        for gone in 0..(dx.unsigned_abs().max(dy.unsigned_abs()) / 40).clamp(1, 60) {
            let Err(error) = (unsafe { area.Scroll(across, down) }) else { continue };
            // Some parts refuse to go on once they are at their end.
            if gone > 0 {
                break;
            }
            return match error.code().0 as u32 {
                UIA_E_TIMEOUT => failed(NO_ANSWER),
                UIA_E_ELEMENTNOTAVAILABLE => failed("It is not there any more."),
                _ if at_its_end => failed(NO_FURTHER),
                _ => needs_drive(NEEDS_MOUSE),
            };
        }
        if !settles(&el, || Ok(place()? != before))? {
            return failed(NO_FURTHER);
        }
        Ok("Scrolled.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use automater_wingsuit_core::Rect;

    #[test]
    fn a_background_step_never_falls_through_to_the_real_mouse_or_keyboard() {
        let (left, right) = (MouseButton::Left, MouseButton::Right);
        let text = || "hello".to_string();
        for (command, expected) in [
            (Command::PressElement { ref_id: 4 }, Step::Press(4)),
            (Command::Click { x: 7, y: 9, button: left, count: 1 }, Step::PressAt(7, 9)),
            (Command::TypeElement { ref_id: 4, text: text() }, Step::Fill(4, "hello")),
            (Command::Scroll { x: 7, y: 9, dx: 0, dy: 240 }, Step::Scroll { x: 7, y: 9, dx: 0, dy: 240 }),
            // How the undo list takes typed text back.
            (Command::Press { chord: "ctrl+z".into() }, Step::Unfill),
            (Command::Press { chord: "enter".into() }, Step::NeedsDrive(NEEDS_KEYBOARD)),
            (Command::Type { text: text() }, Step::NeedsDrive(NEEDS_KEYBOARD)),
            (Command::HoldKey { key: "shift".into() }, Step::NeedsDrive(NEEDS_KEYBOARD)),
            (Command::ReleaseKey { key: "shift".into() }, Step::NeedsDrive(NEEDS_KEYBOARD)),
            // Whoever has the focus gets the keys that the person presses.
            (Command::FocusElement { ref_id: 4 }, Step::NeedsDrive(NEEDS_KEYBOARD)),
            (Command::Click { x: 7, y: 9, button: right, count: 1 }, Step::NeedsDrive(NEEDS_MOUSE)),
            (Command::Click { x: 7, y: 9, button: left, count: 2 }, Step::NeedsDrive(NEEDS_MOUSE)),
            (Command::Move { x: 7, y: 9 }, Step::NeedsDrive(NEEDS_MOUSE)),
            (Command::Drag { x1: 1, y1: 1, x2: 7, y2: 9 }, Step::NeedsDrive(NEEDS_MOUSE)),
            (Command::HoldMouse { button: left }, Step::NeedsDrive(NEEDS_MOUSE)),
            (Command::ReleaseMouse, Step::NeedsDrive(NEEDS_MOUSE)),
        ] {
            assert_eq!(step(&command), Some(expected), "{command:?}");
        }
    }

    /// A question about "press Send" stays with that button. By the time of the yes, another
    /// read may show a different control at the same place.
    #[test]
    fn a_click_stands_for_the_smallest_control_that_was_shown_around_this_middle() {
        let control = |ref_id, label: &str, (x, y, width, height)| SemanticElement {
            ref_id,
            role: "button".into(),
            label: label.into(),
            bounds: Rect { x, y, width, height },
            enabled: true,
            focused: false,
            sensitive: false,
            value_preview: None,
        };
        let app = BackgroundApp::default();
        let click = |x, y| Command::Click { x, y, button: MouseButton::Left, count: 1 };
        assert_eq!(app.control_for(&click(50, 50)), Err(NEEDS_MOUSE));
        let (page, send) = (control(1, "Page", (0, 0, 100, 100)), control(2, "Send", (40, 40, 20, 20)));
        app.saw(&[page.clone(), send.clone()]);
        assert_eq!(app.control_for(&click(50, 50)), Ok(Some(send)));
        assert_eq!(app.control_for(&click(51, 50)), Err(NEEDS_MOUSE));
        assert_eq!(app.control_for(&Command::Move { x: 50, y: 50 }), Err(NEEDS_MOUSE));
        assert_eq!(app.control_for(&Command::Press { chord: "enter".into() }), Err(NEEDS_KEYBOARD));
        assert_eq!(app.control_for(&Command::PressElement { ref_id: 1 }), Ok(Some(page)));
        assert_eq!(app.control_for(&Command::PressElement { ref_id: 3 }), Ok(None));
        assert_eq!(app.control_for(&Command::TypeElement { ref_id: 1, text: "Hi".into() }), Ok(None));
        app.saw(&[]);
        assert_eq!(app.control_for(&click(50, 50)), Err(NEEDS_MOUSE));
    }

    #[test]
    fn a_command_without_mouse_or_keyboard_runs_as_in_every_other_mode() {
        for command in [
            Command::Open { target: "https://example.com".into() },
            Command::Wait { ms: 10 },
            Command::Say { text: "Hi".into() },
            Command::Done { summary: "Done".into() },
            Command::PointLane { instruction: "the red button".into() },
        ] {
            assert_eq!(step(&command), None, "{command:?}");
        }
    }
}
