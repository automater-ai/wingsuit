// SPDX-License-Identifier: Apache-2.0
//! Drive in one app that the person picked, and on the whole screen without this program, on
//! X11. The tests run on a hidden screen of their own (Xvfb), never on the person's. Without
//! Xvfb and xdotool they are skipped.
#![cfg(target_os = "linux")]

use automater_os_control::{
    blackout_rgba_rects, is_all_black_rgba, process_identity, LocalDesktopTarget, NativePlatformDriver, PlatformDriver,
    RawFrame, APP_OUT_OF_REACH, MINI_IN_THE_WAY,
};
use automater_std::runtime::block_on;
use automater_wingsuit_core::{
    safety::SilentApp, CaptureScope, Command, ExecutionMode, MouseButton, SemanticTree, VerifiedCommand,
    WingsuitSeatArbiter, WingsuitTarget,
};
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, SystemTime},
};
use x11rb::{
    connection::Connection,
    protocol::{
        composite::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConfigureWindowAux, ConnectionExt as _,
            CreateWindowAux, EventMask, InputFocus, PropMode, Rectangle, StackMode, WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const GREY: u32 = 0xd0d0d0;
const PINK: u32 = 0xff00ff;
const BLUE: u32 = 0x0000ff;
const GREEN: u32 = 0x00a000;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(program: &str, args: &[&str]) -> Option<Running> {
    let mut command = std::process::Command::new(program);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok().map(Running)
}

/// A program with windows, as the screen knows it.
struct App {
    conn: RustConnection,
    root: u32,
    pid: u32,
}

type Place = (i16, i16, u16, u16);

impl App {
    fn new(pid: u32) -> Self {
        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        Self { conn, root, pid }
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom
    }

    fn tell(&self, window: u32, name: &str, kind: AtomEnum, numbers: &[u32]) {
        self.conn.change_property32(PropMode::REPLACE, window, self.atom(name), kind, numbers).unwrap();
        self.conn.sync().unwrap();
    }

    fn open(&self, inside: u32, (x, y, width, height): Place, kind: WindowClass, looks: &CreateWindowAux) -> u32 {
        let window = self.conn.generate_id().unwrap();
        self.conn.create_window(0, window, inside, x, y, width, height, 0, kind, 0, looks).unwrap().check().unwrap();
        self.tell(window, "_NET_WM_PID", AtomEnum::CARDINAL, &[self.pid]);
        self.conn.map_window(window).unwrap();
        self.conn.sync().unwrap();
        window
    }

    fn window(&self, inside: u32, colour: u32, place: Place) -> u32 {
        let hears = EventMask::BUTTON_PRESS | EventMask::KEY_PRESS;
        let looks = CreateWindowAux::new().background_pixel(colour).event_mask(hears);
        self.open(inside, place, WindowClass::INPUT_OUTPUT, &looks)
    }

    fn shape(&self, window: u32, kind: SK, parts: &[Rectangle]) {
        self.conn.shape_rectangles(SO::SET, kind, ClipOrdering::UNSORTED, window, 0, 0, parts).unwrap();
        self.conn.sync().unwrap();
    }

    fn bring_forward(&self, window: u32) {
        self.conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).unwrap();
        self.conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap();
        self.conn.sync().unwrap();
    }

    /// What it was told since the last look: mouse buttons, and "key" for each key.
    fn heard(&self) -> Vec<String> {
        std::thread::sleep(Duration::from_millis(50));
        self.conn.sync().unwrap();
        let mut heard = Vec::new();
        while let Some(event) = self.conn.poll_for_event().unwrap() {
            match event {
                Event::ButtonPress(event) => {
                    heard.push(format!("button {} at {},{}", event.detail, event.root_x, event.root_y));
                }
                Event::KeyPress(_) => heard.push("key".into()),
                _ => {}
            }
        }
        heard
    }
}

/// A window manager that knows one thing: it brings a window forward when it is asked to, and says so.
fn manage_windows() {
    let manager = App::new(1);
    let forward = manager.atom("_NET_ACTIVE_WINDOW");
    manager.tell(manager.root, "_NET_SUPPORTED", AtomEnum::ATOM, &[forward]);
    let hears = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
    manager.conn.change_window_attributes(manager.root, &hears).unwrap();
    manager.conn.sync().unwrap();
    std::thread::spawn(move || {
        while let Ok(event) = manager.conn.wait_for_event() {
            let Event::ClientMessage(asked) = event else { continue };
            if asked.type_ == forward {
                let frame = manager.conn.query_tree(asked.window).unwrap().reply().unwrap().parent;
                manager.bring_forward(if frame == manager.root { asked.window } else { frame });
                manager.conn.set_input_focus(InputFocus::PARENT, asked.window, x11rb::CURRENT_TIME).unwrap();
                manager.tell(manager.root, "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, &[asked.window]);
            }
        }
    });
}

/// Two programs on a screen of their own. The picked one is at 100,100 and has a frame around
/// its window; the other one lies over its lower right corner and has the keyboard.
struct Stage {
    app: App,
    other: App,
    manager: App,
    front: u32,
    window: u32,
    seat: Arc<WingsuitSeatArbiter>,
    target: LocalDesktopTarget<NativePlatformDriver>,
    picked: Running,
    _programs: [Running; 2],
    /// Where the seat notes who has control.
    dir: PathBuf,
    // The tests of this file run at the same time, and there is one DISPLAY for all.
    _alone: MutexGuard<'static, ()>,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Stage {
    fn set() -> Option<Self> {
        static ALONE: Mutex<()> = Mutex::new(());
        static SCREENS: AtomicU32 = AtomicU32::new(0);
        let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        // A number of its own, so that no other screen can ever be meant. The highest one is 59535.
        let number = 1_000 + (std::process::id() * 10 + SCREENS.fetch_add(1, Ordering::Relaxed)) % 50_000;
        let display = format!(":{number}");
        let size = ["-screen", "0", "800x600x24", "-nolisten", "tcp"];
        let server = start("Xvfb", &[&[&display[..], "-displayfd", "1"][..], &size].concat());
        let (Some(mut server), Some(_)) = (server, start("xdotool", &["version"])) else {
            eprintln!("skipped: Xvfb or xdotool is not installed");
            return None;
        };
        let mut ready = String::new();
        BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        assert_eq!(format!(":{}", ready.trim()), display, "Xvfb did not start");
        std::env::set_var("DISPLAY", display);
        manage_windows();

        let (picked, another) = (start("sleep", &["600"]).unwrap(), start("sleep", &["600"]).unwrap());
        let (app, other, manager) = (App::new(picked.0.id()), App::new(another.0.id()), App::new(1));
        let frame = manager.window(manager.root, BLUE, (90, 80, 320, 230));
        let window = app.window(frame, GREY, (10, 20, 300, 200));
        let front = other.window(other.root, PINK, (300, 200, 300, 200));
        for (app, window, name) in [(&app, window, "Notes"), (&other, front, "Bank")] {
            let (title, text) = (AtomEnum::WM_NAME, AtomEnum::STRING);
            app.conn.change_property8(PropMode::REPLACE, window, title, text, name.as_bytes()).unwrap();
            app.conn.sync().unwrap();
        }
        manager.tell(manager.root, "_NET_CLIENT_LIST", AtomEnum::WINDOW, &[front, window]);
        manager.tell(manager.root, "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, &[front]);
        other.bring_forward(front);

        let dir = std::env::temp_dir().join(format!("picked-app-{number}"));
        let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, std::process::id()));
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
        assert!(seat.try_claim(now, true).unwrap());
        let target = LocalDesktopTarget::new("local", Self::driver(&seat, window, app.pid));
        let _programs = [server, another];
        Some(Self { app, other, manager, front, window, seat, target, picked, _programs, dir, _alone: alone })
    }

    fn driver(seat: &Arc<WingsuitSeatArbiter>, window: u32, pid: u32) -> NativePlatformDriver {
        NativePlatformDriver::for_app(seat.clone(), window.into(), process_identity(pid).unwrap())
    }

    fn picture(&self) -> Option<RawFrame> {
        let start_time_ns = process_identity(self.app.pid).unwrap().start_time_ns;
        let scope = CaptureScope::PrivateApp { pid: self.app.pid, start_time_ns, app_name: "app".into() };
        let raw = block_on(Self::driver(&self.seat, self.window, self.app.pid).capture_raw(&scope)).unwrap();
        // The way an order asks for it. This app does not tell where its password fields are, so
        // nothing of it can be seen in what goes out.
        let sent = block_on(self.target.capture_latest_frame(&scope)).unwrap();
        assert_eq!(sent.is_some(), raw.is_some());
        if let Some(raw) = &raw {
            let mut sent = raw.rgba.clone();
            blackout_rgba_rects(&mut sent, raw.width, raw.height, &raw.sensitive_rects);
            assert!(!raw.password_detection_uncertain && is_all_black_rgba(&sent, raw.width, raw.height));
        }
        raw
    }

    fn run(&self, command: Command) -> Result<bool, String> {
        let step = VerifiedCommand { command, mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        block_on(self.target.execute(step)).map(|done| done.ok).map_err(|refused| refused.to_string())
    }

    /// Who gets a step.
    fn heard(&self, step: Command) -> (Vec<String>, Vec<String>) {
        assert_eq!(self.run(step.clone()), Ok(true), "{step:?}");
        (self.app.heard(), self.other.heard())
    }
}

fn colour(picture: &RawFrame, x: i32, y: i32) -> u32 {
    let at = 4 * (y as usize * picture.width as usize + x as usize);
    u32::from_be_bytes([0, picture.rgba[at], picture.rgba[at + 1], picture.rgba[at + 2]])
}

/// The colour of the last of these places that a pixel is in.
fn shows(picture: &RawFrame, places: &[(Place, u32)]) {
    assert_eq!((picture.width, picture.height, picture.scale), (800, 600, 1.0));
    for y in 0..600 {
        for x in 0..800 {
            let inside = |(left, top, width, height): Place| {
                let (left, top) = (i32::from(left), i32::from(top));
                (left..left + i32::from(width)).contains(&x) && (top..top + i32::from(height)).contains(&y)
            };
            let expected = places.iter().rev().find(|(place, _)| inside(*place)).map_or(0, |(_, colour)| *colour);
            assert_eq!(colour(picture, x, y), expected, "at {x},{y}");
        }
    }
}

const PICTURE: [(Place, u32); 3] =
    [((90, 80, 320, 230), BLUE), ((100, 100, 300, 200), GREY), ((300, 200, 300, 200), 0)];

fn click(x: i32, y: i32) -> Command {
    Command::Click { x, y, button: MouseButton::Left, count: 1 }
}

#[test]
fn the_picture_shows_what_can_be_seen_of_the_picked_app_and_nothing_else() {
    let Some(stage) = Stage::set() else { return };
    shows(&stage.picture().unwrap(), &PICTURE);

    // A menu of it with a shadow around, 20 wide and 10 high.
    let menu = stage.app.window(stage.app.root, GREEN, (500, 20, 140, 100));
    stage.app.tell(menu, "_GTK_FRAME_EXTENTS", AtomEnum::CARDINAL, &[20, 20, 10, 10]);
    let with_menu = [&PICTURE[..], &[((520, 30, 100, 80), GREEN)]].concat();
    shows(&stage.picture().unwrap(), &with_menu);

    // What Mini shows over the whole screen lets clicks through and hides nothing, and an
    // invisible helper of the window manager does not either.
    let mini = App::new(std::process::id());
    let overlay = mini.open(mini.root, (0, 0, 800, 600), WindowClass::INPUT_OUTPUT, &CreateWindowAux::new());
    mini.shape(overlay, SK::INPUT, &[]);
    stage.manager.open(stage.manager.root, (0, 0, 800, 600), WindowClass::INPUT_ONLY, &CreateWindowAux::new());
    shows(&stage.picture().unwrap(), &with_menu);

    // A notice of the other one lets clicks through as well, but it is not to be seen.
    let notice = stage.other.window(stage.other.root, PINK, (120, 120, 60, 40));
    stage.other.shape(notice, SK::INPUT, &[]);
    shows(&stage.picture().unwrap(), &[&with_menu[..], &[((120, 120, 60, 40), 0)]].concat());

    // Nothing of it can be seen.
    stage.other.window(stage.other.root, PINK, (0, 0, 800, 600));
    assert!(stage.picture().is_none());
}

/// Such a desktop has its notices in a window above all others that is in no list.
#[test]
fn a_notice_of_the_desktop_over_the_picked_app_is_not_in_the_picture() {
    let Some(stage) = Stage::set() else { return };
    let desktop = App::new(1);
    let painter = desktop.window(desktop.root, 0, (-10, -10, 1, 1));
    desktop.conn.set_selection_owner(painter, desktop.atom("_NET_WM_CM_S0"), x11rb::CURRENT_TIME).unwrap();
    desktop.conn.composite_query_version(0, 3).unwrap().reply().unwrap();
    let above = desktop.conn.composite_get_overlay_window(desktop.root).unwrap().reply().unwrap().overlay_win;
    let notice = [Rectangle { x: 150, y: 120, width: 60, height: 30 }];
    desktop.shape(above, SK::BOUNDING, &notice);
    desktop.shape(above, SK::INPUT, &notice);
    let looks = ChangeWindowAttributesAux::new().background_pixel(PINK);
    desktop.conn.change_window_attributes(above, &looks).unwrap();
    desktop.conn.clear_area(false, above, 0, 0, 0, 0).unwrap();
    desktop.conn.sync().unwrap();
    shows(&stage.picture().unwrap(), &[&PICTURE[..], &[((150, 120, 60, 30), 0)]].concat());
    // Nor does a click on it go out.
    assert_eq!(stage.run(click(170, 130)), Err(APP_OUT_OF_REACH.into()));
    assert_eq!(stage.heard(click(120, 130)), (vec!["button 1 at 120,130".to_string()], vec![]));
}

#[test]
fn the_list_has_only_the_windows_of_the_picked_app() {
    let Some(stage) = Stage::set() else { return };
    let tree = block_on(stage.target.query_semantic_tree()).unwrap();
    let windows: Vec<_> = tree.elements.iter().map(|el| (el.label.as_str(), el.bounds.x, el.bounds.y)).collect();
    assert_eq!((tree.target_app.as_deref(), windows), (Some("Notes"), vec![("Notes", 100, 100)]));
}

/// The window that a look was about. The apps of these tests show no buttons.
fn seen(there: Result<SemanticTree, automater_std::err::Error>) -> String {
    let why = there.expect_err("it has no buttons to show");
    let SilentApp(window) = why.downcast_ref().unwrap_or_else(|| panic!("{why}"));
    window.clone()
}

/// Right before a step the safety check asks what is there.
#[test]
fn a_look_tells_about_the_picked_app_and_nothing_that_lies_over_it() {
    let Some(stage) = Stage::set() else { return };
    // At the last place lies the other one.
    for places in [&[][..], &[(120, 130)], &[(350, 250)]] {
        assert_eq!(seen(block_on(stage.target.look(places))), "Notes", "{places:?}");
    }
}

/// "Nothing is there" would be the wrong answer, because nobody would be asked then.
#[test]
fn a_look_fails_without_a_screen() {
    // A program has one screen for all its tests, so this one runs as a program of its own.
    if std::env::var_os("WITHOUT_A_SCREEN").is_none() {
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        again.args(["--exact", "a_look_fails_without_a_screen"]).env("WITHOUT_A_SCREEN", "1").env_remove("DISPLAY");
        let told = again.output().unwrap();
        assert!(told.status.success(), "{}", String::from_utf8_lossy(&told.stdout));
        return;
    }
    let target = LocalDesktopTarget::new("local", NativePlatformDriver::new());
    assert!(block_on(target.look(&[])).is_err());
    assert!(block_on(target.query_semantic_tree()).unwrap().elements.is_empty(), "to guide works anyway");
}

/// What a step meets counts once the app is in front, as far as the step needs that.
#[test]
fn the_picked_app_is_reached_before_the_check_of_a_step() {
    let Some(stage) = Stage::set() else { return };
    let has_the_keyboard = || stage.app.conn.get_input_focus().unwrap().reply().unwrap().focus;
    let reach = |places: &[(i32, i32)]| {
        let there = block_on(stage.target.reach(places)).map_err(|why| why.to_string())?;
        Ok::<_, String>(seen(there.expect("an app is picked")))
    };
    for (places, in_front) in [
        (&[][..], stage.window),
        // Here lies the other one.
        (&[(350, 250)], stage.window),
        (&[(120, 130), (350, 250)], stage.window),
        (&[(120, 130)], stage.front),
    ] {
        stage.other.bring_forward(stage.front);
        assert_eq!(has_the_keyboard(), stage.front);
        assert_eq!(reach(places), Ok(vec!["Notes"; places.len().max(1)].join(" | ")), "{places:?}");
        assert_eq!(has_the_keyboard(), in_front, "{places:?}");
    }
    assert_eq!(reach(&[(700, 500)]), Err(APP_OUT_OF_REACH.into()));
    assert_eq!((stage.app.heard(), stage.other.heard()), (vec![], vec![]), "it only comes to the front");
}

/// Mini has the keyboard while somebody types an order in it, and after a click on Allow.
#[test]
fn without_a_picked_app_keys_go_to_the_one_behind_this_program() {
    let Some(stage) = Stage::set() else { return };
    let mini = App::new(std::process::id());
    let own = mini.window(mini.root, GREEN, (600, 20, 100, 60));
    let shows = |windows: &[u32]| stage.manager.tell(mini.root, "_NET_CLIENT_LIST_STACKING", AtomEnum::WINDOW, windows);
    let is = |window: u32, name: &str, kind: &str| {
        let kinds: Vec<_> = (!kind.is_empty()).then(|| mini.atom(kind)).into_iter().collect();
        stage.other.tell(window, name, AtomEnum::ATOM, &kinds);
    };
    let take_the_keyboard = |app: &App, window: u32| {
        app.bring_forward(window);
        stage.manager.tell(mini.root, "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, &[window]);
    };
    let has_the_keyboard = || mini.conn.get_input_focus().unwrap().reply().unwrap().focus;
    let target = LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(stage.seat.clone()));
    let reach = |places: &[(i32, i32)]| block_on(target.reach(places)).unwrap().map(seen);
    let press = || {
        let command = Command::Press { chord: "a".into() };
        let step = VerifiedCommand { command, mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        assert!(block_on(target.execute(step)).unwrap().ok);
        [&stage.app, &stage.other, &mini].map(|app| app.heard().len())
    };
    // A bar of the desktop and what is minimised or stays on top were not in use before.
    for (name, kind, app, window) in [
        ("_NET_WM_STATE", "", "Bank", stage.front),
        ("_NET_WM_STATE", "_NET_WM_STATE_HIDDEN", "Notes", stage.window),
        ("_NET_WM_STATE", "_NET_WM_STATE_ABOVE", "Notes", stage.window),
        ("_NET_WM_STATE", "", "Bank", stage.front),
        ("_NET_WM_WINDOW_TYPE", "_NET_WM_WINDOW_TYPE_DOCK", "Notes", stage.window),
        ("_NET_WM_WINDOW_TYPE", "_NET_WM_WINDOW_TYPE_NORMAL", "Bank", stage.front),
    ] {
        shows(&[stage.window, stage.front, own]);
        is(stage.front, name, kind);
        take_the_keyboard(&mini, own);
        assert_eq!(reach(&[(120, 130)]), None, "a click goes where it goes");
        assert_eq!(has_the_keyboard(), own);
        assert_eq!((reach(&[]).as_deref(), has_the_keyboard()), (Some(app), window), "{kind}");
        // Now it has the keyboard, and nothing else comes forward.
        assert_eq!((reach(&[]), has_the_keyboard()), (None, window), "{kind}");
        take_the_keyboard(&mini, own);
        assert_eq!(press(), [usize::from(app == "Notes"), usize::from(app == "Bank"), 0], "{kind}");
    }
    // What is on another desktop was in use there. The last number stands for all of them.
    let on = |app: &App, window: u32, desktop: u32| app.tell(window, "_NET_WM_DESKTOP", AtomEnum::CARDINAL, &[desktop]);
    stage.manager.tell(mini.root, "_NET_CURRENT_DESKTOP", AtomEnum::CARDINAL, &[1]);
    for (front, window, app) in [(1, 0, "Bank"), (0, 1, "Notes"), (u32::MAX, 1, "Bank")] {
        shows(&[stage.window, stage.front, own]);
        on(&stage.other, stage.front, front);
        on(&stage.app, stage.window, window);
        take_the_keyboard(&mini, own);
        assert_eq!(reach(&[]).as_deref(), Some(app), "{front} and {window}");
    }
    // One that stays on top is better than none.
    shows(&[stage.front, own]);
    is(stage.front, "_NET_WM_STATE", "_NET_WM_STATE_ABOVE");
    take_the_keyboard(&mini, own);
    assert_eq!(press(), [0, 1, 0]);
    // Nothing else is open.
    shows(&[own]);
    take_the_keyboard(&mini, own);
    assert_eq!((reach(&[]), press()), (None, [0, 0, 1]));
}

#[test]
fn what_drive_does_reaches_the_picked_app_whatever_is_in_front() {
    let Some(stage) = Stage::set() else { return };
    // A second window of it, and what Mini shows over the whole screen.
    stage.app.window(stage.app.root, GREEN, (500, 20, 140, 100));
    let mini = App::new(std::process::id());
    let overlay = mini.open(mini.root, (0, 0, 800, 600), WindowClass::INPUT_OUTPUT, &CreateWindowAux::new());
    mini.shape(overlay, SK::INPUT, &[]);
    for (step, expected) in [
        (click(120, 130), "button 1 at 120,130"),
        // Here lies the other one.
        (click(350, 250), "button 1 at 350,250"),
        (Command::Type { text: "a".into() }, "key"),
        (Command::Press { chord: "enter".into() }, "key"),
        // The pointer is beside the app: "scroll down" means the app all the same.
        (Command::Scroll { x: 700, y: 500, dx: 0, dy: 120 }, "button 5 at 250,200"),
        (Command::Scroll { x: 560, y: 60, dx: 0, dy: 120 }, "button 5 at 560,60"),
    ] {
        stage.other.bring_forward(stage.front);
        assert_eq!(stage.heard(step.clone()), (vec![expected.to_string()], vec![]), "{step:?}");
    }
}

#[test]
fn a_step_that_another_app_would_get_is_not_sent() {
    let Some(mut stage) = Stage::set() else { return };
    let nothing_sent = |stage: &Stage, step: Command| {
        assert_eq!(stage.run(step.clone()), Err(APP_OUT_OF_REACH.into()), "{step:?}");
        assert_eq!((stage.app.heard(), stage.other.heard()), (vec![], vec![]), "{step:?}");
    };
    for step in [
        click(700, 500),
        click(500, 390),
        Command::Drag { x1: 120, y1: 130, x2: 500, y2: 390 },
        Command::Move { x: 700, y: 500 },
    ] {
        nothing_sent(&stage, step);
    }
    // The program is gone. Another one can get its number and the number of its window.
    stage.picked.0.kill().unwrap();
    stage.picked.0.wait().unwrap();
    nothing_sent(&stage, click(120, 130));
    nothing_sent(&stage, Command::Type { text: "a".into() });
    assert_eq!(block_on(stage.target.query_semantic_tree()).unwrap().target_app, None);
}

/// Drive on the whole screen, with a window of the program that sends the steps over the app.
fn with_mini_over_the_app(stage: &Stage) -> (App, LocalDesktopTarget<NativePlatformDriver>) {
    let mini = App::new(std::process::id());
    mini.window(mini.root, GREEN, MINI);
    (mini, LocalDesktopTarget::new("local", NativePlatformDriver::for_other_apps(stage.seat.clone())))
}

const MINI: Place = (110, 110, 100, 60);

/// Mini took such a click before and said that it was done.
#[test]
fn on_the_whole_screen_no_step_ends_up_in_mini_itself() {
    let Some(stage) = Stage::set() else { return };
    let (mini, target) = with_mini_over_the_app(&stage);
    let run = |command: &Command| {
        let step = VerifiedCommand {
            command: command.clone(),
            mode: ExecutionMode::Drive,
            observation_id: None,
            ax_only: false,
        };
        let done = block_on(target.execute(step)).map(|done| done.ok).map_err(|refused| refused.to_string());
        (done, [&stage.app, &stage.other, &mini].map(|app| app.heard()))
    };
    let nobody = || [vec![], vec![], vec![]];
    for step in [
        click(120, 130),
        Command::Move { x: 120, y: 130 },
        Command::Drag { x1: 120, y1: 130, x2: 250, y2: 180 },
        Command::Drag { x1: 250, y1: 180, x2: 120, y2: 130 },
    ] {
        assert_eq!(run(&step), (Err(MINI_IN_THE_WAY.into()), nobody()), "{step:?}");
    }
    // Beside it each app gets what goes to it, whichever is in front.
    assert_eq!(run(&click(250, 180)), (Ok(true), [vec!["button 1 at 250,180".into()], vec![], vec![]]));
    assert_eq!(run(&click(350, 250)), (Ok(true), [vec![], vec!["button 1 at 350,250".into()], vec![]]));
    // "Scroll down" comes with the place of the pointer. That is on Mini when somebody typed the
    // order there, and means the app that they use.
    let put_pointer = |x, y| {
        stage.manager.conn.warp_pointer(x11rb::NONE, stage.manager.root, 0, 0, 0, 0, x, y).unwrap();
        stage.manager.conn.sync().unwrap();
        target.pointer_position().unwrap().expect("a place")
    };
    let scroll = |(x, y): (i32, i32), dy| run(&Command::Scroll { x, y, dx: 0, dy });
    let first = put_pointer(120, 130);
    assert_eq!(scroll(first, 120), (Ok(true), [vec![], vec!["button 5 at 450,300".into()], vec![]]));
    stage.manager.tell(stage.manager.root, "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, &[stage.window]);
    let second = put_pointer(130, 140);
    assert_eq!(scroll(second, 120), (Ok(true), [vec!["button 5 at 250,200".into()], vec![], vec![]]));
    // An undo names the old place, and means the app that was scrolled then.
    assert_eq!(scroll(second, -120), (Ok(true), [vec!["button 4 at 250,200".into()], vec![], vec![]]));
    assert_eq!(scroll(first, -120), (Ok(true), [vec![], vec!["button 4 at 450,300".into()], vec![]]));
    assert_eq!(target.pointer_position().unwrap(), Some((450, 300)), "the pointer is at that app");
    assert_eq!(scroll(first, -120), (Ok(true), [vec![], vec!["button 4 at 450,300".into()], vec![]]));
    // Once Mini is gone from there it is a place like any other.
    let on_top = *mini.conn.query_tree(mini.root).unwrap().reply().unwrap().children.last().unwrap();
    mini.conn.unmap_window(on_top).unwrap().check().unwrap();
    assert_eq!(put_pointer(120, 130), first);
    assert_eq!(scroll(first, 120), (Ok(true), [vec!["button 5 at 120,130".into()], vec![], vec![]]));
}

/// Lite has the same way past its own windows. It also opens websites in a window of its own, and
/// that one is an app like any other.
#[test]
fn a_program_tells_its_own_name_and_can_have_a_window_that_counts_as_an_app() {
    let Some(stage) = Stage::set() else { return };
    let (lite, _) = with_mini_over_the_app(&stage);
    let target = LocalDesktopTarget::new("local", NativePlatformDriver::for_other_apps(stage.seat.clone()).called("Lite"));
    let window = *lite.conn.query_tree(lite.root).unwrap().reply().unwrap().children.last().unwrap();
    let press = || {
        let step =
            VerifiedCommand { command: click(120, 130), mode: ExecutionMode::Drive, observation_id: None, ax_only: false };
        let done = block_on(target.execute(step)).map(|done| done.ok).map_err(|refused| refused.to_string());
        (done, [&stage.app, &lite].map(|app| app.heard().len()))
    };
    let in_the_way = "Lite is in the way. Move it, then try again.".to_string();
    assert_eq!(press(), (Err(in_the_way.clone()), [0, 0]));
    assert_eq!(block_on(target.reach(&[(120, 130)])).map(|_| ()).map_err(|why| why.to_string()), Err(in_the_way.clone()));
    automater_os_control::count_as_app(window.into(), true);
    assert_eq!(press(), (Ok(true), [0, 1]));
    automater_os_control::count_as_app(window.into(), false);
    assert_eq!(press(), (Err(in_the_way), [0, 0]));
}

/// The safety check asks this right before a step.
#[test]
fn on_the_whole_screen_a_look_never_tells_about_mini_itself() {
    let Some(stage) = Stage::set() else { return };
    let (mini, target) = with_mini_over_the_app(&stage);
    let reach = |place: (i32, i32)| {
        let there = block_on(target.reach(&[place])).map_err(|why| why.to_string())?;
        Ok::<_, String>(seen(there.expect("a look")))
    };
    assert_eq!(reach((250, 180)), Ok("Notes".into()));
    assert_eq!(reach((350, 250)), Ok("Bank".into()));
    assert_eq!(reach((120, 130)), Err(MINI_IN_THE_WAY.into()));
    assert_eq!([&stage.app, &stage.other, &mini].map(|app| app.heard().len()), [0; 3], "a look presses nothing");
}
