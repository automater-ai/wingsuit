// SPDX-License-Identifier: Apache-2.0
//! What Control asks before it acts on a real screen of Windows, in the app of another program.
//!
//! These tests open a window, press, click and type, so they run on a test machine only:
//! `cargo test -p automater-os-control --test check_windows -- --ignored --test-threads=1`
#![cfg(windows)]

use automater_os_control::{process_identity, LocalDesktopTarget, NativePlatformDriver};
use automater_std::{err::Result, runtime::block_on};
use automater_wingsuit_core::{
    safety::UNSEEN, ActionResult, BoxFuture, CaptureScope, Command, ExecutionMode, InstantContext, LocalHeuristicDecider,
    MouseButton, PlanRequest, PlannerBackend, TaskReport, VerifiedCommand, WingsuitEngine, WingsuitSeatArbiter, WingsuitTarget,
};
use std::{
    cell::RefCell,
    os::windows::process::CommandExt,
    process::Child,
    sync::{
        atomic::{AtomicIsize, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetFocus, SetFocus, VK_LBUTTON},
            WindowsAndMessaging::*,
        },
    },
};

// Keep the fixture UI visible without opening an extra console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TITLE: &str = "AUTOMATER_CHECK_TEST_APP";
const OPEN: i32 = 30;
const DELETE: i32 = 31;
/// More controls come before this one than the list for the model takes.
const DELETE_ACCOUNT: i32 = 100;
const SECRET: i32 = 101;
const NAME: i32 = 102;
/// Keeps the app busy for a while.
const SLOW: i32 = 103;
/// The button of the dialog.
const DELETE_ALL: i32 = 104;
const NOTICED: i32 = 199;
/// Gives a control the focus.
const FOCUS: u32 = WM_APP;
/// Where an entry of the open menu is.
const ENTRY: u32 = WM_APP + 1;
/// Makes a button the one that Enter presses while a field has the focus.
const DEFAULT: u32 = WM_APP + 2;
/// Opens a dialog with one button, and tells which window that is.
const ASK: u32 = WM_APP + 3;
/// How many milliseconds "Slow" takes from now on.
const TAKES: u32 = WM_APP + 4;

