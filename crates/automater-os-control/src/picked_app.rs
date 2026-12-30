// SPDX-License-Identifier: Apache-2.0
//! One app that the person picked, on the real screen: the picture shows this app and nothing
//! else, and a click or a key that would go to another one is not sent. Or all of them, as if
//! Mini itself had no window there.

use crate::{
    native_driver::{go_on, pointer},
    privacy::ProcessIdentity,
};
use automater_std::err::{bail, Result};
use automater_wingsuit_core::{Command, SemanticTree};
#[cfg(any(target_os = "linux", test))]
use automater_wingsuit_core::Rect;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Told when the picked app does not come to the front or another app lies over the place.
pub const APP_OUT_OF_REACH: &str = "The app you picked could not be reached. Bring it to the front and try again.";

/// Told when a window of Mini itself lies over the place and does not let the step through.
pub const MINI_IN_THE_WAY: &str = "Mini is in the way. Move it, then try again.";

static APP_WINDOWS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// A window of this program that shows something foreign, like a website, counts as an app like any
/// other for as long as this is on. Windows: its handle. Linux: its X11 number. Mac: its `NSWindow`.
pub fn count_as_app(window: u64, on: bool) {
    let mut apps = APP_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    if on {
        apps.insert(window);
    } else {
        apps.remove(&window);
    }
}

pub(crate) fn counts_as_app(window: u64) -> bool {
    APP_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).contains(&window)
}

/// How long the app may take to come to the front.
const FORWARD: Duration = Duration::from_secs(1);

/// The way of the mouse to an app. Mini stays on top of all apps, and what one has under it
/// must be reached all the same.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct Way {
    /// Where the mouse has to reach the app. A step ends at the last one.
    places: Vec<(i32, i32)>,
    /// Windows of this very program that let the step through until this is dropped.
    windows: Vec<native::Own>,
    /// Also through those that do not stay on top. The picked app comes to the front of them.
    #[cfg_attr(not(windows), allow(dead_code))]
    all: bool,
}

/// The app as the person picked it: its window, and the program that the window belonged to.
pub(crate) struct PickedApp {
    // A Mac tells apps apart by their program alone.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    window: u64,
    process: ProcessIdentity,
    #[cfg(windows)]
    place: std::sync::Arc<crate::BackgroundApp>,
    #[cfg(windows)]
    reader: crate::background::Background,
}

impl PickedApp {
    pub(crate) fn new(window: u64, process: ProcessIdentity) -> Self {
        #[cfg(windows)]
        let place = std::sync::Arc::<crate::BackgroundApp>::default();
        Self {
            window,
            process,
            #[cfg(windows)]
            reader: crate::background::Background::new(place.clone()),
            #[cfg(windows)]
            place,
        }
    }

    /// What the app has at these places and what has the focus in it, or without a place all of it.
    /// If another app or Mini itself lies over it, only the list of the app tells, and that can
    /// end early.
    pub(crate) fn look(&self, places: &[(i32, i32)]) -> Result<SemanticTree> {
        #[cfg(windows)]
        if self.gets(&like(places)) {
            return crate::native_driver::win::look(places, Some(&|window| self.owns(window)));
        }
        #[cfg(target_os = "linux")]
        return self.look_at(places);
        #[cfg(target_os = "macos")]
        return self.pid().map_or_else(|| Ok(SemanticTree::default()), |pid| crate::mac_tree::look_now(Some(pid), places));
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = places;
            self.read()
        }
    }

    /// The same once a step at these places, or without one a key, gets to the app. An error
    /// inside: it gets there, but the app does not tell what is there.
    pub(crate) fn reach(&self, places: &[(i32, i32)], stops: usize) -> Result<Result<SemanticTree>> {
        let step = like(places);
        let (_, _way) = self.aim(&step, stops)?;
        let there = self.look(places);
        // If something came in between, that was the wrong look.
        if !self.gets(&step) {
            bail!(APP_OUT_OF_REACH);
        }
        Ok(there)
    }

    fn gets(&self, step: &Command) -> bool {
        stays_inside(step, |x, y| self.at(x, y), self.pointer(), self.in_front())
    }

    /// The step the way it has to go out, with the app in front if the step needs that. `stops`
    /// were counted when it began. An error: another app would get it.
    pub(crate) fn aim(&self, command: &Command, stops: usize) -> Result<(Command, Way)> {
        go_on(stops)?;
        let mut command = command.clone();
        // "Scroll down" comes with the place of the pointer, and that can be anywhere.
        if let Command::Scroll { x, y, .. } = &mut command {
            if let Some(app) = self.bounds().filter(|app| !app.contains(*x, *y) && !self.at(*x, *y)) {
                (*x, *y) = app.center();
            }
        }
        let mut way = Way { places: places(&command, self.pointer()), windows: Vec::new(), all: false };
        // Mini opens by itself while it works, and that can be right after this look.
        way.open();
        if self.gets(&command) {
            return Ok((command, way));
        }
        self.come_forward();
        let started = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(20));
            go_on(stops)?;
            if self.gets(&command) {
                // An app loses some of what it gets while it comes to the front.
                way.wait();
                go_on(stops)?;
                if self.gets(&command) {
                    return Ok((command, way));
                }
            }
            if started.elapsed() > FORWARD {
                bail!(APP_OUT_OF_REACH);
            }
            way.open();
        }
    }
}

/// The whole screen as if Mini itself had no window on it.
#[derive(Default)]
pub(crate) struct OtherApps {
    pointer: Mutex<Pointer>,
}

#[derive(Default)]
struct Pointer {
    /// Where the last step left it. Anywhere else the person put it.
    left_at: Option<(i32, i32)>,
    /// Where the person had it on Mini when somebody asked for its place.
    on_mini: Option<(i32, i32)>,
    /// A scroll that named a place on Mini went to this other one, and its undo does, too.
    scrolled: HashMap<(i32, i32), (i32, i32)>,
}

impl OtherApps {
    fn known(&self) -> MutexGuard<'_, Pointer> {
        self.pointer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The place of the pointer, for an order that names none.
    pub(crate) fn pointer(&self) -> Result<Option<(i32, i32)>> {
        let now = pointer()?;
        let by_hand = self.known().left_at != now;
        let on_mini = now.filter(|at| by_hand && mini_has(&[*at]));
        let mut known = self.known();
        known.on_mini = on_mini;
        now.and_then(|now| known.scrolled.remove(&now));
        Ok(now)
    }

    /// The step the way it has to go out, past the windows of Mini. `stops` were counted when it
    /// began. An error: Mini would get it.
    pub(crate) fn aim(&self, command: &Command, stops: usize) -> Result<(Command, Way)> {
        go_on(stops)?;
        let mut command = command.clone();
        let mut way = Way { places: places(&command, pointer().ok().flatten()), windows: Vec::new(), all: true };
        let on_mini = self.known().on_mini;
        let scrolls = match &command {
            Command::Scroll { x, y, .. } => Some((*x, *y)),
            _ => None,
        };
        let mut instead = scrolls.and_then(|named| self.known().scrolled.get(&named).copied());
        // Who says "click" with the pointer on Mini cannot see what lies there under it, and
        // "scroll down" means the app in use then.
        if instead.is_none() && on_mini.is_some() && way.places.first() == on_mini.as_ref() && mini_has(&way.places) {
            let app = native::in_use().map(|app| app.center());
            let (Some(named), Some(center)) = (scrolls, app) else { bail!(MINI_IN_THE_WAY) };
            instead = Some(center);
            self.known().scrolled.insert(named, center);
        }
        if let (Command::Scroll { x, y, .. }, Some(center)) = (&mut command, instead) {
            (*x, *y) = center;
            way.places = vec![center];
        }
        let started = Instant::now();
        loop {
            // Mini opens by itself while it works, and that can be right after this look.
            way.open();
            if !mini_has(&way.places) {
                return Ok((command, way));
            }
            if started.elapsed() > FORWARD {
                bail!(MINI_IN_THE_WAY);
            }
            std::thread::sleep(Duration::from_millis(20));
            go_on(stops)?;
        }
    }

