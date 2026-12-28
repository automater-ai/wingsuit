// SPDX-License-Identifier: MPL-2.0
//! Learning is scoped to one verified paste. The hotkey never observes edits.

use crate::{
    dictation::Notify,
    dictionary::Dictionary,
    paste::{self, Target},
};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub const fn supported() -> bool {
    cfg!(windows)
}

struct Generation {
    enabled: bool,
    number: u64,
}

pub struct Learning {
    generation: Mutex<Generation>,
    #[cfg(windows)]
    observing: std::sync::atomic::AtomicBool,
}

impl Learning {
    pub fn new(enabled: bool) -> Self {
        Self {
            generation: Mutex::new(Generation { enabled, number: 0 }),
            #[cfg(windows)]
            observing: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn generation(&self) -> MutexGuard<'_, Generation> {
        self.generation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut generation = self.generation();
        if generation.enabled != enabled {
            generation.enabled = enabled;
            generation.number = generation.number.wrapping_add(1);
        }
    }

    pub fn next_take(self: &Arc<Self>) -> Session {
        let mut generation = self.generation();
        generation.number = generation.number.wrapping_add(1);
        Session {
            #[cfg(any(windows, test))]
            learning: Arc::clone(self),
            #[cfg(any(windows, test))]
            number: generation.number,
        }
    }
}

pub struct Session {
    #[cfg(any(windows, test))]
    learning: Arc<Learning>,
    #[cfg(any(windows, test))]
    number: u64,
}

impl Session {
    /// Set up the observer while final recognition is running for a hotkey take
    /// (destination already owns focus). For pill takes that must refocus from
    /// Mini first, [`prepare_with_refocus`] defers observer preparation until
    /// AFTER verified refocus inside [`PreparedPaste::deliver_with_learning`].
    pub fn prepare(
        &self,
        target: Option<Target>,
        dictionary: &Arc<Dictionary>,
        notify: &Notify,
    ) -> PreparedPaste {
        self.prepare_with_refocus(target, false, dictionary, notify)
    }

    pub fn prepare_with_refocus(
        &self,
        target: Option<Target>,
        refocus_from_self: bool,
        _dictionary: &Arc<Dictionary>,
        _notify: &Notify,
    ) -> PreparedPaste {
        PreparedPaste {
            target,
            refocus_from_self,
            #[cfg(windows)]
            observer: if refocus_from_self {
                None
            } else {
                native::prepare(self, target, _dictionary, _notify)
            },
            #[cfg(windows)]
            deferred: refocus_from_self.then(|| DeferredObserver {
                session: Session {
                    learning: Arc::clone(&self.learning),
                    number: self.number,
                },
                dictionary: Arc::clone(_dictionary),
                notify: Arc::clone(_notify),
            }),
        }
    }

    #[cfg(any(windows, test))]
    fn active(&self) -> bool {
        let state = self.learning.generation();
        self.matches(&state)
    }