/// The other program. The harness starts this very file a second time with `TITLE` set.
#[test]
#[ignore = "helper: the app that the other tests act on"]
fn app_under_test() {
    let Ok(title) = std::env::var(TITLE) else { return };
    unsafe {
        let instance = GetModuleHandleW(None).unwrap().into();
        let class = w!("AutomaterCheckApp");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: class, ..Default::default() });
        let (menu, file) = (CreateMenu().unwrap(), CreatePopupMenu().unwrap());
        AppendMenuW(file, MF_STRING, OPEN as usize, w!("&Open")).unwrap();
        AppendMenuW(file, MF_STRING, DELETE as usize, w!("&Delete")).unwrap();
        AppendMenuW(menu, MF_POPUP, file.0 as usize, w!("&File")).unwrap();
        let app = CreateWindowExW(
            WS_EX_TOPMOST, class, &HSTRING::from(title), WS_OVERLAPPEDWINDOW, 60, 60, 640, 420, None, Some(menu),
            Some(instance), None,
        )
        .unwrap();
        let part = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: i32, (x, y, w, h): (i32, i32, i32, i32)| {
            let (style, id) = (style | WS_CHILD | WS_VISIBLE | WS_TABSTOP, Some(HMENU(id as usize as *mut _)));
            CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), style, x, y, w, h, Some(app), id, None, None)
                .unwrap();
        };
        let (button, field, border) = (w!("BUTTON"), w!("EDIT"), WS_BORDER);
        for id in 1..=70 {
            part(button, &format!("{id}"), WINDOW_STYLE(0), 200 + id, (150 + 32 * ((id - 1) % 14), 10 + 22 * ((id - 1) / 14), 30, 20));
        }
        part(button, "Delete account", WINDOW_STYLE(0), DELETE_ACCOUNT, (150, 200, 140, 28));
        part(field, "", border | WINDOW_STYLE(ES_PASSWORD as u32), SECRET, (300, 200, 120, 24));
        part(field, "", border, NAME, (430, 200, 120, 24));
        part(button, "Slow", WINDOW_STYLE(0), SLOW, (150, 232, 140, 24));
        part(w!("STATIC"), "", WINDOW_STYLE(0), NOTICED, (150, 260, 400, 24));
        let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            // Tab and Enter work as in a dialog.
            if !IsDialogMessageW(GetAncestor(message.hwnd, GA_ROOT), &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

/// Writes whatever it notices into a line of its own, where the tests can read it.
unsafe extern "system" fn proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    static HAD_FOCUS: AtomicIsize = AtomicIsize::new(0);
    static ON_ENTER: AtomicIsize = AtomicIsize::new(0);
    static SLOW_TAKES: AtomicIsize = AtomicIsize::new(6_000);
    match message {
        // Like every real app it gives the focus back to the control that had it.
        WM_ACTIVATE if wide.0 & 0xffff == WA_INACTIVE as usize => HAD_FOCUS.store(GetFocus().0 as isize, Ordering::SeqCst),
        WM_ACTIVATE if HAD_FOCUS.load(Ordering::SeqCst) != 0 => {
            let _ = SetFocus(Some(HWND(HAD_FOCUS.load(Ordering::SeqCst) as *mut _)));
            return LRESULT(0);
        }
        WM_COMMAND if matches!((wide.0 >> 16) as u32, BN_CLICKED | EN_CHANGE) => {
            if let Ok(line) = GetDlgItem(Some(window), NOTICED) {
                let text = HSTRING::from(format!("{}[{}]", text_of(line), wide.0 & 0xffff));
                let _ = SetWindowTextW(line, &text);
            }
            if wide.0 & 0xffff == SLOW as usize {
                std::thread::sleep(Duration::from_millis(SLOW_TAKES.load(Ordering::SeqCst) as u64));
            }
        }
        TAKES => SLOW_TAKES.store(wide.0 as isize, Ordering::SeqCst),
        FOCUS => {
            let part = GetDlgItem(Some(window), wide.0 as i32).unwrap_or_default();
            let _ = SetFocus(Some(part));
            // In a dialog Enter presses the button that has the focus.
            if wide.0 as i32 == DELETE_ACCOUNT {
                SendMessageW(part, BM_SETSTYLE, Some(WPARAM(BS_DEFPUSHBUTTON as usize)), Some(LPARAM(1)));
            }
        }
        DEFAULT => {
            ON_ENTER.store(wide.0 as isize, Ordering::SeqCst);
            let button = GetDlgItem(Some(window), wide.0 as i32).unwrap_or_default();
            SendMessageW(button, BM_SETSTYLE, Some(WPARAM(BS_DEFPUSHBUTTON as usize)), Some(LPARAM(1)));
        }
        DM_GETDEFID if ON_ENTER.load(Ordering::SeqCst) != 0 => {
            return LRESULT((DC_HASDEFID as isize) << 16 | ON_ENTER.load(Ordering::SeqCst));
        }
        ASK => {
            let (class, instance) = (w!("AutomaterCheckQuestion"), GetModuleHandleW(None).unwrap().into());
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(question), hInstance: instance, lpszClassName: class, ..Default::default() });
            let (style, own) = (WS_POPUP | WS_CAPTION | WS_VISIBLE, Some(instance));
            let dialog =
                CreateWindowExW(WS_EX_TOPMOST, class, w!("Question"), style, 200, 200, 300, 140, Some(window), None, own, None);
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32);
            let (looks, id) = (WINDOW_EX_STYLE(0), Some(HMENU(DELETE_ALL as usize as *mut _)));
            let button =
                CreateWindowExW(looks, w!("BUTTON"), w!("Delete all"), style, 80, 30, 120, 30, dialog.ok(), id, None, None).unwrap();
            let _ = SetFocus(Some(button));
            return LRESULT(button.0 as isize);
        }
        ENTRY => {
            let mut place = RECT::default();
            let _ = GetMenuItemRect(None, GetSubMenu(GetMenu(window), 0), wide.0 as u32, &mut place);
            return LRESULT(((place.top + place.bottom) / 2 * 0x10000 + (place.left + place.right) / 2) as isize);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ => {}
    }
    DefWindowProcW(window, message, wide, long)
}

/// The dialog leaves everything to the window that it belongs to.
unsafe extern "system" fn question(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    match message {
        WM_COMMAND => SendMessageW(GetWindow(window, GW_OWNER).unwrap(), message, Some(wide), Some(long)),
        _ => DefWindowProcW(window, message, wide, long),
    }
}

fn middle(window: HWND) -> (i32, i32) {
    let mut place = RECT::default();
    unsafe { GetWindowRect(window, &mut place) }.unwrap();
    ((place.left + place.right) / 2, (place.top + place.bottom) / 2)
}

unsafe fn text_of(window: HWND) -> String {
    let mut text = [0u16; 512];
    let length = SendMessageW(window, WM_GETTEXT, Some(WPARAM(text.len())), Some(LPARAM(text.as_mut_ptr() as isize)));
    String::from_utf16_lossy(&text[..length.0 as usize])
}