    /// What is at these places once a step there gets past Mini. An error inside: it does, but
    /// nobody tells what is there.
    pub(crate) fn reach(&self, places: &[(i32, i32)], stops: usize) -> Result<Result<SemanticTree>> {
        let (_, _way) = self.aim(&like(places), stops)?;
        let there = native::look(places);
        // If Mini came in between, that was the wrong look.
        if mini_has(places) {
            bail!(MINI_IN_THE_WAY);
        }
        Ok(there)
    }

    /// The step went out, and the pointer is where that left it, unless the person has moved it
    /// since. The system rounds the places.
    pub(crate) fn moved(&self, way: &Way) {
        let end = way.places.last().copied();
        let is_there = |at: &(i32, i32)| end.is_some_and(|end| at.0.abs_diff(end.0).max(at.1.abs_diff(end.1)) <= 2);
        self.known().left_at = pointer().ok().flatten().filter(is_there);
    }
}

/// Whether a window of this very program has one of these places.
pub(crate) fn mini_has(places: &[(i32, i32)]) -> bool {
    places.iter().any(|&(x, y)| native::is_mini_at(x, y))
}

#[cfg(windows)]
pub(crate) use native::{mini_has_keyboard, paint_under_mini, window_in_use};

#[cfg(windows)]
mod native {
    use super::{PickedApp, Way};
    use crate::{
        driver::RawFrame,
        native_driver::win::{capture_screen, look as look_at, process_of, window_class, windows, windows_of, Shown},
        privacy::ProcessIdentity,
    };
    use automater_std::err::Result;
    use automater_wingsuit_core::{Rect, SemanticTree};
    use std::{
        mem::size_of,
        time::{Duration, Instant},
    };
    use windows::core::{w, PCWSTR};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_NCRENDERING_ENABLED,
                DWMWINDOWATTRIBUTE,
            },
            Gdi::{
                CombineRgn, CreateCompatibleBitmap, CreateCompatibleDC, CreateRectRgn, DeleteDC, DeleteObject,
                FillRgn, GetBitmapBits, GetCurrentObject, GetObjectW, GetStockObject, SelectClipRgn, SelectObject,
                SetStretchBltMode, SetWindowRgn, StretchBlt, BITMAP, BLACK_BRUSH, HALFTONE, HBITMAP, HBRUSH, HDC,
                HRGN, NULLREGION, OBJ_BITMAP, RGN_AND, RGN_COMBINE_MODE, RGN_DIFF, RGN_OR, SRCCOPY,
            },
        },
        Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS},
        UI::{
            Controls::SetWindowTheme,
            HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_MOUSE},
            WindowsAndMessaging::{
                GetAncestor, GetCursorPos, GetForegroundWindow, GetLastActivePopup, GetLayeredWindowAttributes,
                GetShellWindow, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect, IsIconic,
                SendMessageTimeoutW, SetForegroundWindow, WindowFromPoint, GA_ROOT, GA_ROOTOWNER, GWL_EXSTYLE,
                LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, SMTO_ABORTIFHUNG, SM_CXSCREEN, SM_CYSCREEN, WDA_NONE,
                WINDOW_EX_STYLE, WM_NULL, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT,
            },
        },
    };

    /// The window with everything that the app has the graphics card draw, like a web page.
    const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

    /// A window and where it was when it got its hole.
    pub(super) type Own = (HWND, RECT);

    impl PickedApp {
        /// The app that was in use before this program, while this one has the keyboard: somebody
        /// typed an order here or clicked on Allow.
        pub(crate) fn behind() -> Option<Self> {
            if !mini_has_keyboard() {
                return None;
            }
            let is_app = |window: &HWND| {
                let shell = ["Progman", "WorkerW"].contains(&window_class(*window).as_str());
                let helper = (style(*window) & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW)).0 != 0;
                let away = unsafe { IsIconic(*window) }.as_bool() || is_hidden(*window) || whole(*window).is_none();
                !shell && !helper && !away
            };
            let windows = windows_of(false).into_iter().map(hwnd);
            // The one in use before is the first, below all that always stay on top.
            let last = windows.filter(is_app).min_by_key(|window| (style(*window) & WS_EX_TOPMOST).0)?;
            Some(Self::new(last.0 as usize as u64, process_of(last)?))
        }

        /// The window, or none once it is closed: Windows gives its number to a new one.
        fn handle(&self) -> HWND {
            let window = hwnd(self.window);
            if process_of(window) == Some(self.process) { window } else { HWND::default() }
        }

        pub(crate) fn process(&self) -> Option<ProcessIdentity> {
            process_of(self.handle())
        }

        /// Whether a window is part of the app: a question or a menu of it is one, too.
        pub(crate) fn owns(&self, window: HWND) -> bool {
            let owner = |window| unsafe { GetAncestor(window, GA_ROOTOWNER) };
            let root = unsafe { GetAncestor(window, GA_ROOT) };
            if root.0.is_null() || self.handle().0.is_null() {
                return false;
            }
            // The folders and the taskbar are one program, and so are all apps from the Store.
            let shared = || {
                window_class(self.handle()) == "ApplicationFrameWindow"
                    || process_of(unsafe { GetShellWindow() }) == Some(self.process)
            };
            owner(root) == owner(self.handle()) || (process_of(root) == Some(self.process) && !shared())
        }

        pub(super) fn at(&self, x: i32, y: i32) -> bool {
            self.owns(unsafe { WindowFromPoint(POINT { x, y }) })
        }

        pub(super) fn in_front(&self) -> bool {
            self.owns(unsafe { GetForegroundWindow() })
        }

        pub(super) fn pointer(&self) -> Option<(i32, i32)> {
            let mut at = POINT::default();
            unsafe { GetCursorPos(&mut at) }.ok()?;
            Some((at.x, at.y))
        }

        pub(super) fn bounds(&self) -> Option<Rect> {
            bounds(self.handle())
        }

        pub(super) fn come_forward(&self) {
            // Windows lets a program do this only when the last input came from it. This one is
            // empty: it moves nothing and presses nothing.
            let input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
            let _ = unsafe { SetForegroundWindow(GetLastActivePopup(self.handle())) };
        }

        pub(crate) fn picture(&self) -> Result<Option<RawFrame>> {
            capture_screen(Shown::One(self))
        }

        pub(crate) fn read(&self) -> Result<SemanticTree> {
            let front = unsafe { GetForegroundWindow() };
            let window = if self.owns(front) { front } else { unsafe { GetLastActivePopup(self.handle()) } };
            self.place.set((!window.0.is_null()).then_some(window.0 as usize as u64));
            Ok(self.reader.read())
        }

        /// Draws the windows of the app, each as the app itself paints it, whatever lies over it.
        /// False if none of them is on this screen.
        pub(crate) fn paint(&self, canvas: HDC, scale: f32) -> bool {
            let own = windows_of(false).into_iter().rev().map(hwnd).filter(|window| self.owns(*window));
            own.fold(false, |any, window| paint(window, canvas, scale) || any)
        }
    }

    /// A list that opens in the page of Mini is a window of another program, and belongs to one of
    /// Mini.
    fn is_mini(window: HWND) -> bool {
        let of_mini = |part: HWND| {
            process_of(part).is_some_and(|process| process.pid == std::process::id())
                && !super::counts_as_app(part.0 as usize as u64)
        };
        [GA_ROOT, GA_ROOTOWNER].into_iter().any(|kind| of_mini(unsafe { GetAncestor(window, kind) }))
    }

    pub(super) fn is_mini_at(x: i32, y: i32) -> bool {
        is_mini(unsafe { WindowFromPoint(POINT { x, y }) })
    }

    pub(crate) fn mini_has_keyboard() -> bool {
        is_mini(unsafe { GetForegroundWindow() })
    }

    /// The window in front, or while Mini has the keyboard that of the app that was in use before.
    pub(crate) fn window_in_use() -> HWND {
        if !mini_has_keyboard() {
            return unsafe { GetForegroundWindow() };
        }
        PickedApp::behind().map_or_else(HWND::default, |app| app.handle())
    }

    pub(super) fn in_use() -> Option<Rect> {
        bounds(window_in_use())
    }

    pub(super) fn look(places: &[(i32, i32)]) -> Result<SemanticTree> {
        look_at(places, Some(&|window| !is_mini(window)))
    }

    /// Windows changes the way it draws the frame of a window that has a shape, even of a frame
    /// that nobody sees, and gives the window a shape of its own then: over our hole, or once ours
    /// is gone. It leaves a window without a theme alone.
    fn cut(window: HWND, place: RECT, holes: &[(i32, i32)]) {
        unsafe {
            let _ = SetWindowTheme(window, w!(" "), w!(" "));
            let shape = CreateRectRgn(0, 0, place.right - place.left, place.bottom - place.top);
            for (x, y) in holes.iter().map(|(x, y)| (x - place.left, y - place.top)) {
                let hole = CreateRectRgn(x - 1, y - 1, x + 2, y + 2);
                CombineRgn(Some(shape), Some(shape), Some(hole), RGN_DIFF);
                let _ = DeleteObject(hole.into());
            }
            // From here on Windows owns the shape.
            SetWindowRgn(window, Some(shape), true);
        }
    }

    /// How long a busy app may take.
    const BUSY: Duration = Duration::from_secs(2);

    impl Way {
        /// Every window over the place gets a hole of three pixels. It also shows and takes
        /// nothing outside of its present size, so one that opens after this does not cover the
        /// place. The person can use the rest of it meanwhile.
        pub(super) fn open(&mut self) {
            if self.places.is_empty() {
                return;
            }
            for window in windows_of(true).into_iter().map(hwnd) {
                let kind = style(window);
                let in_the_way = (self.all || kind.contains(WS_EX_TOPMOST)) && !kind.contains(WS_EX_TRANSPARENT);
                let Some(place) = whole(window).filter(|_| in_the_way) else { continue };
                if self.windows.contains(&(window, place)) {
                    continue;
                }
                cut(window, place, &self.places);
                self.windows.retain(|(own, _)| *own != window);
                self.windows.push((window, place));
            }
        }

        /// Until the app is done with what it got. Windows looks who is under the mouse only when
        /// the app comes to a step. By then Mini may have opened there, and would get it.
        pub(crate) fn wait(&mut self) {
            let started = Instant::now();
            let mut at_once = 0;
            // An app that still has something to do answers late: only between two things.
            while at_once < 5 && started.elapsed() < BUSY {
                std::thread::sleep(Duration::from_millis(15));
                self.open();
                let asked = Instant::now();
                let answer = unsafe {
                    let app = match self.places.last() {
                        Some(&(x, y)) => WindowFromPoint(POINT { x, y }),
                        None => GetForegroundWindow(),
                    };
                    SendMessageTimeoutW(app, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 10, None)
                };
                at_once = if answer.0 != 0 && asked.elapsed() < Duration::from_millis(2) { at_once + 1 } else { 0 };
            }
            // The wheel gets lost until Windows has drawn who came to the front. The next picture
            // can be one that it began before.
            for _ in 0..2 {
                let _ = unsafe { DwmFlush() };
            }
        }
    }

    impl Drop for Way {
        fn drop(&mut self) {
            for &(window, place) in &self.windows {
                // If the window paints just then, Windows may not draw its frame as before. Only
                // another cut helps, and one in four of those fails as well while it goes on.
                for tried in 0..10 {
                    if tried > 0 {
                        cut(window, place, &[]);
                    }
                    unsafe { SetWindowRgn(window, None, true) };
                    let _ = unsafe { SetWindowTheme(window, PCWSTR::null(), PCWSTR::null()) };
                    if attribute(window, DWMWA_NCRENDERING_ENABLED) != Some(0) {
                        break;
                    }
                }
            }
        }
    }

    fn hwnd(window: u64) -> HWND {
        HWND(window as usize as *mut _)
    }

    fn style(window: HWND) -> WINDOW_EX_STYLE {
        WINDOW_EX_STYLE(unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32)
    }

    fn attribute<T: Default>(window: HWND, kind: DWMWINDOWATTRIBUTE) -> Option<T> {
        let mut value = T::default();
        let size = size_of::<T>() as u32;
        unsafe { DwmGetWindowAttribute(window, kind, &mut value as *mut T as *mut _, size) }.ok()?;
        Some(value)
    }

    /// Such a window is on another desktop, or an app that sleeps.
    fn is_hidden(window: HWND) -> bool {
        attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|why| why != 0)
    }

    fn whole(window: HWND) -> Option<RECT> {
        let mut place = RECT::default();
        unsafe { GetWindowRect(window, &mut place) }.ok()?;
        (place.right > place.left && place.bottom > place.top).then_some(place)
    }

    /// The place of a window without the edge around it that nobody sees.
    fn seen(window: HWND) -> Option<RECT> {
        attribute(window, DWMWA_EXTENDED_FRAME_BOUNDS).or_else(|| whole(window))
    }

    fn bounds(window: HWND) -> Option<Rect> {
        let place = seen(window)?;
        let (width, height) = ((place.right - place.left) as u32, (place.bottom - place.top) as u32);
        Some(Rect { x: place.left, y: place.top, width, height })
    }

    /// Whether a window can hide what lies under it. One that lets clicks through is only a
    /// drawing, and nobody sees one that is all transparent.
    fn hides(window: HWND) -> bool {
        let is_solid = || {
            let (mut alpha, mut told) = (0, LAYERED_WINDOW_ATTRIBUTES_FLAGS::default());
            let asked = unsafe { GetLayeredWindowAttributes(window, None, Some(&mut alpha), Some(&mut told)) };
            asked.is_err() || alpha > 0 || !told.contains(LWA_ALPHA)
        };
        let kind = style(window);
        let shown = !unsafe { IsIconic(window) }.as_bool() && !is_hidden(window);
        shown && !kind.contains(WS_EX_TRANSPARENT) && (!kind.contains(WS_EX_LAYERED) || is_solid())
    }

    /// Such a window tells Windows for each pixel how much of it can be seen, like that of an app
    /// without a frame or a menu with a shadow. Some programs keep an empty one over the whole screen.
    fn is_glass(window: HWND) -> bool {
        style(window).contains(WS_EX_LAYERED) && unsafe { GetLayeredWindowAttributes(window, None, None, None) }.is_err()
    }

    /// Whether its app lets nobody have a picture of it.
    fn is_secret(window: HWND) -> bool {
        let mut how = 0;
        unsafe { GetWindowDisplayAffinity(window, &mut how) }.is_err() || how != WDA_NONE.0
    }

    fn pixels(canvas: HDC) -> Vec<u8> {
        let mut about = BITMAP::default();
        unsafe {
            let bitmap = GetCurrentObject(canvas, OBJ_BITMAP);
            GetObjectW(bitmap, size_of::<BITMAP>() as i32, Some(&mut about as *mut BITMAP as *mut _));
            let mut pixels = vec![0; (about.bmWidthBytes * about.bmHeight) as usize];
            GetBitmapBits(HBITMAP(bitmap.0), pixels.len() as i32, pixels.as_mut_ptr().cast());
            pixels
        }
    }

    /// An app that is busy or hangs would hold up a picture of its window.
    fn answers(window: HWND) -> bool {
        const MOST_MS: u32 = 250;
        let asked = unsafe { SendMessageTimeoutW(window, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, MOST_MS, None) };
        asked.0 != 0
    }

    /// A part of a picture.
    struct Area(HRGN);

    impl Area {
        fn new([left, top, right, bottom]: [i32; 4]) -> Self {
            Self(unsafe { CreateRectRgn(left, top, right, bottom) })
        }

        /// The pixels of a place on the screen, also those that it has only a share in, or not.
        fn of(place: RECT, scale: f32, shares: bool) -> Self {
            let edges = [place.left, place.top, place.right, place.bottom].map(|edge| edge as f32 / scale);
            let [left, top, right, bottom] = edges;
            let pixels = match shares {
                true => [left.floor(), top.floor(), right.ceil(), bottom.ceil()],
                false => [left.ceil(), top.ceil(), right.floor(), bottom.floor()],
            };
            Self::new(pixels.map(|edge| edge as i32))
        }

        /// False if nothing is left.
        fn combine(&self, other: &Self, how: RGN_COMBINE_MODE) -> bool {
            unsafe { CombineRgn(Some(self.0), Some(self.0), Some(other.0), how) != NULLREGION }
        }

        fn blacken(&self, canvas: HDC) {
            let _ = unsafe { FillRgn(canvas, self.0, HBRUSH(GetStockObject(BLACK_BRUSH).0)) };
        }
    }

    impl Drop for Area {
        fn drop(&mut self) {
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }

    /// Draws into a picture of the screen what Mini hides on it, each window as its app paints it.
    /// What nobody paints stays black, and so does what one can see through in a window.
    pub(crate) fn paint_under_mini(canvas: HDC, scale: f32) {
        let shown = windows().into_iter().map(|(window, _)| hwnd(window)).filter(|window| hides(*window));
        let shown: Vec<_> = shown.filter_map(|window| Some((window, is_mini(window), seen(window)?))).collect();
        // From the top: what can be seen of Mini, and then who has that place without it.
        let (mini, over_it) = (Area::new([0; 4]), Area::new([0; 4]));
        for (window, own, place) in &shown {
            if *own {
                let part = Area::of(*place, scale, true);
                part.combine(&over_it, RGN_DIFF);
                mini.combine(&part, RGN_OR);
            } else if !is_glass(*window) {
                over_it.combine(&Area::of(*place, scale, false), RGN_OR);
            }
        }
        mini.blacken(canvas);
        for (window, _, place) in shown.into_iter().filter(|(_, own, _)| !own) {
            let part = Area::of(place, scale, false);
            if !part.combine(&mini, RGN_AND) {
                continue;
            }
            unsafe { SelectClipRgn(canvas, Some(part.0)) };
            let before = is_glass(window).then(|| pixels(canvas));
            let painted = answers(window) && paint(window, canvas, scale);
            // The next one shows through a window that is empty there.
            let is_empty = painted && before.is_some_and(|before| before == pixels(canvas)) && !is_secret(window);
            if !is_empty && !mini.combine(&part, RGN_DIFF) {
                break;
            }
        }
        unsafe { SelectClipRgn(canvas, None) };
    }

    fn paint(window: HWND, canvas: HDC, scale: f32) -> bool {
        let (Some(whole_place), Some(place)) = (whole(window), seen(window)) else {
            return false;
        };
        let (right, bottom) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let on_screen = place.left < right && place.top < bottom && place.right > 0 && place.bottom > 0;
        if !on_screen || is_hidden(window) {
            return false;
        }
        unsafe {
            // An app that does not know about scaled screens paints in units of its own.
            let units = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window));
            let own = whole(window).unwrap_or(whole_place);
            let paper = CreateCompatibleDC(Some(canvas));
            let bitmap = CreateCompatibleBitmap(canvas, own.right - own.left, own.bottom - own.top);
            let before = SelectObject(paper, bitmap.into());
            let painted = PrintWindow(window, paper, PW_RENDERFULLCONTENT).as_bool();
            SetThreadDpiAwarenessContext(units);
            let unit = (own.right - own.left) as f32 / (whole_place.right - whole_place.left) as f32;
            let from = |edge: i32, first: i32| ((edge - first) as f32 * unit).round() as i32;
            let to = |edge: i32| (edge as f32 / scale).round() as i32;
            let (x, y) = (from(place.left, whole_place.left), from(place.top, whole_place.top));
            SetStretchBltMode(canvas, HALFTONE);
            let drawn = painted
                && StretchBlt(
                    canvas,
                    to(place.left),
                    to(place.top),
                    to(place.right) - to(place.left),
                    to(place.bottom) - to(place.top),
                    Some(paper),
                    x,
                    y,
                    from(place.right, whole_place.left) - x,
                    from(place.bottom, whole_place.top) - y,
                    SRCCOPY,
                )
                .as_bool();
            SelectObject(paper, before);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(paper);
            drawn
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use native::{Layer, Screen};

#[cfg(target_os = "linux")]
mod native {
    use super::{keep_only, PickedApp, Way};
    use crate::{
        driver::RawFrame,
        linux_tree,
        native_driver::{linux_capture_x11, linux_window_title, read_linux_process_identity, run_xdotool},
    };
    use automater_std::err::Result;
    use automater_wingsuit_core::{Rect, SemanticTree};
    use x11rb::{
        connection::Connection,
        protocol::{
            composite::ConnectionExt as _,
            shape::{ConnectionExt as _, SK},
            xproto::{AtomEnum, ConnectionExt as _, MapState, WindowClass},
        },
        rust_connection::RustConnection,
    };

    pub(super) type Own = ();

    /// In the picture Mini covers what it lies over, so no step goes there.
    impl Way {
        pub(super) fn open(&mut self) {}
        pub(crate) fn wait(&mut self) {}
    }

    impl PickedApp {
        /// The app that was in use before this program, while this one has the keyboard: somebody
        /// typed an order here or clicked on Allow.
        pub(crate) fn behind() -> Option<Self> {
            let screen = Screen::open()?;
            let program = |window| screen.told(window, "_NET_WM_PID").first().copied();
            let own = |window| program(window) == Some(std::process::id());
            if !own(*screen.told(screen.root, "_NET_ACTIVE_WINDOW").first()?) {
                return None;
            }
            let is = |window: u32, what: &str, kind: &str| {
                let told = screen.told(window, what);
                screen.atom(&format!("{what}_{kind}")).is_some_and(|kind| told.contains(&kind))
            };
            // Each window can be on one of several desktops, or with the last number on all of them.
            let now = screen.told(screen.root, "_NET_CURRENT_DESKTOP");
            let is_here = |window: u32| {
                let on = screen.told(window, "_NET_WM_DESKTOP");
                now.is_empty() || on.iter().all(|desktop| now.contains(desktop) || *desktop == u32::MAX)
            };
            let is_app = |window: &u32| {
                let desktop = ["DOCK", "DESKTOP"].iter().any(|kind| is(*window, "_NET_WM_WINDOW_TYPE", kind));
                !own(*window) && !desktop && !is(*window, "_NET_WM_STATE", "HIDDEN") && is_here(*window)
            };
            // The top one comes last in the list.
            let windows = screen.told(screen.root, "_NET_CLIENT_LIST_STACKING").into_iter().rev();
            // The one in use before is the first, below all that always stay on top.
            let last = windows.filter(is_app).min_by_key(|window| is(*window, "_NET_WM_STATE", "ABOVE"))?;
            Some(Self::new(last.into(), read_linux_process_identity(program(last)?)?))
        }

        pub(super) fn at(&self, x: i32, y: i32) -> bool {
            let owner = |screen: &Screen| Some(screen.owns(self, screen.outer_at(x, y)?));
            Screen::open().and_then(|screen| owner(&screen)).unwrap_or(false)
        }

        pub(super) fn in_front(&self) -> bool {
            let owner = |screen: &Screen| {
                let keys_go_to = screen.conn.get_input_focus().ok()?.reply().ok()?.focus;
                Some(screen.owns(self, screen.outermost(keys_go_to)?))
            };
            Screen::open().and_then(|screen| owner(&screen)).unwrap_or(false)
        }

        pub(super) fn pointer(&self) -> Option<(i32, i32)> {
            let screen = Screen::open()?;
            let now = screen.conn.query_pointer(screen.root).ok()?.reply().ok()?;
            Some((now.root_x.into(), now.root_y.into()))
        }

        pub(super) fn bounds(&self) -> Option<Rect> {
            Screen::open()?.parts(self.window as u32, SK::BOUNDING).into_iter().next()
        }

        pub(super) fn come_forward(&self) {
            let _ = run_xdotool(&["windowactivate", &self.window.to_string()]);
        }

        pub(crate) fn picture(&self) -> Result<Option<RawFrame>> {
            let Some(screen) = Screen::open() else { return Ok(None) };
            let own = || screen.own(self).into_iter().map(|(_, window)| window).collect();
            linux_tree::picture(Some((self.window as u32, &own)), |_| {
                let before = screen.windows(self);
                let mut frame = linux_capture_x11(None)?;
                frame.process = Some(self.process);
                // A window that came or went while the picture was taken may be in it.
                let shows = [before, screen.windows(self)].iter().all(|windows| keep_only(&mut frame, windows));
                Ok(shows.then_some(frame))
            })
        }

        pub(crate) fn read(&self) -> Result<SemanticTree> {
            self.told_by(linux_tree::read)
        }

        pub(super) fn look_at(&self, places: &[(i32, i32)]) -> Result<SemanticTree> {
            self.told_by(|picked| linux_tree::look(places, picked))
        }

        fn told_by(&self, ask: impl FnOnce(Option<(u32, &[u32])>) -> Result<SemanticTree>) -> Result<SemanticTree> {
            // To read then gives nothing, and to look is an error.
            let Some(screen) = Screen::open() else { return ask(None) };
            let own: Vec<_> = screen.own(self).into_iter().map(|(_, window)| window).collect();
            if own.is_empty() {
                return Ok(SemanticTree::default());
            }
            ask(Some((self.window as u32, &own)))
        }
    }

    pub(super) fn is_mini_at(x: i32, y: i32) -> bool {
        let is_mini = |screen: &Screen| {
            let there = screen.outer_at(x, y)?;
            Some(screen.of(std::process::id()).iter().any(|&(outer, client)| {
                outer == there && !super::counts_as_app(client.into())
            }))
        };
        Screen::open().and_then(|screen| is_mini(&screen)).unwrap_or(false)
    }

    pub(super) fn in_use() -> Option<Rect> {
        let screen = Screen::open()?;
        screen.place(screen.front()?)
    }

    pub(super) fn look(places: &[(i32, i32)]) -> Result<SemanticTree> {
        linux_tree::look(places, None)
    }

    /// A window on the screen itself, with what can be seen of it if nothing lies over it.
    pub(crate) struct Layer {
        pub(crate) outer: u32,
        /// The window of an app that is in it. A menu or a notice has none.
        pub(crate) client: Option<u32>,
        pub(crate) pid: Option<u32>,
        pub(crate) parts: Vec<Rect>,
        /// Nothing under it shines through.
        pub(crate) is_solid: bool,
    }

    pub(crate) struct Screen {
        conn: RustConnection,
        number: usize,
        pub(crate) root: u32,
    }

    impl Screen {
        pub(crate) fn open() -> Option<Self> {
            let (conn, number) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots[number].root;
            Some(Self { conn, number, root })
        }

        fn atom(&self, name: &str) -> Option<u32> {
            Some(self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
        }

        pub(crate) fn is_xwayland(&self) -> bool {
            self.conn.query_extension(b"XWAYLAND").ok().and_then(|reply| reply.reply().ok()).is_some_and(|ext| ext.present)
        }

        /// A minimized client can still be mapped and readable on Mutter. KWin can
        /// also keep clients on another workspace in the normal state.
        pub(crate) fn client_on_screen(&self, window: u32) -> bool {
            const NORMAL: u32 = 1;
            if self.told(window, "WM_STATE").first() != Some(&NORMAL) || !self.is_shown(window) {
                return false;
            }
            let states = self.told(window, "_NET_WM_STATE");
            for name in ["_NET_WM_STATE_HIDDEN", "_NET_WM_STATE_SHADED"] {
                if self.atom(name).is_none_or(|state| states.contains(&state)) {
                    return false;
                }
            }
            // Mutter uses the iconic state for other workspaces and may omit the root property.
            match self.told(self.root, "_NET_CURRENT_DESKTOP")[..] {
                [current] => matches!(self.told(window, "_NET_WM_DESKTOP")[..], [on] if on == current || on == u32::MAX),
                [] => true,
                _ => false,
            }
        }

        /// What a window tells about itself, in numbers.
        pub(crate) fn told(&self, window: u32, name: &str) -> Vec<u32> {
            let ask = || {
                let told = self.conn.get_property(false, window, self.atom(name)?, AtomEnum::ANY, 0, 1024);
                told.ok()?.reply().ok()?.value32().map(Iterator::collect)
            };
            ask().unwrap_or_default()
        }

        /// The windows that lie on the screen itself, the lowest first.
        fn outer(&self) -> Vec<u32> {
            let tree = self.conn.query_tree(self.root).ok().and_then(|tree| tree.reply().ok());
            tree.map(|tree| tree.children).unwrap_or_default()
        }

        /// The window on the screen itself that this one is in, mostly the frame around it.
        fn outermost(&self, mut window: u32) -> Option<u32> {
            loop {
                let parent = self.conn.query_tree(window).ok()?.reply().ok()?.parent;
                if parent == self.root {
                    return Some(window);
                }
                window = parent;
            }
        }

        /// The windows that the window manager knows, the oldest first.
        pub(crate) fn clients(&self) -> Vec<u32> {
            self.told(self.root, "_NET_CLIENT_LIST")
        }

        pub(crate) fn title(&self, window: u32) -> Option<String> {
            linux_window_title(&self.conn, window, self.atom("_NET_WM_NAME")?, self.atom("UTF8_STRING")?)
        }

        /// The window that an order is about: the one in front, or the next one if that belongs
        /// to this very program.
        pub(crate) fn front(&self) -> Option<u32> {
            let is_own = |window: u32| self.told(window, "_NET_WM_PID") == [std::process::id()];
            let active = *self.told(self.root, "_NET_ACTIVE_WINDOW").first().filter(|window| **window != 0)?;
            if !is_own(active) {
                return Some(active);
            }
            let aside = ["_NET_WM_WINDOW_TYPE_DESKTOP", "_NET_WM_WINDOW_TYPE_DOCK"].map(|kind| self.atom(kind));
            let below = self.told(self.root, "_NET_CLIENT_LIST_STACKING").into_iter().rev();
            let next = below.filter(|window| !is_own(*window) && self.is_shown(*window)).find(|window| {
                !self.told(*window, "_NET_WM_WINDOW_TYPE").iter().any(|kind| aside.contains(&Some(*kind)))
            });
            next.or(Some(active))
        }

        fn is_shown(&self, window: u32) -> bool {
            let is = self.conn.get_window_attributes(window).ok().and_then(|is| is.reply().ok());
            is.is_some_and(|is| is.map_state == MapState::VIEWABLE && is.class == WindowClass::INPUT_OUTPUT)
        }

        pub(crate) fn place(&self, window: u32) -> Option<Rect> {
            let size = self.conn.get_geometry(window).ok()?.reply().ok()?;
            let at = self.conn.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
            Some(Rect { x: at.dst_x.into(), y: at.dst_y.into(), width: size.width.into(), height: size.height.into() })
        }

        /// The window alone, with the frame that the window manager put around it, and without the
        /// shadow that the app draws itself. Apps mean any of these when they tell its place.
        pub(crate) fn shapes(&self, window: u32) -> Vec<Rect> {
            let Some(alone) = self.place(window) else { return Vec::new() };
            let grown = |name: &str, by: i32| match self.told(window, name)[..] {
                [left, right, top, bottom] => {
                    let [left, right, top, bottom] = [left, right, top, bottom].map(|edge| edge.min(1_000) as i32 * by);
                    Some(Rect {
                        x: alone.x - left,
                        y: alone.y - top,
                        width: (alone.width as i32 + left + right).max(0) as u32,
                        height: (alone.height as i32 + top + bottom).max(0) as u32,
                    })
                }
                _ => None,
            };
            let more = [grown("_NET_FRAME_EXTENTS", 1), grown("_GTK_FRAME_EXTENTS", -1)];
            std::iter::once(alone).chain(more.into_iter().flatten()).collect()
        }

        fn is_for(&self, window: u32, uses: &[&str]) -> bool {
            let told = self.told(window, "_NET_WM_WINDOW_TYPE");
            let mut kinds = uses.iter().filter_map(|kind| self.atom(&format!("_NET_WM_WINDOW_TYPE_{kind}")));
            kinds.any(|kind| told.contains(&kind))
        }

        pub(crate) fn is_tooltip(&self, window: u32) -> bool {
            self.is_for(window, &["TOOLTIP"])
        }

        /// The menus and other small windows of a program that no window manager knows.
        pub(crate) fn popups(&self, pid: u32) -> Vec<Rect> {
            self.small(pid, |window| !self.is_tooltip(window))
        }

        /// Those of them that take the keys while they are open.
        pub(crate) fn menus(&self, pid: u32) -> Vec<Rect> {
            self.small(pid, |window| self.is_for(window, &["POPUP_MENU", "DROPDOWN_MENU", "MENU"]))
        }

        /// Those of them where a person only chooses or reads.
        pub(crate) fn choices(&self, pid: u32) -> Vec<Rect> {
            self.small(pid, |window| self.is_for(window, &["POPUP_MENU", "DROPDOWN_MENU", "MENU", "COMBO", "TOOLTIP"]))
        }

        fn small(&self, pid: u32, which: impl Fn(u32) -> bool) -> Vec<Rect> {
            let clients = self.clients();
            let own = self.outer().into_iter().filter(|window| {
                !clients.contains(window) && self.told(*window, "_NET_WM_PID") == [pid] && self.is_shown(*window) && which(*window)
            });
            own.filter_map(|window| self.place(window)).filter(|place| place.width > 5 && place.height > 5).collect()
        }

        /// The outermost window that a click there reaches, or 0.
        fn outer_at(&self, x: i32, y: i32) -> Option<u32> {
            let there = self.conn.translate_coordinates(self.root, self.root, x as i16, y as i16);
            Some(there.ok()?.reply().ok()?.child)
        }

        /// The window that a click there reaches.
        pub(crate) fn window_at(&self, x: i32, y: i32) -> Option<u32> {
            let there = self.outer_at(x, y)?;
            let known = self.clients().into_iter().find(|window| self.outermost(*window) == Some(there));
            known.or(Some(there)).filter(|window| *window != 0)
        }

        /// The windows of the app, each with the outermost one that it is in.
        fn own(&self, app: &PickedApp) -> Vec<(u32, u32)> {
            let belongs = self.told(app.window as u32, "_NET_WM_PID") == [app.process.pid];
            if !belongs || read_linux_process_identity(app.process.pid) != Some(app.process) {
                return Vec::new();
            }
            self.of(app.process.pid)
        }

        /// The same for a program.
        fn of(&self, pid: u32) -> Vec<(u32, u32)> {
            // A menu is not in the list of the window manager. It lies on the screen itself.
            let all = self.told(self.root, "_NET_CLIENT_LIST").into_iter().chain(self.outer());
            let own = all.filter(|window| self.told(*window, "_NET_WM_PID") == [pid]);
            own.filter_map(|window| Some((self.outermost(window)?, window))).collect()
        }

        fn owns(&self, app: &PickedApp, outermost: u32) -> bool {
            self.own(app).iter().any(|(outer, _)| *outer == outermost)
        }

        /// The windows that the window manager knows, each with the outermost one that it is in.
        pub(crate) fn managed(&self) -> Vec<(u32, u32)> {
            self.clients().into_iter().filter_map(|window| Some((self.outermost(window)?, window))).collect()
        }

        /// A bar or the desktop itself: nobody types a password there.
        pub(crate) fn is_of_the_desktop(&self, window: u32) -> bool {
            self.is_for(window, &["DOCK", "DESKTOP"])
        }

        /// What tells something or offers a choice. Nobody types a password there either.
        pub(crate) fn is_only_read(&self, window: u32) -> bool {
            const KINDS: [&str; 9] =
                ["DOCK", "DESKTOP", "NOTIFICATION", "TOOLTIP", "POPUP_MENU", "DROPDOWN_MENU", "MENU", "COMBO", "DND"];
            self.is_for(window, &KINDS)
        }

        /// The places of all windows, the lowest first, and whether they belong to the app.
        fn windows(&self, app: &PickedApp) -> Vec<(Rect, bool)> {
            let layers = self.layers(&self.own(app)).into_iter();
            let windows = layers.flat_map(|layer| layer.parts.into_iter().map(move |part| (part, layer.client.is_some())));
            windows.chain(self.desktop().into_iter().map(|part| (part, false))).collect()
        }

        /// All windows on the screen, the lowest first. `clients` are those to be told apart, each
        /// with the outermost one that it is in.
        pub(crate) fn layers(&self, clients: &[(u32, u32)]) -> Vec<Layer> {
            let mut layers = Vec::new();
            for outer in self.outer() {
                let paints = || {
                    let is = self.conn.get_window_attributes(outer).ok()?.reply().ok()?;
                    Some(is.map_state == MapState::VIEWABLE && is.class == WindowClass::INPUT_OUTPUT)
                };
                if paints() != Some(true) {
                    continue;
                }
                let inner: Vec<_> = clients.iter().filter(|(frame, _)| *frame == outer).map(|(_, inner)| *inner).collect();
                let pid = |window| self.told(window, "_NET_WM_PID").first().copied();
                let is_solid = |window| {
                    self.told(window, "_NET_WM_WINDOW_OPACITY").first().is_none_or(|solid| *solid == u32::MAX)
                };
                // Clicks go through a drawing or a notice that lets see what is under it.
                let takes_clicks = !self.parts(outer, SK::INPUT).is_empty();
                // What Mini shows over the whole screen lets clicks through and hides nothing.
                let kind = |pid| if pid == Some(std::process::id()) { SK::INPUT } else { SK::BOUNDING };
                if inner.is_empty() {
                    let pid = pid(outer);
                    let is_solid = takes_clicks && is_solid(outer);
                    layers.push(Layer { outer, client: None, pid, parts: self.parts(outer, kind(pid)), is_solid });
                }
                for window in inner {
                    let pid = pid(window);
                    // Left, right, top and bottom of a shadow, if the app itself draws one around its window.
                    let parts = match self.told(window, "_GTK_FRAME_EXTENTS")[..] {
                        [left, right, top, bottom] => {
                            let place = self.parts(window, SK::BOUNDING).into_iter().next();
                            Vec::from_iter(place.map(|place| Rect {
                                x: place.x + left as i32,
                                y: place.y + top as i32,
                                width: place.width.saturating_sub(left + right),
                                height: place.height.saturating_sub(top + bottom),
                            }))
                        }
                        _ => self.parts(outer, kind(pid)),
                    };
                    // Not every window manager tells it for its frame as well.
                    let is_solid = takes_clicks && is_solid(outer) && is_solid(window);
                    layers.push(Layer { outer, client: Some(window), pid, parts, is_solid });
                }
            }
            layers
        }

        /// The bar, the menus and the notices of a desktop that paints the whole screen itself.
        /// They are in a window above all others that is in no list, and only they take clicks.
        fn desktop(&self) -> Vec<Rect> {
            let ask = || {
                let painter = self.atom(&format!("_NET_WM_CM_S{}", self.number))?;
                if self.conn.get_selection_owner(painter).ok()?.reply().ok()?.owner == 0 {
                    return None;
                }
                self.conn.composite_query_version(0, 3).ok()?.reply().ok()?;
                let window = self.conn.composite_get_overlay_window(self.root).ok()?.reply().ok()?.overlay_win;
                Some(self.parts(window, SK::INPUT))
            };
            ask().unwrap_or_default()
        }

        /// The parts of the screen where a window can be seen, or where it takes clicks.
        fn parts(&self, window: u32, kind: SK) -> Vec<Rect> {
            let ask = || {
                let at = self.conn.translate_coordinates(window, self.root, 0, 0).ok()?.reply().ok()?;
                let parts = self.conn.shape_get_rectangles(window, kind).ok()?.reply().ok()?.rectangles;
                let place = |part: x11rb::protocol::xproto::Rectangle| Rect {
                    x: i32::from(at.dst_x) + i32::from(part.x),
                    y: i32::from(at.dst_y) + i32::from(part.y),
                    width: part.width.into(),
                    height: part.height.into(),
                };
                Some(parts.into_iter().map(place).collect())
            };
            ask().unwrap_or_default()
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::paint_under_mini;

#[cfg(target_os = "macos")]
mod native {
    use super::{PickedApp, Way, FORWARD, MINI_IN_THE_WAY};
    use crate::{
        driver::RawFrame,
        mac_input::{screen, size},
        mac_tree::{self, Window},
        native_driver::{now_ms, process_identity},
    };
    use automater_std::err::{bail, Result};
    use automater_wingsuit_core::{Rect, SemanticTree};
    use core_foundation::{
        array::{CFArray, CFArrayRef},
        base::{CFRelease, TCFType},
    };
    use core_graphics::{
        display::CGDisplay,
        geometry::{CGPoint, CGRect, CGSize},
    };
    use std::{
        ffi::{c_char, c_void},
        time::{Duration, Instant},
    };

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
        fn CGBitmapContextCreate(
            pixels: *mut u8,
            width: usize,
            height: usize,
            bits: usize,
            row: usize,
            colours: *const c_void,
            kind: u32,
        ) -> *const c_void;
        fn CGContextDrawImage(paper: *const c_void, place: CGRect, image: *const c_void);
        fn dlsym(library: *const c_void, name: *const c_char) -> *const c_void;
    }

    impl PickedApp {
        /// Here the keys themselves see to that, and a look leaves out this program anyway.
        pub(crate) fn behind() -> Option<Self> {
            None
        }

        /// None if the program is gone. Another one may have its number by now.
        pub(super) fn pid(&self) -> Option<i32> {
            (process_identity(self.process.pid) == Some(self.process)).then_some(self.process.pid as i32)
        }

        /// What it has on the screen, the top one first. The icons on the desktop, which the
        /// Finder draws, are below all windows.
        fn windows(&self) -> Vec<Window> {
            let Some(pid) = self.pid() else { return Vec::new() };
            mac_tree::windows().into_iter().filter(|window| window.pid == pid && window.layer >= 0).collect()
        }

        pub(super) fn at(&self, x: i32, y: i32) -> bool {
            let ask = || Some(mac_tree::takes_click(self.pid()?, middle_of(x, y, screen().ok()?.scale)));
            ask().unwrap_or(false)
        }

        pub(super) fn in_front(&self) -> bool {
            self.pid().is_some_and(mac_tree::is_in_front)
        }

        pub(super) fn pointer(&self) -> Option<(i32, i32)> {
            Some(screen().ok()?.pointer_pixel())
        }

        pub(super) fn bounds(&self) -> Option<Rect> {
            pixels(self.windows().into_iter().find(|window| window.layer == 0)?.frame)
        }

        pub(super) fn come_forward(&self) {
            self.pid().map(mac_tree::activate);
        }

        /// Its windows as macOS keeps them, whatever lies over them.
        pub(crate) fn picture(&self) -> Result<Option<RawFrame>> {
            let (width, height) = size()?;
            let Some(rgba) = photo(&self.windows(), width as usize, height as usize) else { return Ok(None) };
            let sensitive = self.read()?.elements.into_iter().filter(|el| el.sensitive);
            Ok(Some(RawFrame {
                width,
                height,
                scale: 1.0,
                captured_ms: now_ms(),
                // Asked last: once an app is gone, nobody can tell where it showed a password.
                process: self.pid().map(|_| self.process),
                rgba,
                sensitive_rects: sensitive.map(|el| el.bounds).collect(),
                password_detection_uncertain: false,
            }))
        }

        pub(crate) fn read(&self) -> Result<SemanticTree> {
            self.pid().map_or_else(|| Ok(SemanticTree::default()), |pid| mac_tree::read(Some(pid)))
        }
    }

    /// The middle of a pixel in points.
    fn middle_of(x: i32, y: i32, scale: f64) -> (f64, f64) {
        ((f64::from(x) + 0.5) / scale, (f64::from(y) + 0.5) / scale)
    }

    fn pixels(frame: [f64; 4]) -> Option<Rect> {
        let scale = screen().ok()?.scale;
        let [x, y, width, height] = frame.map(|points| (points * scale).round() as i32);
        Some(Rect { x, y, width: width.max(0) as u32, height: height.max(0) as u32 })
    }

    pub(super) fn is_mini_at(x: i32, y: i32) -> bool {
        screen().is_ok_and(|screen| !mac_tree::own_windows(Some(middle_of(x, y, screen.scale))).0.is_empty())
    }

    pub(super) fn in_use() -> Option<Rect> {
        pixels(mac_tree::place_in_use()?)
    }

    pub(super) fn look(places: &[(i32, i32)]) -> Result<SemanticTree> {
        mac_tree::look_now(None, places)
    }

    /// Puts into a picture of the screen what Mini hides on it. What macOS does not show is black.
    pub(crate) fn paint_under_mini(rgba: &mut [u8], width: usize, height: usize) {
        let (taking_clicks, apps) = mac_tree::own_windows(None);
        let (mini, others): (Vec<_>, Vec<_>) = mac_tree::windows().into_iter().partition(|window| {
            window.pid == std::process::id() as i32 && !apps.contains(&window.number)
        });
        let mut places = mini.iter().filter(|window| taking_clicks.contains(&window.number)).peekable();
        if places.peek().is_none() {
            return;
        }
        let below = photo(&others, width, height).unwrap_or_else(|| [0, 0, 0, 255].repeat(width * height));
        let scale = screen().map_or(1.0, |screen| screen.scale);
        for [left, top, wide, high] in places.map(|window| window.frame) {
            let cut = |from: f64, length: f64, most: usize| {
                let to = ((from + length) * scale).ceil().max(0.0) as usize;
                ((from * scale).floor().max(0.0) as usize).min(most)..to.min(most)
            };
            let columns = cut(left, wide, width);
            for row in cut(top, high, height) {
                let part = 4 * (row * width + columns.start)..4 * (row * width + columns.end.max(columns.start));
                rgba[part.clone()].copy_from_slice(&below[part]);
            }
        }
    }

    /// The number of a window.
    pub(super) type Own = i64;

    impl Way {
        pub(super) fn open(&mut self) {
            let Ok(scale) = screen().map(|screen| screen.scale) else { return };
            for &(x, y) in &self.places {
                for window in mac_tree::own_windows(Some(middle_of(x, y, scale))).0 {
                    mac_tree::let_through(window, true);
                    self.windows.push(window);
                }
            }
        }

        /// Does this once no window of Mini takes what goes to the places, and on the main thread:
        /// there none can open over them meanwhile.
        pub(crate) fn once_free(&mut self, mut go: impl FnMut() -> Result<()> + Send) -> Result<()> {
            if self.places.is_empty() {
                return go();
            }
            let started = Instant::now();
            loop {
                // macOS needs a moment until it lets the mouse through a window.
                self.wait();
                let (known, mut done) = (self.windows.len(), None);
                crate::mac_input::on_main_thread_now(|| {
                    self.open();
                    if self.windows.len() == known {
                        done = Some(go());
                    }
                });
                if let Some(done) = done {
                    return done;
                }
                if started.elapsed() > FORWARD {
                    bail!(MINI_IN_THE_WAY);
                }
            }
        }

        /// macOS decides at once who gets a click, and then it is on its way.
        pub(crate) fn wait(&mut self) {
            if !self.windows.is_empty() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    impl Drop for Way {
        fn drop(&mut self) {
            self.windows.iter().for_each(|window| mac_tree::let_through(*window, false));
        }
    }

    /// The main screen with these windows and nothing else. None if nothing of them is on it.
    fn photo(windows: &[Window], width: usize, height: usize) -> Option<Vec<u8>> {
        // Asked for no window at all, macOS draws the desktop.
        if windows.is_empty() {
            return None;
        }
        let numbers = CFArray::from_copyable(&windows.iter().map(|window| window.number as usize).collect::<Vec<_>>());
        let mut rgba = [0, 0, 0, 255].repeat(width * height);
        // SAFETY: the arguments are those that CoreGraphics declares, the paper is as large as
        // stated, and everything created here is released once.
        unsafe {
            // Apple may take this away one day. Linked like all others, the app would not even
            // start then. -2 means: wherever it is.
            let shoot = dlsym(-2isize as *const c_void, c"CGWindowListCreateImageFromArray".as_ptr());
            if shoot.is_null() {
                return None;
            }
            let shoot: extern "C" fn(CGRect, CFArrayRef, u32) -> *const c_void = std::mem::transmute(shoot);
            let image = shoot(CGDisplay::main().bounds(), numbers.as_concrete_TypeRef(), 0);
            if image.is_null() {
                return None;
            }
            let colours = CGColorSpaceCreateDeviceRGB();
            let paper = CGBitmapContextCreate(rgba.as_mut_ptr(), width, height, 8, 4 * width, colours, 1);
            let all = CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(width as f64, height as f64));
            CGContextDrawImage(paper, all, image);
            [paper, colours, image].into_iter().filter(|made| !made.is_null()).for_each(|made| CFRelease(made));
        }
        rgba.chunks_exact(4).any(|pixel| pixel[..3] != [0, 0, 0]).then_some(rgba)
    }
}

/// Blackens everything but the picked app. False if nothing of it can be seen. `windows` are
/// the places of all windows, the lowest first, and whether they belong to the app.
#[cfg(any(target_os = "linux", test))]
fn keep_only(frame: &mut crate::RawFrame, windows: &[(Rect, bool)]) -> bool {
    let (width, height) = (frame.width as usize, frame.height as usize);
    let mut shows = vec![false; width * height];
    for (place, belongs) in windows {
        // The pixels that the app has to itself, and all that another one has a share in.
        let pixels = |from: i32, length: u32, most: usize| {
            let (from, to) = (from as f32 / frame.scale, (from as f32 + length as f32) / frame.scale);
            let (from, to) = if *belongs { (from.ceil(), to.floor()) } else { (from.floor(), to.ceil()) };
            let to = (to.max(0.0) as usize).min(most);
            (from.max(0.0) as usize).min(to)..to
        };
        for row in pixels(place.y, place.height, height) {
            let columns = pixels(place.x, place.width, width);
            shows[row * width..][columns].fill(*belongs);
        }
    }
    for (pixel, shows) in frame.rgba.chunks_exact_mut(4).zip(&shows) {
        if !shows {
            pixel.copy_from_slice(&[0, 0, 0, 255]);
        }
    }
    shows.contains(&true)
}

/// A step that has to reach the same places, or without one the keyboard. It is never sent.
fn like(places: &[(i32, i32)]) -> Command {
    match *places {
        [] => Command::Press { chord: String::new() },
        [(x, y)] => Command::Move { x, y },
        [(x1, y1), .., (x2, y2)] => Command::Drag { x1, y1, x2, y2 },
    }
}

/// Where the mouse has to reach the picked app for this step.
fn places(command: &Command, pointer: Option<(i32, i32)>) -> Vec<(i32, i32)> {
    match command {
        Command::Move { x, y } | Command::Click { x, y, .. } | Command::Scroll { x, y, .. } => vec![(*x, *y)],
        Command::Drag { x1, y1, x2, y2 } => vec![(*x1, *y1), (*x2, *y2)],
        Command::HoldMouse { .. } => pointer.into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Whether a step would end up in the picked app. `at` tells this of a place on the screen, and
/// the keys go to the window in front.
fn stays_inside(
    command: &Command,
    at: impl Fn(i32, i32) -> bool,
    pointer: Option<(i32, i32)>,
    in_front: bool,
) -> bool {
    match command {
        Command::Type { .. } | Command::Press { .. } | Command::HoldKey { .. } => in_front,
        Command::ReleaseKey { .. } | Command::ReleaseMouse => true,
        _ => {
            let places = places(command, pointer);
            !places.is_empty() && places.into_iter().all(|(x, y)| at(x, y))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RawFrame;
    use automater_wingsuit_core::MouseButton;

    const fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    /// What is left of a white picture, a line of text for each row: # was kept.
    fn kept(width: u32, height: u32, scale: f32, windows: &[(Rect, bool)]) -> (bool, Vec<String>) {
        let mut frame = RawFrame {
            width,
            height,
            scale,
            captured_ms: 0,
            process: None,
            rgba: vec![255; (width * height * 4) as usize],
            sensitive_rects: Vec::new(),
            password_detection_uncertain: false,
        };
        let any = keep_only(&mut frame, windows);
        let sign = |pixel: &[u8]| match pixel {
            [255, 255, 255, 255] => "#",
            [0, 0, 0, 255] => ".",
            other => panic!("a pixel became {other:?}"),
        };
        let rows = frame.rgba.chunks_exact(4 * width as usize);
        (any, rows.map(|row| row.chunks_exact(4).map(sign).collect()).collect())
    }

    #[test]
    fn the_picture_shows_only_what_can_be_seen_of_the_picked_app() {
        let (app, other) = (rect(1, 1, 4, 2), rect(3, 0, 3, 2));
        assert_eq!(kept(6, 4, 1.0, &[(app, true), (other, false)]), (true, vec![
            "......".into(),
            ".##...".into(),
            ".####.".into(),
            "......".into(),
        ]));
        // The same two, with the app on top. It also has a menu that reaches over its edge.
        let menu = rect(2, 2, 1, 9);
        assert_eq!(kept(6, 4, 1.0, &[(other, false), (app, true), (menu, true)]), (true, vec![
            "......".into(),
            ".####.".into(),
            ".####.".into(),
            "..#...".into(),
        ]));
    }

    #[test]
    fn there_is_no_picture_of_an_app_that_cannot_be_seen() {
        let app = (rect(1, 1, 2, 2), true);
        for windows in [&[][..], &[app, (rect(0, 0, 9, 9), false)], &[(rect(-50, 0, 20, 20), true)]] {
            assert_eq!(kept(4, 1, 1.0, windows), (false, vec!["....".into()]), "{windows:?}");
        }
    }

    /// The picture is smaller than the screen, so one of its pixels can hold a bit of both.
    #[test]
    fn a_pixel_that_another_app_has_a_share_in_is_black() {
        let row = |windows: &[(Rect, bool)]| kept(8, 1, 2.0, windows).1.remove(0);
        assert_eq!(row(&[(rect(4, 0, 8, 2), true)]), "..####..");
        assert_eq!(row(&[(rect(3, 0, 10, 2), true)]), "..####..");
        assert_eq!(row(&[(rect(0, 0, 16, 2), true), (rect(5, 0, 4, 2), false)]), "##...###");
    }

    /// The step began before the stop, and only now it is its turn.
    #[test]
    fn after_a_stop_no_app_comes_forward() {
        let app = PickedApp::new(0, ProcessIdentity { pid: 0, start_time_ns: 0 });
        let before = crate::native_driver::STOPS.load(std::sync::atomic::Ordering::SeqCst).wrapping_sub(1);
        let started = Instant::now();
        let refused = app.aim(&Command::Press { chord: "enter".into() }, before).err().expect("it went on");
        assert_eq!(refused.to_string(), "Control was stopped before this step was finished.");
        assert!(started.elapsed() < FORWARD, "it still waited for the app");
    }

    #[test]
    fn a_step_stays_inside_the_picked_app_or_is_not_sent() {
        let click = |x| Command::Click { x, y: 5, button: MouseButton::Left, count: 1 };
        let drag = |x1, x2| Command::Drag { x1, y1: 5, x2, y2: 5 };
        let hold = Command::HoldMouse { button: MouseButton::Left };
        let ctrl = || "ctrl".to_string();
        // The app reaches from 0 to 9.
        let inside = |command: &Command, pointer: i32, in_front| {
            stays_inside(command, |x, _| (0..10).contains(&x), Some((pointer, 5)), in_front)
        };
        for (command, pointer, in_front, expected) in [
            (click(5), 50, false, true),
            (click(50), 5, true, false),
            (Command::Move { x: 50, y: 5 }, 5, true, false),
            (Command::Scroll { x: 50, y: 5, dx: 0, dy: 120 }, 5, true, false),
            (drag(1, 9), 50, false, true),
            (drag(1, 50), 5, true, false),
            (drag(50, 1), 5, true, false),
            (hold.clone(), 5, false, true),
            (hold.clone(), 50, true, false),
            (Command::Type { text: "Hi".into() }, 5, true, true),
            (Command::Type { text: "Hi".into() }, 5, false, false),
            (Command::Press { chord: "enter".into() }, 5, false, false),
            (Command::HoldKey { key: ctrl() }, 5, false, false),
            // To let go is right wherever that is.
            (Command::ReleaseKey { key: ctrl() }, 50, false, true),
            (Command::ReleaseMouse, 50, false, true),
        ] {
            assert_eq!(inside(&command, pointer, in_front), expected, "{command:?}");
        }
        assert!(!stays_inside(&hold, |_, _| true, None, true), "nobody knows where the mouse is");
    }
}
