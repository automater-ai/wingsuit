// SPDX-License-Identifier: Apache-2.0
//! One app that the person picked, on the real screen: the picture shows this app and nothing
//! else, and a click or a key that would go to another one is not sent.

use crate::{native_driver::go_on, privacy::ProcessIdentity};
use automater_std::err::{bail, Result};
use automater_wingsuit_core::{Command, SemanticTree};
#[cfg(any(target_os = "linux", test))]
use automater_wingsuit_core::Rect;
use std::time::{Duration, Instant};

/// Told when the picked app does not come to the front or another app lies over the place.
pub const APP_OUT_OF_REACH: &str = "The app you picked could not be reached. Bring it to the front and try again.";

/// How long the app may take to come to the front.
const FORWARD: Duration = Duration::from_secs(1);

/// The way of the mouse to the picked app. Mini stays on top of all apps, and what the picked
/// one has under it must be reached all the same.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) struct Way {
    /// Where the mouse has to reach the app. A step ends at the last one.
    places: Vec<(i32, i32)>,
    /// Windows of this very program that let the step through until this is dropped.
    windows: Vec<native::Own>,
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
            return crate::native_driver::win::look(places, Some(self));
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
        let mut way = Way { places: places(&command, self.pointer()), windows: Vec::new() };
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