/// A page with three parts side by side: a risky button, a harmless one that brings a risky one to
/// its own place, and next to nothing. The title tells what was pressed. The first click keeps the
/// page busy for a while.
const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>not yet</title>
<style>
  body { margin: 0 } #rows { margin-left: 80% }
  ul, p, td, blockquote { margin: 0; padding: 0 }
  [id]:not(#rows) { position: fixed; top: 0; width: 40%; height: 100% }
  #all { z-index: 1 } #all, #edit { left: 40% } #account { left: 0 }
</style>
<button id=all hidden>Delete all</button><button id=account>Delete account</button><button id=edit>Edit</button><div id=rows></div>
<script>
  let busy = BUSY;
  onclick = ({ target }) => {
    if (target.matches('[id]:not(#rows)')) document.title += `[${target.id}]`; else (text ?? account).focus();
    if (target == edit) all.hidden = false;
    for (const end = performance.now() + busy; performance.now() < end;);
    busy = 0;
  };
  rows.innerHTML = '<button>Row</button><br>'.repeat(ROWS);
  if ('DEEP') rows.innerHTML = 'DEEP'.repeat(12) + '<p tabindex=0>' + 'Only a text. '.repeat(500);
  const text = rows.querySelector('p');
  document.title = 'NAME';
</script>"#;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(30), "waited too long for: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the model answers, if it is asked.
struct Lines(Vec<String>);

impl PlannerBackend for Lines {
    fn label(&self) -> String {
        "test".into()
    }
    fn plan_lines<'a>(&'a self, _: &'a PlanRequest) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

struct App {
    child: Child,
    window: HWND,
    target: Arc<LocalDesktopTarget<NativePlatformDriver>>,
    engine: RefCell<WingsuitEngine>,
    /// The page and what its browser keeps.
    folder: Option<std::path::PathBuf>,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = block_on(self.target.stop_all());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(folder) = &self.folder {
            // The other parts of the browser end a moment later.
            std::thread::sleep(Duration::from_millis(300));
            clear(folder);
        }
    }
}

/// Some folders of its cache Edge lets nobody remove, only the files in them.
fn clear(folder: &std::path::Path) {
    for path in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            clear(&path);
        }
        let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
    }
}

impl App {
    /// The app, in front.
    fn open() -> Self {
        let title = format!("Automater check {} {}", std::process::id(), now_ms());
        let mut app = std::process::Command::new(std::env::current_exe().unwrap());
        app.creation_flags(CREATE_NO_WINDOW);
        app.args(["--exact", "app_under_test", "--ignored", "--nocapture"]).env(TITLE, &title);
        Self::start(app, &title, |place| (place.left + 60, place.bottom - 40))
    }

    /// A page with this many rows in a browser of its own, in front. Nobody has asked yet what is on
    /// it, and it is busy for so many milliseconds. Instead of the rows it can have a text, with this
    /// around it twelve times.
    fn open_page(rows: usize, busy: usize, deep: &str) -> Self {
        let title = format!("Automater page {} {}", std::process::id(), now_ms());
        let dir = std::env::temp_dir().join(format!("wingsuit-check-test-{}", std::process::id())).join(&title);
        std::fs::create_dir_all(&dir).unwrap();
        let page = PAGE.replace("ROWS", &rows.to_string()).replace("BUSY", &busy.to_string());
        let page = page.replace("DEEP", deep).replace("NAME", &title);
        std::fs::write(dir.join("page.html"), page).unwrap();
        let folders = ["ProgramFiles(x86)", "ProgramFiles"].into_iter().filter_map(std::env::var_os);
        let edge = folders.map(|folder| std::path::Path::new(&folder).join(r"Microsoft\Edge\Application\msedge.exe"));
        let mut browser = std::process::Command::new(edge.into_iter().find(|edge| edge.exists()).expect("Edge is not here"));
        browser.creation_flags(CREATE_NO_WINDOW);
        browser.args(["--no-first-run", "--window-position=40,20", "--window-size=900,680"]);
        browser.arg(format!("--user-data-dir={}", dir.join("profile").display()));
        browser.arg(format!("--app={}", dir.join("page.html").display()));
        let mut app = Self::start(browser, &title, |place| (place.right - 60, place.bottom - 60));
        app.folder = Some(dir);
        app
    }