    #[cfg(any(windows, test))]
    fn matches(&self, state: &Generation) -> bool {
        state.enabled && self.number == state.number
    }
}

#[cfg(windows)]
struct DeferredObserver {
    session: Session,
    dictionary: Arc<Dictionary>,
    notify: Notify,
}

pub struct PreparedPaste {
    target: Option<Target>,
    refocus_from_self: bool,
    #[cfg(windows)]
    observer: Option<native::Observer>,
    #[cfg(windows)]
    deferred: Option<DeferredObserver>,
}

impl PreparedPaste {
    /// Delivers `text` and arms correction learning ONLY when `allow_learning`
    /// is true (no snippet expansion and no non-`Raw` Format Lens transformation).
    /// For pill takes (`refocus_from_self == true`), refocuses first and arms
    /// the UIA observer only after verified focus transfer.
    pub fn deliver_with_learning(self, text: &str, allow_learning: bool) -> bool {
        if self.refocus_from_self {
            let Some(dest) = self.target.filter(|t| paste::is_target_live(*t)) else {
                return false;
            };
            if !paste::refocus_if_self_foreground(dest) {
                return false;
            }
            #[cfg(windows)]
            let report = if allow_learning {
                self.deferred
                    .and_then(|d| native::prepare(&d.session, Some(dest), &d.dictionary, &d.notify))
                    .and_then(|observer| observer.begin_paste(text))
            } else {
                None
            };
            let _ = allow_learning;
            let pasted = paste::paste_take(Some(dest), text);
            #[cfg(windows)]
            if let Some(report) = report {
                let _ = report.send(pasted);
            }
            pasted
        } else {
            #[cfg(windows)]
            let report = if allow_learning {
                self.observer.and_then(|observer| observer.begin_paste(text))
            } else {
                None
            };
            let _ = allow_learning;
            let pasted = paste::paste_take(self.target, text);
            #[cfg(windows)]
            if let Some(report) = report {
                let _ = report.send(pasted);
            }
            pasted
        }
    }
}

#[cfg(any(windows, test))]
fn whole_spelling(text: &str) -> bool {
    let count = text.chars().count();
    (3..=32).contains(&count)
        && text.chars().all(char::is_alphabetic)
        && !text.chars().all(char::is_uppercase)
}

#[cfg(any(windows, test))]
fn similar_spelling(old: &str, new: &str) -> bool {
    if !whole_spelling(new) {
        return false;
    }
    let old: Vec<_> = old.to_lowercase().chars().collect();
    let new: Vec<_> = new.to_lowercase().chars().collect();
    if old == new || old.first() != new.first() || old.len().abs_diff(new.len()) > 1 {
        return false;
    }
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let a = &old[prefix..];
    let b = &new[prefix..];
    match (a, b) {
        ([_, rest @ ..], _) if a.len() == b.len() + 1 => rest == b,
        (_, [_, rest @ ..]) if b.len() == a.len() + 1 => rest == a,
        ([first, second, rest @ ..], [other_first, other_second, other_rest @ ..])
            if first == other_second && second == other_first =>
        {
            rest == other_rest
        }
        ([_, rest @ ..], [_, other_rest @ ..]) => rest == other_rest,
        _ => false,
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicBool, AtomicU8, Ordering},
            mpsc::{self, Receiver, Sender},
        },
        thread,
        time::{Duration, Instant},
    };
    use automater_std::grapheme::UnicodeSegmentation;
    use windows::{
        core::{implement, Ref, Result, BOOL},
        Win32::{
            Foundation::HWND,
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED, SAFEARRAY,
                },
                Ole::{SafeArrayDestroy, SafeArrayGetElement},
                Variant::{VariantClear, VARIANT, VT_BOOL},
            },
            UI::Accessibility::{
                CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
                IUIAutomationEventHandler, IUIAutomationEventHandler_Impl,
                IUIAutomationFocusChangedEventHandler, IUIAutomationFocusChangedEventHandler_Impl,
                IUIAutomationTextPattern, IUIAutomationTextRange,
                TextPatternRangeEndpoint_End as END, TextPatternRangeEndpoint_Start as START,
                TextUnit_Character, TreeScope_Element, UIA_DocumentControlTypeId,
                UIA_EditControlTypeId, UIA_IsReadOnlyAttributeId, UIA_TextPatternId,
                UIA_Text_TextChangedEventId, UIA_EVENT_ID,
            },
        },
    };

    const MAX_PASTE_UNITS: usize = 256;
    const MAX_CONTEXT: i32 = 288;
    const ARM_WAIT: Duration = Duration::from_millis(160);
    const PREPARATION_EXPIRY: Duration = Duration::from_secs(10);
    const POLL: Duration = Duration::from_millis(65);
    const CARET_GRACE: Duration = Duration::from_millis(350);
    const SETTLE: Duration = Duration::from_millis(650);
    const EXPIRE: Duration = Duration::from_secs(8);

    struct ObserveLease(Arc<Learning>);

    impl Drop for ObserveLease {
        fn drop(&mut self) {
            self.0.observing.store(false, Ordering::Release);
        }
    }

    pub(super) struct Observer {
        transcript: Sender<String>,
        armed: Receiver<()>,
        report: Sender<bool>,
    }

    impl Observer {
        pub(super) fn begin_paste(self, text: &str) -> Option<Sender<bool>> {
            if text.is_empty()
                || text.encode_utf16().count() > MAX_PASTE_UNITS
                || text.chars().any(char::is_control)
            {
                return None;
            }
            self.transcript.send(text.to_owned()).ok()?;
            self.armed.recv_timeout(ARM_WAIT).ok()?;
            Some(self.report)
        }
    }

    pub(super) fn prepare(
        session: &Session,
        target: Option<Target>,
        dictionary: &Arc<Dictionary>,
        notify: &Notify,
    ) -> Option<Observer> {
        let target = target?;
        if paste::foreground() != Some(target) {
            return None;
        }
        if target.process_id == std::process::id()
            || target.process_id == 0
            || !session.active()
            || session.learning.observing.swap(true, Ordering::AcqRel)
        {
            return None;
        }
        let lease = ObserveLease(Arc::clone(&session.learning));
        let session = Session {
            learning: Arc::clone(&session.learning),
            number: session.number,
        };
        let dictionary = Arc::clone(dictionary);
        let notify = Arc::clone(notify);
        let (transcript, request) = mpsc::channel::<String>();
        let (ready, armed) = mpsc::sync_channel(0);
        let (report, outcome) = mpsc::channel();
        thread::Builder::new()
            .name("mini-correction".into())
            .spawn(move || {
                let _lease = lease;
                // COM and all provider calls belong to this dedicated MTA.
                // No references from this apartment reach the paste thread.
                let Some(_apartment) = Apartment::start() else {
                    return;
                };
                let Some(control) = (unsafe { Control::arm(target) }) else {
                    return;
                };
                let Some(paste_event) = (unsafe { PasteEvent::register(&control) }) else {
                    return;
                };
                let Ok(text) = request.recv_timeout(PREPARATION_EXPIRY) else {
                    return;
                };
                if !session.active() || !control.current() {
                    return;
                }
                let Some(before) =
                    (unsafe { control.selection() }).filter(|range| unsafe { collapsed(range) })
                else {
                    return;
                };
                if !control.current() || !session.active() {
                    return;
                }
                // UIA can send queued focus notifications when subscribing.
                // The checked caret above establishes the observation baseline.
                control.focus.arm();
                if !control.current() {
                    return;
                }
                paste_event.seen.store(false, Ordering::Release);
                if ready.send(()).is_err() {
                    return;
                }
                if outcome.recv_timeout(Duration::from_secs(2)) != Ok(true)
                    || !session.active()
                    || !control.current()
                {
                    return;
                }
                if !paste_event.seen.load(Ordering::Acquire) {
                    thread::sleep(POLL);
                    if !paste_event.seen.load(Ordering::Acquire) {
                        return;
                    }
                }
                drop(paste_event);
                let Some(change) = (unsafe { control.observe_paste(&session, &before, &text) })
                else {
                    return;
                };
                if !control.current() {
                    return;
                }
                let persisted = {
                    let generation = session.learning.generation();
                    session.matches(&generation)
                        && !control.focus.lost()
                        && paste::foreground() == Some(target)
                        && dictionary.learn(change.0, change.1).unwrap_or(false)
                };
                if persisted {
                    notify();
                }
            })
            .ok()?;
        Some(Observer { transcript, armed, report })
    }

    struct Apartment;

    impl Apartment {
        fn start() -> Option<Self> {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()? };
            Some(Self)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    // After arming, a distinct focus event invalidates the session even if
    // focus returns between polls. Only compare the sender's opaque ID.
    #[implement(IUIAutomationFocusChangedEventHandler)]
    struct FocusChange(Arc<FocusWatch>, Vec<i32>);

    impl IUIAutomationFocusChangedEventHandler_Impl for FocusChange_Impl {
        fn HandleFocusChangedEvent(&self, sender: Ref<'_, IUIAutomationElement>) -> Result<()> {
            if self.0.watching() && sender.as_ref().and_then(runtime_id).as_ref() != Some(&self.1) {
                self.0.lose();
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct FocusWatch(AtomicU8);

    impl FocusWatch {
        const WATCHING: u8 = 1;
        const LOST: u8 = 2;

        fn arm(&self) {
            self.0.store(Self::WATCHING, Ordering::Release);
        }

        fn watching(&self) -> bool {
            self.0.load(Ordering::Acquire) == Self::WATCHING
        }

        fn lose(&self) {
            let _ = self.0.compare_exchange(
                Self::WATCHING, Self::LOST, Ordering::AcqRel, Ordering::Acquire,
            );
        }

        fn lost(&self) -> bool {
            self.0.load(Ordering::Acquire) == Self::LOST
        }
    }

    // A provider must also signal a text change during the paste. This
    // short-lived event subscription is scoped to the verified element.
    #[implement(IUIAutomationEventHandler)]
    struct PasteChanged(Arc<AtomicBool>);

    impl IUIAutomationEventHandler_Impl for PasteChanged_Impl {
        fn HandleAutomationEvent(
            &self,
            _sender: Ref<'_, IUIAutomationElement>,
            event: UIA_EVENT_ID,
        ) -> Result<()> {
            if event == UIA_Text_TextChangedEventId {
                self.0.store(true, Ordering::Release);
            }
            Ok(())
        }
    }

    struct PasteEvent<'a> {
        control: &'a Control,
        seen: Arc<AtomicBool>,
        handler: IUIAutomationEventHandler,
    }

    impl<'a> PasteEvent<'a> {
        unsafe fn register(control: &'a Control) -> Option<Self> {
            let seen = Arc::new(AtomicBool::new(false));
            let handler = PasteChanged(Arc::clone(&seen)).into();
            control
                .uia
                .AddAutomationEventHandler(
                    UIA_Text_TextChangedEventId,
                    &control.element,
                    TreeScope_Element,
                    None::<&IUIAutomationCacheRequest>,
                    &handler,
                )
                .ok()?;
            Some(Self {
                control,
                seen,
                handler,
            })
        }
    }

    impl Drop for PasteEvent<'_> {
        fn drop(&mut self) {
            let _ = unsafe {
                self.control.uia.RemoveAutomationEventHandler(
                    UIA_Text_TextChangedEventId,
                    &self.control.element,
                    &self.handler,
                )
            };
        }
    }

    struct Control {
        uia: IUIAutomation2,
        element: IUIAutomationElement,
        pattern: IUIAutomationTextPattern,
        target: Target,
        focus: Arc<FocusWatch>,
        handler: IUIAutomationFocusChangedEventHandler,
    }

    impl Drop for Control {
        fn drop(&mut self) {
            let _ = unsafe { self.uia.RemoveFocusChangedEventHandler(&self.handler) };
        }
    }

    impl Control {
        unsafe fn arm(target: Target) -> Option<Self> {
            let uia: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            uia.SetConnectionTimeout(120).ok()?;
            uia.SetTransactionTimeout(120).ok()?;
            let focus = Arc::new(FocusWatch::default());
            let element = uia.GetFocusedElement().ok()?;
            let control_type = element.CurrentControlType().ok()?;
            if control_type != UIA_EditControlTypeId && control_type != UIA_DocumentControlTypeId {
                return None;
            }
            if !safe_control(&element, target) || !in_target_window(&uia, &element, target) {
                return None;
            }
            let pattern = element.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
            let handler = FocusChange(Arc::clone(&focus), runtime_id(&element)?).into();
            uia.AddFocusChangedEventHandler(None::<&IUIAutomationCacheRequest>, &handler)
                .ok()?;
            let control = Self {
                uia,
                element,
                pattern,
                target,
                focus,
                handler,
            };
            control.current().then_some(control)
        }

        fn current(&self) -> bool {
            if self.focus.lost() || paste::foreground() != Some(self.target) {
                return false;
            }
            unsafe {
                self.uia.GetFocusedElement().ok().is_some_and(|focused| {
                    self.uia
                        .CompareElements(&focused, &self.element)
                        .is_ok_and(|same| same.as_bool())
                        && safe_control(&focused, self.target)
                        && !self.focus.lost()
                        && paste::foreground() == Some(self.target)
                })
            }
        }

        unsafe fn selection(&self) -> Option<IUIAutomationTextRange> {
            let selections = self.pattern.GetSelection().ok()?;
            if selections.Length().ok()? != 1 {
                return None;
            }
            let range = selections.GetElement(0).ok()?;
            is_editable(&range).then_some(range)
        }

        unsafe fn observe_paste(
            &self,
            session: &Session,
            before: &IUIAutomationTextRange,
            text: &str,
        ) -> Option<(String, String)> {
            let after = self.selection()?;
            if !collapsed(&after) {
                return None;
            }
            let pasted = after.Clone().ok()?;
            // Reconstruct from the new caret and independently compare
            // against both insertion endpoints. Providers that count
            // characters differently or invalidate old ranges safely fail.
            let count = i32::try_from(text.chars().count()).ok()?;
            if pasted
                .MoveEndpointByUnit(START, TextUnit_Character, -count)
                .ok()?
                != -count
                || !same_endpoint(&pasted, START, before, START)
                || !same_endpoint(&pasted, END, &after, START)
                || !is_editable(&pasted)
                || !self.current()
                || snapshot(&pasted).as_deref() != Some(text)
            {
                return None;
            }

            let expiry = Instant::now() + EXPIRE;
            let mut edit = None;
            let mut pending: Option<(String, Instant)> = None;
            let mut caret_unsettled_since = None;
            while Instant::now() < expiry {
                thread::sleep(POLL);
                if !session.active() || !self.current() || !is_editable(&pasted) {
                    break;
                }
                let selected = self.selection()?;
                if !self.current() {
                    break;
                }
                let value = snapshot(&pasted)?;
                if value == text {
                    edit = if collapsed(&selected) {
                        None
                    } else {
                        Edit::selected(&pasted, &selected, text)
                    };
                    pending = None;
                    caret_unsettled_since = None;
                    continue;
                }

                let edit = edit.as_ref()?;
                let new_word = value.strip_prefix(edit.prefix)?.strip_suffix(edit.suffix)?;
                if !collapsed(&selected) || !edit.caret_at_word_end(&pasted, &selected) {
                    // A provider can report the edit before it reports the new caret.
                    // Restart the stability check once those observations agree.
                    pending = None;
                    if caret_unsettled_since.get_or_insert_with(Instant::now).elapsed() >= CARET_GRACE {
                        return None;
                    }
                    continue;
                }
                caret_unsettled_since = None;
                if !similar_spelling(edit.spoken, new_word) {
                    pending = None;
                    continue;
                }
                match &pending {
                    Some((word, since)) if word == new_word => {
                        if since.elapsed() >= SETTLE && session.active() && self.current() {
                            return Some((edit.spoken.to_owned(), word.clone()));
                        }
                    }
                    _ => pending = Some((new_word.to_owned(), Instant::now())),
                }
            }
            None
        }
    }

    unsafe fn safe_control(element: &IUIAutomationElement, target: Target) -> bool {
        element.CurrentProcessId().ok() == Some(target.process_id as i32)
            && element.CurrentHasKeyboardFocus().ok() == Some(BOOL(1))
            && element.CurrentIsEnabled().ok() == Some(BOOL(1))
            && element.CurrentIsPassword().ok() == Some(BOOL(0))
    }

    unsafe fn in_target_window(
        uia: &IUIAutomation2,
        element: &IUIAutomationElement,
        target: Target,
    ) -> bool {
        let Ok(walker) = uia.RawViewWalker() else {
            return false;
        };
        let mut current = element.clone();
        for _ in 0..24 {
            if current.CurrentNativeWindowHandle().ok() == Some(HWND(target.window as *mut _)) {
                return true;
            }
            let Ok(parent) = walker.GetParentElement(&current) else {
                return false;
            };
            current = parent;
        }
        false
    }

    struct RuntimeIdArray(*mut SAFEARRAY);

    impl Drop for RuntimeIdArray {
        fn drop(&mut self) {
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }

    fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
        let raw = unsafe { element.GetRuntimeId().ok()? };
        if raw.is_null() {
            return None;
        }
        let array = RuntimeIdArray(raw);
        let info = unsafe { &*raw };
        if info.cDims != 1 || info.cbElements != std::mem::size_of::<i32>() as u32 {
            return None;
        }
        let bounds = &info.rgsabound[0];
        if !(1..=64).contains(&bounds.cElements) {
            return None;
        }
        (0..bounds.cElements).map(|offset| {
            let index = bounds.lLbound.checked_add(offset as i32)?;
            let mut value = 0i32;
            unsafe { SafeArrayGetElement(array.0, &index, (&mut value as *mut i32).cast()).ok()? };
            Some(value)
        }).collect()
    }

    unsafe fn is_editable(range: &IUIAutomationTextRange) -> bool {
        let Ok(mut attribute): Result<VARIANT> = range.GetAttributeValue(UIA_IsReadOnlyAttributeId)
        else {
            return false;
        };
        let kind = &attribute.Anonymous.Anonymous;
        let editable = kind.vt == VT_BOOL && kind.Anonymous.boolVal.0 == 0;
        let _ = VariantClear(&mut attribute);
        editable
    }

    unsafe fn snapshot(range: &IUIAutomationTextRange) -> Option<String> {
        let text = range.GetText(MAX_CONTEXT).ok()?;
        if text.len() >= MAX_CONTEXT as usize {
            return None;
        }
        String::from_utf16(&text).ok()
    }

    unsafe fn collapsed(range: &IUIAutomationTextRange) -> bool {
        same_endpoint(range, START, range, END)
    }

    unsafe fn same_endpoint(
        left: &IUIAutomationTextRange,
        left_endpoint: windows::Win32::UI::Accessibility::TextPatternRangeEndpoint,
        right: &IUIAutomationTextRange,
        right_endpoint: windows::Win32::UI::Accessibility::TextPatternRangeEndpoint,
    ) -> bool {
        left.CompareEndpoints(left_endpoint, right, right_endpoint)
            .ok()
            == Some(0)
    }

    struct Edit<'a> {
        prefix: &'a str,
        spoken: &'a str,
        suffix: &'a str,
    }

    impl<'a> Edit<'a> {
        unsafe fn selected(
            pasted: &IUIAutomationTextRange,
            selection: &IUIAutomationTextRange,
            text: &'a str,
        ) -> Option<Self> {
            // Prove containment before reading a single selection character.
            if pasted.CompareEndpoints(START, selection, START).ok()? >= 0
                || pasted.CompareEndpoints(END, selection, END).ok()? <= 0
            {
                return None;
            }
            let prefix = pasted.Clone().ok()?;
            prefix.MoveEndpointByRange(END, selection, START).ok()?;
            let word = snapshot(selection)?;
            let offset = snapshot(&prefix)?.len();
            if !whole_spelling(&word)
                || !text.get(offset..)?.starts_with(&word)
                || !text
                    .split_word_bound_indices()
                    .any(|(start, token)| start == offset && token == word)
            {
                return None;
            }
            Some(Self {
                prefix: text.get(..offset)?,
                spoken: text.get(offset..offset + word.len())?,
                suffix: text.get(offset + word.len()..)?,
            })
        }

        unsafe fn caret_at_word_end(
            &self,
            pasted: &IUIAutomationTextRange,
            selection: &IUIAutomationTextRange,
        ) -> bool {
            let Ok(suffix) = pasted.Clone() else {
                return false;
            };
            let count = self.suffix.chars().count() as i32;
            suffix.MoveEndpointByRange(START, pasted, END).is_ok()
                && suffix
                    .MoveEndpointByUnit(START, TextUnit_Character, -count)
                    .ok()
                    == Some(-count)
                && same_endpoint(&suffix, START, selection, START)
        }
    }

    #[cfg(test)]
    #[test]
    fn startup_notifications_do_not_cancel_and_lost_focus_stays_lost() {
        let focus = FocusWatch::default();
        focus.lose();
        assert!(!focus.lost());
        focus.arm();
        assert!(focus.watching());
        focus.lose();
        focus.lose();
        assert!(!focus.watching());
        assert!(focus.lost());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_out_and_the_next_take_invalidate_existing_observers() {
        let learning = Arc::new(Learning::new(true));
        let first = learning.next_take();
        assert!(first.active());
        let next = learning.next_take();
        assert!(!first.active());
        learning.set_enabled(false);
        assert!(!next.active());
        learning.set_enabled(true);
        assert!(!next.active());
        assert!(learning.next_take().active());
    }

    #[test]
    fn only_close_single_word_spelling_replacements_qualify() {
        assert!(similar_spelling("Notpad", "Notepad"));
        assert!(similar_spelling("Mnii", "Mini"));
        assert!(similar_spelling("Nótpad", "Nótpat"));
        assert!(!similar_spelling("notepad", "NOTEPAD"));
        assert!(!similar_spelling("hello", "hello world"));
        assert!(!similar_spelling("start", "stop"));
        assert!(!similar_spelling("hello", "jello"));
    }
}