#[cfg(windows)]
mod native {
    use super::{PickedApp, Way};
    use crate::{
        driver::RawFrame,
        native_driver::win::{capture_screen, process_of, window_class, windows_of},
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
                SelectObject, SetStretchBltMode, SetWindowRgn, StretchBlt, HALFTONE, HDC, RGN_DIFF, SRCCOPY,
            },
        },
        Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS},
        UI::{
            Controls::SetWindowTheme,
            HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_MOUSE},
            WindowsAndMessaging::{
                GetAncestor, GetCursorPos, GetForegroundWindow, GetLastActivePopup, GetShellWindow, GetSystemMetrics,
                GetWindowLongW, GetWindowRect, IsIconic, SendMessageTimeoutW, SetForegroundWindow, WindowFromPoint,
                GA_ROOT, GA_ROOTOWNER, GWL_EXSTYLE, SMTO_ABORTIFHUNG, SM_CXSCREEN, SM_CYSCREEN, WINDOW_EX_STYLE,
                WM_NULL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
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
            let front = process_of(unsafe { GetForegroundWindow() })?;
            if front.pid != std::process::id() {
                return None;
            }
            let style = |window| WINDOW_EX_STYLE(unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32);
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
            let place = seen(self.handle())?;
            let (width, height) = ((place.right - place.left) as u32, (place.bottom - place.top) as u32);
            Some(Rect { x: place.left, y: place.top, width, height })
        }

        pub(super) fn come_forward(&self) {
            // Windows lets a program do this only when the last input came from it. This one is
            // empty: it moves nothing and presses nothing.
            let input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
            let _ = unsafe { SetForegroundWindow(GetLastActivePopup(self.handle())) };
        }

        pub(crate) fn picture(&self) -> Result<Option<RawFrame>> {
            capture_screen(Some(self))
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
        /// Every window that stays on top gets a hole of three pixels. It also shows and takes
        /// nothing outside of its present size, so one that opens after this does not cover the
        /// place. The person can use the rest of it meanwhile.
        pub(super) fn open(&mut self) {
            if self.places.is_empty() {
                return;
            }
            for window in windows_of(true).into_iter().map(hwnd) {
                let kind = unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32;
                let in_the_way = kind & (WS_EX_TOPMOST | WS_EX_TRANSPARENT).0 == WS_EX_TOPMOST.0;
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
pub(crate) use native::Screen;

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
            let owner = |screen: &Screen| {
                let there = screen.conn.translate_coordinates(screen.root, screen.root, x as i16, y as i16);
                Some(screen.owns(self, there.ok()?.reply().ok()?.child))
            };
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
            let before = screen.windows(self);
            let mut frame = linux_capture_x11()?;
            frame.process = Some(self.process);
            // A window that came or went while the picture was taken may be in it.
            let shows = [before, screen.windows(self)].iter().all(|windows| keep_only(&mut frame, windows));
            Ok(shows.then_some(frame))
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

        fn small(&self, pid: u32, which: impl Fn(u32) -> bool) -> Vec<Rect> {
            let clients = self.clients();
            let own = self.outer().into_iter().filter(|window| {
                !clients.contains(window) && self.told(*window, "_NET_WM_PID") == [pid] && self.is_shown(*window) && which(*window)
            });
            own.filter_map(|window| self.place(window)).filter(|place| place.width > 5 && place.height > 5).collect()
        }

        /// The window that a click there reaches.
        pub(crate) fn window_at(&self, x: i32, y: i32) -> Option<u32> {
            let there = self.conn.translate_coordinates(self.root, self.root, x as i16, y as i16).ok()?.reply().ok()?.child;
            let known = self.clients().into_iter().find(|window| self.outermost(*window) == Some(there));
            known.or(Some(there)).filter(|window| *window != 0)
        }

        /// The windows of the app, each with the outermost one that it is in.
        fn own(&self, app: &PickedApp) -> Vec<(u32, u32)> {
            let belongs = |window| self.told(window, "_NET_WM_PID") == [app.process.pid];
            if !belongs(app.window as u32) || read_linux_process_identity(app.process.pid) != Some(app.process) {
                return Vec::new();
            }
            // A menu is not in the list of the window manager. It lies on the screen itself.
            let all = self.told(self.root, "_NET_CLIENT_LIST").into_iter().chain(self.outer());
            all.filter(|window| belongs(*window)).filter_map(|window| Some((self.outermost(window)?, window))).collect()
        }

        fn owns(&self, app: &PickedApp, outermost: u32) -> bool {
            self.own(app).iter().any(|(outer, _)| *outer == outermost)
        }

        /// The places of all windows, the lowest first, and whether they belong to the app.
        fn windows(&self, app: &PickedApp) -> Vec<(Rect, bool)> {
            let own = self.own(app);
            let mut windows = Vec::new();
            for outer in self.outer() {
                let paints = || {
                    let is = self.conn.get_window_attributes(outer).ok()?.reply().ok()?;
                    Some(is.map_state == MapState::VIEWABLE && is.class == WindowClass::INPUT_OUTPUT)
                };
                if paints() != Some(true) {
                    continue;
                }
                let inner: Vec<_> = own.iter().filter(|(frame, _)| *frame == outer).map(|(_, inner)| *inner).collect();
                if inner.is_empty() {
                    // What Mini shows over the whole screen lets clicks through and hides nothing.
                    let mini = self.told(outer, "_NET_WM_PID") == [std::process::id()];
                    let parts = self.parts(outer, if mini { SK::INPUT } else { SK::BOUNDING });
                    windows.extend(parts.into_iter().map(|part| (part, false)));
                }
                for window in inner {
                    // Left, right, top and bottom of a shadow, if the app itself draws one around its window.
                    let shown = match self.told(window, "_GTK_FRAME_EXTENTS")[..] {
                        [left, right, top, bottom] => {
                            let place = self.parts(window, SK::BOUNDING).into_iter().next();
                            Vec::from_iter(place.map(|place| Rect {
                                x: place.x + left as i32,
                                y: place.y + top as i32,
                                width: place.width.saturating_sub(left + right),
                                height: place.height.saturating_sub(top + bottom),
                            }))
                        }
                        _ => self.parts(outer, SK::BOUNDING),
                    };
                    windows.extend(shown.into_iter().map(|part| (part, true)));
                }
            }
            windows.extend(self.desktop().into_iter().map(|part| (part, false)));
            windows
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
mod native {
    use super::{PickedApp, Way, APP_OUT_OF_REACH, FORWARD};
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
            let ask = || {
                let scale = screen().ok()?.scale;
                let [x, y] = [x, y].map(|pixel| (f64::from(pixel) + 0.5) / scale);
                Some(mac_tree::takes_click(self.pid()?, (x, y)))
            };
            ask().unwrap_or(false)
        }

        pub(super) fn in_front(&self) -> bool {
            self.pid().is_some_and(mac_tree::is_in_front)
        }

        pub(super) fn pointer(&self) -> Option<(i32, i32)> {
            Some(screen().ok()?.pointer_pixel())
        }

        pub(super) fn bounds(&self) -> Option<Rect> {
            let scale = screen().ok()?.scale;
            let top = self.windows().into_iter().find(|window| window.layer == 0)?;
            let [x, y, width, height] = top.frame.map(|points| (points * scale).round() as i32);
            Some(Rect { x, y, width: width.max(0) as u32, height: height.max(0) as u32 })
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

    /// The number of a window.
    pub(super) type Own = i64;

    impl Way {
        pub(super) fn open(&mut self) {
            let Ok(scale) = screen().map(|screen| screen.scale) else { return };
            for (x, y) in &self.places {
                for window in mac_tree::own_windows_at([x, y].map(|pixel| (f64::from(*pixel) + 0.5) / scale).into()) {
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
                    bail!(APP_OUT_OF_REACH);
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