    /// Starts it and clicks at a place where nothing is, until it is in front.
    fn start(mut app: std::process::Command, title: &str, free: fn(RECT) -> (i32, i32)) -> Self {
        let (child, name) = (app.spawn().unwrap(), HSTRING::from(title));
        let mut window = HWND::default();
        until("the app window", || {
            window = unsafe { FindWindowW(None, &name) }.unwrap_or_default();
            !window.0.is_null() && unsafe { IsWindowVisible(window) }.as_bool()
        });
        let target = Arc::new(LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(Self::seat())));
        let app = Self { child, window, target, engine: RefCell::default(), folder: None };
        let mut place = RECT::default();
        unsafe { GetWindowRect(window, &mut place) }.unwrap();
        let (x, y) = free(place);
        until("the app in front", || {
            app.does(Command::Click { x, y, button: MouseButton::Left, count: 1 });
            unsafe { GetForegroundWindow() == window }
        });
        app
    }

    fn seat() -> Arc<WingsuitSeatArbiter> {
        let dir = std::env::temp_dir().join(format!("wingsuit-check-test-{}", std::process::id()));
        let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "test", "Test", 1, std::process::id()));
        assert!(seat.try_claim(now_ms(), true).unwrap());
        seat
    }

    /// The person picked it, so all steps go there.
    fn picked(mut self) -> Self {
        let process = process_identity(self.child.id()).unwrap();
        let driver = NativePlatformDriver::for_app(Self::seat(), self.window.0 as usize as u64, process);
        self.target = Arc::new(LocalDesktopTarget::new("local", driver));
        self
    }

    fn does(&self, command: Command) {
        let step = VerifiedCommand { command, mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        assert!(block_on(self.target.execute(step)).unwrap().ok);
        // The app takes a moment to follow.
        std::thread::sleep(Duration::from_millis(150));
    }

    fn part(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap()
    }

    fn center(&self, id: i32) -> (i32, i32) {
        middle(self.part(id))
    }

    fn name(&self, window: HWND, name: PCWSTR) {
        unsafe { SendMessageW(window, WM_SETTEXT, None, Some(LPARAM(name.as_ptr() as isize))) };
    }

    fn focus(&self, id: i32) {
        unsafe { SendMessageW(self.window, FOCUS, Some(WPARAM(id as usize)), None) };
    }

    /// The places of the menu "File" and of an entry in it.
    fn menu(&self, entry: usize) -> [(i32, i32); 2] {
        let mut file = RECT::default();
        unsafe { GetMenuItemRect(Some(self.window), GetMenu(self.window), 0, &mut file) }.unwrap();
        let file = ((file.left + file.right) / 2, (file.top + file.bottom) / 2);
        self.does(Command::Click { x: file.0, y: file.1, button: MouseButton::Left, count: 1 });
        let place = unsafe { SendMessageW(self.window, ENTRY, Some(WPARAM(entry)), None) }.0;
        for _ in 0..2 {
            self.does(Command::Press { chord: "esc".into() });
        }
        [file, ((place & 0xffff) as i32, (place >> 16) as i32)]
    }

    /// The way the model names a place: its picture is smaller than the screen.
    fn in_picture(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let screen = CaptureScope::WholeDisplay { display_index: 0 };
        let scale = block_on(self.target.capture_latest_frame(&screen)).unwrap().unwrap().scale;
        ((x as f32 / scale).round() as i32, (y as f32 / scale).round() as i32)
    }

    /// The way the model clicks in the middle of a page, so many percent from the left.
    fn click_in_page(&self, percent: i32) -> String {
        let mut place = RECT::default();
        let page = unsafe { FindWindowExW(Some(self.window), None, w!("Chrome_RenderWidgetHostHWND"), None) };
        unsafe { GetWindowRect(page.unwrap(), &mut place) }.unwrap();
        let (width, height) = (place.right - place.left, place.bottom - place.top);
        let (x, y) = self.in_picture((place.left + width * percent / 100, place.top + height / 2));
        format!("click {x} {y}")
    }

    /// What was pressed in the page so far.
    fn pressed(&self) -> String {
        let title = unsafe { text_of(self.window) };
        title.find('[').map_or(String::new(), |at| title[at..].into())
    }

    /// Runs an order in Drive and tells what it asks for.
    fn give(&self, order: &str, lines: &[&str]) -> Option<Command> {
        self.run(order, lines).awaiting_confirmation
    }

    fn run(&self, order: &str, lines: &[&str]) -> TaskReport {
        let report = block_on(self.engine.borrow_mut().run_utterance(
            order,
            ExecutionMode::Drive,
            &CaptureScope::WholeDisplay { display_index: 0 },
            &InstantContext::default(),
            self.target.clone(),
            &Lines(lines.iter().map(|line| line.to_string()).collect()),
            &LocalHeuristicDecider,
            None,
        ))
        .unwrap();
        // Nobody says yes sooner, and a press right after the last one would be a double click.
        std::thread::sleep(Duration::from_millis(600));
        report
    }

    /// Says yes to what the last order asked.
    fn yes(&self, command: &Command) -> ActionResult {
        let mut engine = self.engine.borrow_mut();
        let result = block_on(engine.confirm_pending_command(command, ExecutionMode::Drive, self.target.as_ref(), || false));
        // The app takes a moment to follow.
        std::thread::sleep(Duration::from_millis(150));
        result.unwrap()
    }

    /// Ids of what was pressed, chosen or changed so far.
    fn noticed(&self) -> String {
        unsafe { text_of(self.part(NOTICED)) }
    }
}

/// Stands for Mini: a window of the program that Control runs in, on top of all others.
struct Mini(isize);

impl Mini {
    fn open() -> Self {
        // It shows without the keyboard, and a click gives it that.
        let mini = Self::show(WS_EX_NOACTIVATE, [720, 60, 160, 90]);
        unsafe { SetWindowLongW(HWND(mini.0 as *mut _), GWL_EXSTYLE, WS_EX_TOPMOST.0 as i32) };
        mini
    }

    fn show(looks: WINDOW_EX_STYLE, [x, y, width, height]: [i32; 4]) -> Self {
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let instance = GetModuleHandleW(None).unwrap().into();
            let class = w!("AutomaterCheckMini");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(own), hInstance: instance, lpszClassName: class, ..Default::default() });
            let style = WS_POPUP | WS_BORDER | WS_VISIBLE;
            let (looks, name) = (looks | WS_EX_TOPMOST, w!("This is not Mini"));
            let window = CreateWindowExW(looks, class, name, style, x, y, width, height, None, None, Some(instance), None);
            let window = window.unwrap();
            let _ = SetLayeredWindowAttributes(window, COLORREF(0), 90, LWA_ALPHA);
            tell.send(window.0 as isize).unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                DispatchMessageW(&message);
            }
        });
        Self(told.recv().unwrap())
    }

    /// What a click on Allow does.
    fn click(&self, app: &App) {
        until("a click on our own window", || {
            app.does(Command::Click { x: 800, y: 105, button: MouseButton::Left, count: 1 });
            unsafe { GetForegroundWindow() }.0 as isize == self.0
        });
        std::thread::sleep(Duration::from_millis(600));
    }
}

impl Drop for Mini {
    fn drop(&mut self) {
        let _ = unsafe { PostMessageW(Some(HWND(self.0 as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

unsafe extern "system" fn own(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    if message == WM_DESTROY {
        PostQuitMessage(0);
    }
    DefWindowProcW(window, message, wide, long)
}

fn press(chord: &str) -> Command {
    Command::Press { chord: chord.into() }
}

#[test]
#[ignore = "opens a window and presses keys"]
fn enter_and_space_ask_when_a_risky_button_has_the_focus() {
    for key in ["enter", "space"] {
        let app = App::open();
        app.focus(DELETE_ACCOUNT);
        let asked = app.give("tidy up", &[&format!("press {key}"), "done"]);
        assert_eq!((asked, app.noticed().as_str()), (Some(press(key)), ""), "{key}");
        assert!(app.yes(&press(key)).ok, "{key}");
        assert_eq!(app.noticed(), "[100]", "{key} does press it");
    }
}

#[test]
#[ignore = "opens a window, presses keys and types"]
fn enter_asks_in_a_field_when_the_default_button_is_a_risky_one() {
    let app = App::open();
    let default = |id: i32| unsafe { SendMessageW(app.window, DEFAULT, Some(WPARAM(id as usize)), None) };
    default(DELETE_ACCOUNT);
    app.focus(NAME);
    let ask = |line| app.give("tidy up", &[line, "done"]).unwrap_or_else(|| panic!("{line}: {}", app.noticed()));
    ask(r#"type "\n""#);
    let asked = ask("press enter");
    assert_eq!(app.noticed(), "");
    let answer = app.yes(&asked);
    assert_eq!((answer.ok, app.noticed().as_str()), (true, "[100]"), "{answer:?}");
    // No other key presses it, and a harmless one needs no yes.
    assert_eq!(app.give("tidy up", &["press space", "done"]), None);
    assert_eq!(app.noticed(), "[100][102]");
    unsafe { SendMessageW(app.part(DELETE_ACCOUNT), BM_SETSTYLE, Some(WPARAM(BS_PUSHBUTTON as usize)), Some(LPARAM(1))) };
    default(201);
    assert_eq!(app.give("tidy up", &["press enter", "done"]), None);
    assert_eq!(app.noticed(), "[100][102][201]");
}

#[test]
#[ignore = "opens a window and types"]
fn nothing_is_typed_into_a_password_field_that_has_the_focus() {
    let app = App::open();
    app.focus(SECRET);
    assert_eq!(app.give("tidy up", &[r#"type "ab""#, "press c", "done"]), None);
    assert_eq!(app.noticed(), "");
    app.focus(NAME);
    app.give("tidy up", &[r#"type "ab""#, "done"]);
    assert_eq!(app.noticed(), "[102][102]");
}

/// A Tab can take what is typed next to any control of the window, and the window may have come
/// after the model was shown the screen.
#[test]
#[ignore = "opens a window"]
fn before_a_key_a_look_shows_the_whole_window() {
    let app = App::open();
    app.focus(NAME);
    let look = |places: &[(i32, i32)]| block_on(app.target.look(places)).unwrap().elements;
    let (before_a_key, before_a_click) = (look(&[]), look(&[app.center(DELETE_ACCOUNT)]));
    for seen in [&before_a_key, &before_a_click] {
        assert!(seen.iter().any(|el| el.focused && el.role == "field"), "{seen:#?}");
    }
    assert!(before_a_key.iter().any(|el| el.label == "1"), "{before_a_key:#?}");
    assert!(before_a_click.iter().any(|el| el.label == "Delete account"), "{before_a_click:#?}");
    assert!(before_a_click.len() < 5, "{before_a_click:#?}");
}

#[test]
#[ignore = "opens a window and clicks"]
fn a_short_click_asks_when_the_pointer_is_on_a_risky_button() {
    let app = App::open();
    let (x, y) = app.center(DELETE_ACCOUNT);
    app.does(Command::Move { x, y });
    let click = Command::Click { x, y, button: MouseButton::Left, count: 1 };
    assert_eq!((app.give("click", &[]), app.noticed().as_str()), (Some(click.clone()), ""));
    assert!(app.yes(&click).ok);
    assert_eq!(app.noticed(), "[100]");
}

#[test]
#[ignore = "opens a window and its menu"]
fn letting_go_on_an_entry_of_a_menu_asks_and_a_yes_chooses_it() {
    let lines = |app: &App, places: [(i32, i32); 2]| {
        let [(x1, y1), (x2, y2)] = places.map(|place| app.in_picture(place));
        [format!("move {x1} {y1}"), "hold mouse left".into(), format!("move {x2} {y2}"), "release mouse".into(), "done".into()]
    };
    let app = App::open();
    let places = app.menu(1);
    let asked = app.give("tidy up", &lines(&app, places).each_ref().map(String::as_str));
    assert_eq!(app.noticed(), "");
    let Some(Command::Drag { x1, y1, x2, y2 }) = asked else { panic!("{asked:?}") };
    // The picture is not exact to the pixel.
    for (is, was) in [x1, y1, x2, y2].into_iter().zip(places.into_iter().flat_map(|(x, y)| [x, y])) {
        assert!((is - was).abs() < 3, "{asked:?} is not {places:?}");
    }
    assert!(app.yes(&asked.unwrap()).ok);
    assert_eq!(app.noticed(), "[31]");

    let app = App::open();
    let asked = app.give("tidy up", &lines(&app, app.menu(0)).each_ref().map(String::as_str));
    assert_eq!((asked, app.noticed().as_str()), (None, "[30]"), "to open something is harmless");
}

#[test]
#[ignore = "opens a window and its menu"]
fn enter_asks_when_a_risky_entry_of_a_menu_is_marked() {
    let app = App::open();
    // Without this a dialog keeps Alt+F to itself.
    app.focus(NAME);
    let asked = app.give("tidy up", &["press alt+f", "press down", "press enter", "done"]);
    assert_eq!((asked, app.noticed().as_str()), (Some(press("enter")), ""));
    assert!(app.yes(&press("enter")).ok);
    assert_eq!(app.noticed(), "[31]");

    let app = App::open();
    app.focus(NAME);
    app.give("tidy up", &["press alt+f", "press down", "press enter", "done"]);
    app.does(press("up"));
    let answer = app.yes(&press("enter"));
    assert_eq!((answer.ok, answer.message.as_str(), app.noticed().as_str()), (false, LATE, ""), "another one is marked");
}

const LATE: &str = "The screen changed. Please ask again.";

#[test]
#[ignore = "opens a window, clicks and presses keys"]
fn a_yes_counts_only_for_what_was_asked_about() {
    let changes: [(&str, fn(&App)); 3] = [
        ("another window", |app| app.name(app.window, w!("Another window"))),
        ("another button at its place", |app| app.name(app.part(DELETE_ACCOUNT), w!("Delete everything"))),
        ("the keyboard is somewhere else", |app| app.focus(NAME)),
    ];
    for (name, change) in changes {
        for with_a_key in [true, false] {
            let app = App::open();
            app.focus(DELETE_ACCOUNT);
            let (x, y) = app.in_picture(app.center(DELETE_ACCOUNT));
            let line = if with_a_key { "press enter".into() } else { format!("click {x} {y}") };
            let asked = app.give("tidy up", &[&line, "done"]).expect(&line);
            change(&app);
            let answer = app.yes(&asked);
            // A click has nothing to do with the keyboard.
            let counts = !with_a_key && name == "the keyboard is somewhere else";
            assert_eq!((answer.ok, answer.message == LATE), (counts, !counts), "{line}, {name}: {answer:?}");
            assert_eq!(app.noticed(), if counts { "[100]" } else { "" }, "{line}, {name}");
        }
    }
}

/// Another window of the app can show the very same question.
#[test]
#[ignore = "opens two windows, clicks and presses keys"]
fn a_yes_to_a_dialog_counts_only_for_the_window_it_belongs_to() {
    for (another, by_then) in [(false, "[104]"), (true, "")] {
        for with_a_key in [true, false] {
            let app = App::open();
            let button = HWND(unsafe { SendMessageW(app.window, ASK, None, None) }.0 as *mut _);
            let (x, y) = app.in_picture(middle(button));
            let line = if with_a_key { "press enter".into() } else { format!("click {x} {y}") };
            let asked = app.give("tidy up", &[&line, "done"]).expect(&line);
            if another {
                app.name(app.window, w!("Another album"));
            }
            let answer = app.yes(&asked);
            assert_eq!((answer.ok, app.noticed().as_str()), (!another, by_then), "{line}: {answer:?}");
        }
    }
}

/// Mini has the keyboard while somebody types an order in it, and after a click on Allow.
#[test]
#[ignore = "opens two windows, clicks and presses keys"]
fn keys_go_to_the_app_behind_our_own_window() {
    for (name, by_then) in [("", "[100]"), ("Another window", "")] {
        let (app, mini) = (App::open(), Mini::open());
        // Mini goes by what lies behind it, and what stays on top was not in use before.
        unsafe { SetWindowPos(app.window, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
        app.focus(DELETE_ACCOUNT);
        mini.click(&app);
        let asked = app.give("tidy up", &["press enter", "done"]);
        assert_eq!((asked, app.noticed().as_str()), (Some(press("enter")), ""), "it has to see the app");
        if !name.is_empty() {
            app.name(app.window, w!("Another window"));
        }
        mini.click(&app);
        let answer = app.yes(&press("enter"));
        assert_eq!((answer.ok, app.noticed().as_str()), (name.is_empty(), by_then), "{answer:?}");
        // The same for a key that nobody has to check, and to undo something.
        app.focus(NAME);
        mini.click(&app);
        app.does(press("a"));
        assert_eq!(app.noticed(), format!("{by_then}[102]"));
    }
}

/// Mini draws over the whole screen, and that lets clicks through.
#[test]
#[ignore = "opens two windows and clicks"]
fn what_lets_clicks_through_hides_nothing() {
    let app = App::open();
    let _drawing = Mini::show(WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT, [0, 0, 1000, 700]);
    std::thread::sleep(Duration::from_millis(300));
    let place = app.center(DELETE_ACCOUNT);
    let seen = block_on(app.target.look(&[place])).unwrap();
    assert!(seen.elements.iter().any(|el| el.label == "Delete account"), "{seen:#?}");
    assert!(seen.target_app.as_deref().is_some_and(|name| name.starts_with("Automater check")), "{seen:#?}");
    let (x, y) = app.in_picture(place);
    let asked = app.give("tidy up", &[&format!("click {x} {y}"), "done"]).expect("a click there asks");
    let answer = app.yes(&asked);
    assert_eq!((answer.ok, app.noticed().as_str()), (true, "[100]"), "{answer:?}");
}

/// Nobody can tell what Enter presses while the app does not answer.
#[test]
#[ignore = "opens a window, clicks and presses keys"]
fn a_step_asks_while_the_app_does_not_answer() {
    let app = App::open();
    let (x, y) = app.in_picture(app.center(SLOW));
    let report = app.run("tidy up", &[&format!("click {x} {y}"), "press enter", "done"]);
    assert_eq!(report.awaiting_confirmation, Some(press("enter")));
    assert!(report.steps[1].decision.reason.starts_with(UNSEEN), "{report:#?}");
    // Once it answers again, Enter is on a button that needs a yes of its own.
    app.focus(DELETE_ACCOUNT);
    let answer = app.yes(&press("enter"));
    assert_eq!((answer.ok, answer.message.as_str(), app.noticed().as_str()), (false, LATE, "[103]"));
}

/// The window of Mini has a hole there for the look and for the step, and in between it has none.
#[test]
#[ignore = "opens two windows and clicks"]
fn a_step_asks_while_a_picked_app_under_our_own_window_does_not_answer() {
    let app = App::open();
    let place = app.center(DELETE_ACCOUNT);
    let [slow, delete] = [app.center(SLOW), place].map(|place| app.in_picture(place)).map(|(x, y)| format!("click {x} {y}"));
    let app = app.picked();
    // To read all of an app that hangs takes longer than one look, and then it is an empty list.
    unsafe { SendMessageW(app.window, TAKES, Some(WPARAM(16_000)), None) };
    let _mini = Mini::show(WS_EX_NOACTIVATE, [place.0 - 60, place.1 - 30, 120, 40]);
    let report = app.run("tidy up", &[&slow, &delete, "done"]);
    assert_eq!((report.awaiting_confirmation.is_some(), app.noticed().as_str()), (true, "[103]"), "{report:#?}");
    assert!(report.steps[1].decision.reason.starts_with(UNSEEN), "{report:#?}");
}

/// A browser names what is on a page only some time after somebody first asked for it.
#[test]
#[ignore = "opens a browser, clicks and presses keys"]
fn a_page_that_nobody_read_before_asks_as_well() {
    for rows in [0, 4000] {
        for with_a_key in [false, true] {
            let app = App::open_page(rows, 0, "");
            let line = if with_a_key { "press enter".into() } else { app.click_in_page(20) };
            let asked = app.give("tidy up", &[&line, "done"]);
            assert_eq!((asked.is_some(), app.pressed().as_str()), (true, ""), "{line}, {rows} rows");
            assert!(app.yes(&asked.unwrap()).ok, "{line}, {rows} rows");
            until("the page to notice it", || app.pressed() == "[account]");
        }
    }
}

/// A browser tells at first what was at a place before, or around it.
#[test]
#[ignore = "opens a browser and clicks"]
fn a_button_in_a_page_asks_whatever_was_there_before() {
    for (first, then, pressed) in [(60, 60, "[edit]"), (95, 20, "")] {
        let app = App::open_page(0, 0, "");
        let asked = app.give("tidy up", &[&app.click_in_page(first), &app.click_in_page(then), "done"]);
        assert_eq!((asked.is_some(), app.pressed().as_str()), (true, pressed), "a click at {first} % and one at {then} %");
    }
}

/// Like in a long exchange of mails, where each quotes the one before. No button is near, and the page
/// itself is far away.
#[test]
#[ignore = "opens a browser, clicks and presses keys"]
fn a_text_deep_in_a_page_asks_nothing() {
    let mut asked = Vec::new();
    for deep in ["<ul><li>", "<blockquote>", "<table><tr><td>", "<div role=group>"] {
        for with_a_key in [false, true] {
            let app = App::open_page(0, 0, deep);
            let line = if with_a_key { "press space".into() } else { app.click_in_page(95) };
            let report = app.run("tidy up", &[&line, "done"]);
            let went_out = report.steps[0].result.as_ref().is_some_and(|step| step.ok);
            println!("{deep} {line}: {went_out}, {} in {:.0} ms", report.steps[0].decision.reason, report.clocks.dispatch_ms);
            asked.extend((!went_out).then(|| format!("{deep} {line}")));
        }
    }
    assert_eq!(asked, [""; 0]);
}

#[test]
#[ignore = "opens a browser, clicks and presses keys"]
fn a_page_that_does_not_answer_asks() {
    for with_a_key in [false, true] {
        let app = App::open_page(0, 8_000, "");
        let line = if with_a_key { "press enter".into() } else { app.click_in_page(20) };
        let report = app.run("tidy up", &[&line, "done"]);
        assert_eq!((report.awaiting_confirmation.is_some(), app.pressed().as_str()), (true, ""), "{line}");
        assert!(report.steps[0].decision.reason.starts_with(UNSEEN), "{report:#?}");
        assert!(app.yes(&report.awaiting_confirmation.unwrap()).ok, "{line}");
        until("the page to notice it", || app.pressed() == "[account]");
    }
}

#[test]
#[ignore = "opens a window and its menu"]
fn a_stop_chooses_nothing_from_an_open_menu() {
    let app = App::open();
    let [(x1, y1), (x2, y2)] = app.menu(1);
    for step in [Command::Move { x: x1, y: y1 }, Command::HoldMouse { button: MouseButton::Left }, Command::Move { x: x2, y: y2 }] {
        app.does(step);
    }
    let menu_is_open = || unsafe { FindWindowW(w!("#32768"), None).is_ok_and(|menu| IsWindowVisible(menu).as_bool()) };
    let button_is_down = || unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) } < 0;
    assert_eq!((menu_is_open(), button_is_down()), (true, true));
    block_on(app.target.stop_all()).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!((button_is_down(), app.noticed().as_str()), (false, ""));
}

#[test]
#[ignore = "opens a window and presses keys"]
fn a_window_is_not_closed_with_keys_one_after_the_other() {
    let app = App::open();
    let asked = app.give("tidy up", &["hold alt", "press f4", "done"]);
    assert_eq!((asked, unsafe { IsWindow(Some(app.window)) }.as_bool()), (Some(press("alt+f4")), true));
}
