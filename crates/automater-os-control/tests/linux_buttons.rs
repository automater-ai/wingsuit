// SPDX-License-Identifier: Apache-2.0
//! What Control knows about the buttons and fields of an app on X11, and what it asks before it
//! presses them. The app is made up: the test answers for it the way the accessibility service
//! does. The tests run on a hidden screen of their own (Xvfb), never on the person's. Without
//! Xvfb and xdotool they are skipped.
#![cfg(target_os = "linux")]

use automater_os_control::{
    accessibility_on, blackout_rgba_rects, process_identity, turn_on_accessibility, LocalDesktopTarget, NativePlatformDriver,
    PlatformDriver, RawFrame, PICTURE_HELD,
};
use automater_std::{
    dbus::{encode_error_reply, encode_method_reply, read_message, Message, Value},
    err::Result,
    runtime::block_on,
};
use automater_wingsuit_core::{
    safety::{SilentApp, DEFAULT_BUTTON},
    BoxFuture, CaptureScope, Command, ExecutionMode, InstantContext, LocalHeuristicDecider, MouseButton, PlanRequest,
    PlannerBackend, Rect, SemanticElement, SemanticTree, WingsuitEngine, WingsuitSeatArbiter,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant, SystemTime},
};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass},
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const DIALOG: u32 = 16;
const FRAME: u32 = 23;
const LABEL: u32 = 29;
const LIST: u32 = 31;
const LIST_ITEM: u32 = 32;
const MENU: u32 = 33;
const MENU_BAR: u32 = 34;
const MENU_ITEM: u32 = 35;
const PANEL: u32 = 39;
const PASSWORD: u32 = 40;
const PAGE_TAB: u32 = 37;
const POPUP_MENU: u32 = 41;
const BUTTON: u32 = 43;
const ROOT_PANE: u32 = 46;
const SCROLL_PANE: u32 = 49;
const TEXT: u32 = 61;
const TOGGLE_BUTTON: u32 = 62;
const ENTRY: u32 = 79;
const LINK: u32 = 88;
const MENU_BUTTON: u32 = 129;
const PAGE: u32 = 95;

const FOCUSED: u64 = 1 << 12;
const HERE: u64 = 1 << 24 | 1 << 25;
const EDITABLE: u64 = 1 << 7;
const MULTI_LINE: u64 = 1 << 17;
const LOADING: u64 = 1 << 3;
const IS_DEFAULT: u64 = 1 << 39;

/// What a window of the app is in.
const APP: usize = usize::MAX;
/// It says that it is in the app, but the app does not tell it.
const NOWHERE: usize = usize::MAX - 1;
/// Qt numbers its elements, and begins with this.
const FIRST_OF_QT: usize = 1 << 31;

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

/// What one element of the app says, and which one it is in. The first one is its window.
struct Said {
    outer: usize,
    role: u32,
    name: &'static str,
    states: u64,
    frame: [i32; 4],
    /// Where a click finds it, if that is somewhere else.
    really: Option<[i32; 4]>,
}

struct Told {
    pid: u32,
    kit: &'static str,
    elements: Vec<Said>,
    /// It takes every question and answers none.
    hangs: bool,
    /// It never answers this one.
    mute: Option<&'static str>,
    /// Once it has been asked this one, it hangs.
    breaks_on: Option<&'static str>,
    /// Nobody can ask from now on who has not asked before.
    is_closed: bool,
    /// The service that knows the apps does not answer.
    is_lost: bool,
    /// How long it looks for the one that has the keyboard. Many apps cannot be asked for it.
    finds: Option<Duration>,
    /// What it was asked for the elements in.
    asked: Vec<usize>,
    /// So many times a password field moves on after somebody asked where it is.
    moves: usize,
    /// What the window shows in the fields. With a password that is no word that anybody typed.
    drawn: &'static str,
    /// It cannot find what another program shows in its window.
    forgets: bool,
    /// From this element on, everything is in a page of WebKit: another program, whose view begins
    /// this far down in the window.
    page_from: Option<(usize, i32)>,
    /// What happens once somebody has asked for all of its password fields.
    then: Option<Box<dyn FnOnce() + Send>>,
    /// The switch of the desktop. `None`: this one has none.
    is_on: Option<bool>,
}

type Shared = Arc<Mutex<Told>>;

fn path_of(id: usize, told: &Told) -> String {
    if told.kit == "Qt" { format!("/org/a11y/atspi/accessible/{}", FIRST_OF_QT + id) } else { format!("/el/{id}") }
}

fn element_of(message: &Message) -> Option<usize> {
    let path = message.path.as_deref()?;
    let of_qt = |number: &str| number.parse::<usize>().ok()?.checked_sub(FIRST_OF_QT);
    path.strip_prefix("/org/a11y/atspi/accessible/").map_or_else(|| path.strip_prefix("/el/")?.parse().ok(), of_qt)
}

/// Answers for the session bus, for the accessibility bus and for the app.
fn answer(message: &Message, told: &Told, address: &str) -> Option<Value> {
    const NAME: &str = ":1.7";
    const ROOT: &str = "/org/a11y/atspi/accessible/root";
    let text = |text: &str| Value::String(text.into());
    const PAGES: &str = ":1.8";
    let who = |path: String| {
        let number = path.strip_prefix("/el/").and_then(|id| id.parse().ok());
        let is_of_page = told.page_from.zip(number).is_some_and(|((first, _), id): (_, usize)| id >= first);
        Value::Struct(vec![text(if is_of_page { PAGES } else { NAME }), Value::ObjectPath(path)])
    };
    let all = |items: Vec<Value>| Value::Array("(so)".into(), items);
    let id = element_of(message);
    let element = id.and_then(|id| told.elements.get(id));
    let holds = |said: &Said, x: i32, y: i32| {
        let [left, top, width, height] = said.really.unwrap_or(said.frame);
        (left..left + width).contains(&x) && (top..top + height).contains(&y)
    };
    let inside = |outer| (0..told.elements.len()).filter(move |id| told.elements[*id].outer == outer);
    let is_in = |id: usize, outer: usize| {
        std::iter::successors(Some(id), |id| told.elements.get(*id).map(|said| said.outer)).any(|id| id == outer)
    };
    let mut args = message.body.iter();
    Some(match message.member.as_deref()? {
        "Hello" => text(":1.42"),
        "GetAddress" => text(address),
        "GetConnectionUnixProcessID" => Value::Uint32(told.pid),
        "GetChildren" if !matches!(message.destination.as_deref(), Some(NAME | PAGES)) => all(vec![who(ROOT.into())]),
        "GetChildren" => all(inside(id.unwrap_or(APP)).map(|id| who(path_of(id, told))).collect()),
        "GetRole" => Value::Uint32(element?.role),
        "GetState" => {
            // The app itself is nowhere on the screen.
            let states = element.map_or(0, |said| said.states);
            Value::Array("u".into(), vec![Value::Uint32(states as u32), Value::Uint32((states >> 32) as u32)])
        }
        "GetStringAtOffset" => {
            let Some(Value::Int32(at)) = args.next() else { return None };
            text(&told.drawn.chars().skip(*at as usize).take(1).collect::<String>())
        }
        "GetExtents" => {
            let [left, mut top, width, height] = element?.frame;
            // It tells the place in the window only if it is asked for the one on the screen.
            if let Some((_, down)) = told.page_from.filter(|(first, _)| id >= Some(*first) && args.next() == Some(&Value::Uint32(1))) {
                top -= down;
            }
            Value::Struct([left, top, width, height].map(Value::Int32).to_vec())
        }
        "GetAccessibleAtPoint" => {
            let (Some(Value::Int32(x)), Some(Value::Int32(y))) = (args.next(), args.next()) else { return None };
            // GTK 4 subtracts the place of the one that is asked.
            let [left, top, ..] = element.filter(|_| told.kit == "GTK").map_or([0; 4], |said| said.frame);
            let mut of_it = (0..told.elements.len()).rev().filter(|at| is_in(*at, id.unwrap_or(APP)));
            let there = of_it.find(|at| holds(&told.elements[*at], x - left, y - top));
            who(there.map_or("/org/a11y/atspi/null".into(), |id| path_of(id, told)))
        }
        "GetMatches" => {
            told.finds?;
            // One bit for each role that is looked for. With none it is about the keyboard.
            let Some(Value::Struct(rule)) = message.body.first() else { return None };
            let Value::Array(_, roles) = &rule[4] else { return None };
            let roles: Vec<u32> = roles.iter().map(|bits| if let Value::Int32(bits) = bits { *bits as u32 } else { 0 }).collect();
            let is_meant = |said: &Said| match roles.iter().all(|bits| *bits == 0) {
                true => said.states & FOCUSED != 0,
                false => roles[said.role as usize / 32] & 1 << (said.role % 32) != 0,
            };
            let meant = (0..told.elements.len()).filter(|at| is_in(*at, id.unwrap_or(APP)) && is_meant(&told.elements[*at]));
            all(meant.filter(|_| !told.forgets).map(|id| who(path_of(id, told))).collect())
        }
        "Get" => Value::Variant(Box::new(match args.nth(1)? {
            Value::String(name) => match &name[..] {
                "IsEnabled" => Value::Bool(told.is_on?),
                "Name" => text(element?.name),
                "ToolkitName" => text(told.kit),
                "Description" => text(""),
                // Qt 5 says that its lists of suggestions are in nothing.
                "Parent" if element?.outer == NOWHERE && element?.role == LIST => who("/org/a11y/atspi/null".into()),
                "Parent" if element?.outer >= NOWHERE => who(ROOT.into()),
                "Parent" => who(path_of(element?.outer, told)),
                "ChildCount" if element?.name == "Uncounted" => Value::Int32(-1),
                "ChildCount" => Value::Int32(inside(id?).count() as i32),
                _ => return None,
            },
            _ => return None,
        })),
        "Set" if told.is_on.is_some() => text(""),
        _ => return None,
    })
}

/// What a question is about: its name, or that of the property that it is for.
fn about(message: &Message) -> Option<&str> {
    match (message.member.as_deref()?, message.body.get(1)) {
        ("Get", Some(Value::String(name))) => Some(name),
        (member, _) => Some(member),
    }
}

fn serve(mut stream: UnixStream, told: Shared, address: String) -> std::io::Result<()> {
    if told.lock().unwrap().is_closed {
        return Ok(());
    }
    let mut line = Vec::new();
    // The way in: who asks, and that it begins.
    while !line.ends_with(b"BEGIN\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        line.push(byte[0]);
        if line.ends_with(b"\r\n") && line.windows(4).any(|part| part == b"AUTH") {
            stream.write_all(b"OK 1234\r\n")?;
            line.clear();
        }
    }
    // An app does one thing after the other. The bus itself is always there.
    static BUSY: Mutex<()> = Mutex::new(());
    while let Ok(message) = read_message(&mut stream) {
        let of_the_app = element_of(&message).is_some();
        let _busy = of_the_app.then(|| BUSY.lock().unwrap_or_else(PoisonError::into_inner));
        if message.member.as_deref() == Some("GetMatches") {
            let finds = told.lock().unwrap().finds;
            std::thread::sleep(finds.unwrap_or_default());
        }
        let mut told = told.lock().unwrap();
        if let (Some("GetChildren"), Some(id)) = (message.member.as_deref(), element_of(&message)) {
            told.asked.push(id);
        }
        if let (Some("Set"), [_, Value::String(name), Value::Variant(to)]) = (message.member.as_deref(), &message.body[..]) {
            assert_eq!((&name[..], message.path.as_deref()), ("IsEnabled", Some("/org/a11y/bus")));
            told.is_on = told.is_on.map(|_| **to == Value::Bool(true));
        }
        let of_the_service = message.destination.as_deref() == Some("org.a11y.atspi.Registry");
        told.hangs |= told.breaks_on.is_some() && told.breaks_on == about(&message);
        let is_mute = told.hangs || told.mute.is_some() && told.mute == about(&message);
        if is_mute && of_the_app || told.is_lost && of_the_service {
            continue;
        }
        stream.write_all(&match answer(&message, &told, &address) {
            Some(value) => encode_method_reply(1, None, message.serial, &[value]),
            None => encode_error_reply(1, None, message.serial, "org.freedesktop.DBus.Error.Failed", "no"),
        })?;
        if message.member.as_deref() == Some("GetMatches") {
            told.then.take().into_iter().for_each(|then| then());
        }
        let where_is = element_of(&message).filter(|_| message.member.as_deref() == Some("GetExtents"));
        if let Some(id) = where_is.filter(|id| told.moves > 0 && told.elements[*id].role == PASSWORD) {
            told.elements[id].frame[1] += 7;
            told.moves -= 1;
        }
    }
    Ok(())
}

/// Two programs on a screen of their own: "Account" with the buttons at 100,100, which has the
/// keyboard, and "Notes" beside it, which tells nothing.
struct Stage {
    conn: RustConnection,
    root: u32,
    window: u32,
    other: u32,
    told: Shared,
    seat: Arc<WingsuitSeatArbiter>,
    target: Arc<LocalDesktopTarget<NativePlatformDriver>>,
    programs: Vec<Running>,
    /// The bus, and where the seat notes who has control.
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

        let dir = std::env::temp_dir().join(format!("linux-buttons-{number}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("bus");
        let address = format!("unix:path={}", socket.display());
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
        let programs = [start("sleep", &["600"]).unwrap(), start("sleep", &["600"]).unwrap()];
        let frame = [100, 100, 300, 200];
        let elements = vec![Said { outer: APP, role: FRAME, name: "Account", states: HERE | 1 << 1, frame, really: None }];
        let pid = programs[0].0.id();
        let told = Told {
            pid,
            kit: "",
            elements,
            hangs: false,
            mute: None,
            breaks_on: None,
            is_closed: false,
            is_lost: false,
            finds: Some(Duration::ZERO),
            asked: vec![],
            moves: 0,
            drawn: "",
            forgets: false,
            page_from: None,
            then: None,
            is_on: Some(false),
        };
        let told = Arc::new(Mutex::new(told));
        let (listener, shared) = (UnixListener::bind(&socket).unwrap(), told.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (told, address) = (shared.clone(), address.clone());
                std::thread::spawn(move || serve(stream, told, address));
            }
        });

        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        let seat = Arc::new(WingsuitSeatArbiter::new(&dir, "mini", "Mini", 1, std::process::id()));
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
        assert!(seat.try_claim(now, true).unwrap());
        let target = Arc::new(LocalDesktopTarget::new("local", NativePlatformDriver::for_seat(seat.clone())));
        let mut stage = Self { conn, root, window: 0, other: 0, told, seat, target, programs: vec![], dir, _alone: alone };
        stage.window = stage.open("Account", programs[0].0.id(), [100, 100, 300, 200]);
        stage.other = stage.open("Notes", programs[1].0.id(), [500, 100, 200, 200]);
        stage.programs = programs.into_iter().chain([server]).collect();
        stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.other, stage.window]);
        stage.bring_forward(stage.window);
        Some(stage)
    }

    fn list(&self, name: &str, kind: AtomEnum, window: u32, numbers: &[u32]) {
        let name = self.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
        self.conn.change_property32(PropMode::REPLACE, window, name, kind, numbers).unwrap();
        self.conn.sync().unwrap();
    }

    fn open(&self, title: &str, pid: u32, [x, y, width, height]: [i16; 4]) -> u32 {
        let window = self.conn.generate_id().unwrap();
        let looks = CreateWindowAux::new().event_mask(EventMask::BUTTON_PRESS | EventMask::KEY_PRESS);
        let (width, height) = (width as u16, height as u16);
        self.conn.create_window(0, window, self.root, x, y, width, height, 0, WindowClass::INPUT_OUTPUT, 0, &looks).unwrap();
        let (name, text) = (AtomEnum::WM_NAME, AtomEnum::STRING);
        self.conn.change_property8(PropMode::REPLACE, window, name, text, title.as_bytes()).unwrap();
        self.list("_NET_WM_PID", AtomEnum::CARDINAL, window, &[pid]);
        self.conn.map_window(window).unwrap();
        self.conn.sync().unwrap();
        window
    }

    fn bring_forward(&self, window: u32) {
        use x11rb::protocol::xproto::{ConfigureWindowAux, InputFocus, StackMode};
        self.conn.configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).unwrap();
        self.conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).unwrap();
        self.list("_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, self.root, &[window]);
    }

    fn put(&self, role: u32, name: &'static str, frame: [i32; 4]) -> usize {
        self.put_in(0, role, name, frame)
    }

    fn put_in(&self, outer: usize, role: u32, name: &'static str, frame: [i32; 4]) -> usize {
        let mut told = self.told.lock().unwrap();
        told.elements.push(Said { outer, role, name, states: HERE, frame, really: None });
        told.elements.len() - 1
    }

    /// GTK 4 knows no places on the screen, only in its window.
    fn is_of_gtk_4(&self) {
        let mut told = self.told.lock().unwrap();
        (told.kit, told.elements[0].frame) = ("GTK", [0, 0, 300, 200]);
    }

    /// More buttons than the list has room for.
    fn put_a_crowd(&self) {
        for _ in 0..80 {
            self.put(BUTTON, "Row", SAVE);
        }
    }

    /// A menu, or something else that no window manager knows.
    fn pop_up(&self, place: [i16; 4]) -> u32 {
        let popup = self.open("menu", self.programs[0].0.id(), place);
        self.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, self.root, &[self.other, self.window]);
        popup
    }

    /// What a small window is for, as most apps say.
    fn is(&self, window: u32, kind: &str) {
        let name = format!("_NET_WM_WINDOW_TYPE_{kind}");
        let kind = self.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
        self.list("_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, window, &[kind]);
    }

    /// Whether the app says what is there. If not, Control asks before the step.
    fn tells(&self, places: &[(i32, i32)]) -> bool {
        block_on(NativePlatformDriver::for_seat(self.seat.clone()).look(places)).is_ok()
    }

    /// The window of the app that shows nothing there. `None`: it tells, or not in time.
    fn hidden(&self, places: &[(i32, i32)]) -> Option<String> {
        self.conn.sync().unwrap();
        hidden(block_on(NativePlatformDriver::for_seat(self.seat.clone()).look(places)))
    }

    /// What it knows of the place where the click goes, or without one of the keyboard.
    fn first(&self, place: Option<(i32, i32)>) -> (String, bool) {
        let seen = self.look(place.as_slice());
        let first = seen.first().expect("nothing at all");
        (format!("{} {}", first.role, first.label), first.sensitive)
    }

    fn focus(&self, id: usize) {
        self.told.lock().unwrap().elements[id].states |= FOCUSED;
    }

    fn read(&self) -> Vec<SemanticElement> {
        block_on(NativePlatformDriver::for_seat(self.seat.clone()).read_a11y_tree()).unwrap().elements
    }

    fn is_black(&self) -> bool {
        block_on(NativePlatformDriver::for_seat(self.seat.clone()).read_a11y_tree()).unwrap().app_is_black
    }

    fn look(&self, places: &[(i32, i32)]) -> Vec<SemanticElement> {
        block_on(NativePlatformDriver::for_seat(self.seat.clone()).look(places)).unwrap().elements
    }

    /// Runs an order in Drive. What it asks for, and what the windows were told meanwhile.
    fn give(&self, order: &str, lines: &[&str]) -> (Option<Command>, Vec<&'static str>) {
        let report = block_on(WingsuitEngine::default().run_utterance(
            order,
            ExecutionMode::Drive,
            &CaptureScope::WholeDisplay { display_index: 0 },
            &InstantContext::default(),
            self.target.clone(),
            &Lines(lines.iter().map(|line| line.to_string()).collect()),
            &LocalHeuristicDecider,
            None,
        ));
        std::thread::sleep(Duration::from_millis(50));
        self.conn.sync().unwrap();
        let mut heard = Vec::new();
        while let Some(event) = self.conn.poll_for_event().unwrap() {
            match event {
                Event::ButtonPress(_) => heard.push("click"),
                Event::KeyPress(_) => heard.push("key"),
                _ => {}
            }
        }
        (report.unwrap().awaiting_confirmation, heard)
    }
}

fn hidden(there: Result<SemanticTree>) -> Option<String> {
    there.err()?.downcast_ref().map(|SilentApp(window)| window.clone())
}

/// A model that always answers the same lines.
struct Lines(Vec<String>);

impl PlannerBackend for Lines {
    fn label(&self) -> String {
        "test".into()
    }

    fn plan_lines<'a>(&'a self, _request: &'a PlanRequest) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

fn names(elements: &[SemanticElement]) -> Vec<&str> {
    elements.iter().map(|el| &el.label[..]).collect()
}

const DELETE: [i32; 4] = [120, 120, 200, 30];
const SAVE: [i32; 4] = [120, 160, 200, 30];
const SECRET: [i32; 4] = [120, 200, 200, 30];

fn click([left, top, width, height]: [i32; 4]) -> Command {
    Command::Click { x: left + width / 2, y: top + height / 2, button: MouseButton::Left, count: 1 }
}

#[test]
fn the_list_has_the_buttons_of_the_app_in_front_and_then_the_windows() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Delete account", DELETE);
    let field = stage.put(PASSWORD, "hunter2", SECRET);
    stage.focus(field);
    let list = stage.read();
    assert_eq!(names(&list), ["Delete account", "Password field", "Notes", "Account"]);
    assert_eq!(list[0].bounds, Rect { x: 120, y: 120, width: 200, height: 30 });
    assert_eq!((list[0].focused, list[1].focused, list[1].sensitive), (false, true, true));
    assert_eq!(list.iter().map(|el| el.ref_id).collect::<Vec<_>>(), [1, 2, 3, 4]);
    // The other one tells nothing about itself. Then there are its windows, as ever.
    stage.bring_forward(stage.other);
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
}

#[test]
fn control_asks_before_it_presses_a_risky_button_in_every_way() {
    let Some(stage) = Stage::set() else { return };
    let delete = stage.put(BUTTON, "Delete account", DELETE);
    stage.put(BUTTON, "Save", SAVE);
    let at = |[left, top, ..]: [i32; 4]| format!("click {} {}", left + 100, top + 15);
    assert_eq!(stage.give("tidy up", &[&at(DELETE), "done"]), (Some(click(DELETE)), vec![]));
    let (asked, heard) = stage.give("tidy up", &["press #1", "done"]);
    assert!(asked.is_some() && heard.is_empty(), "by its number: {asked:?} {heard:?}");
    let (asked, heard) = stage.give("press Delete account", &[]);
    assert!(asked.is_some() && heard.is_empty(), "by its name: {asked:?} {heard:?}");
    stage.focus(delete);
    let enter = Command::Press { chord: "enter".into() };
    assert_eq!(stage.give("tidy up", &["press enter", "done"]), (Some(enter), vec![]));
    // An ordinary one goes out without a question.
    assert_eq!(stage.give("tidy up", &[&at(SAVE), "done"]), (None, vec!["click"]));
    assert_eq!(stage.give("press Save", &[]), (None, vec!["click"]));
}

#[test]
fn nothing_is_typed_into_a_password_field() {
    let Some(stage) = Stage::set() else { return };
    let (name, secret) = (stage.put(ENTRY, "Your name", SAVE), stage.put(PASSWORD, "", SECRET));
    stage.focus(secret);
    assert_eq!(stage.give("tidy up", &[r#"type "ab""#, "done"]), (None, vec![]));
    stage.told.lock().unwrap().elements[secret].states = HERE;
    stage.focus(name);
    assert_eq!(stage.give("tidy up", &[r#"type "ab""#, "done"]), (None, vec!["key", "key"]));
}

#[test]
fn a_look_knows_what_the_list_has_no_room_for() {
    let Some(stage) = Stage::set() else { return };
    for _ in 0..80 {
        stage.put(BUTTON, "Row", [110, 110, 280, 100]);
    }
    let group = stage.put(PANEL, "", [110, 110, 280, 100]);
    let delete = stage.put_in(group, BUTTON, "Delete account", DELETE);
    stage.focus(delete);
    // A model is told 55, and the windows are among them: it may have to go to another one.
    let list = stage.read();
    let told = names(&list);
    assert_eq!((told.len(), &told[53..], told.contains(&"Delete account")), (55, &["Notes", "Account"][..], false));
    for places in [&[(220, 135)][..], &[]] {
        let seen = stage.look(places);
        assert_eq!((&seen[0].label[..], seen[0].focused), ("Delete account", true), "{places:?}");
    }
    // Nothing else is where the click goes.
    let there = stage.look(&[(220, 135)]).into_iter().filter(|el| el.role != "window" && el.bounds.contains(220, 135));
    assert_eq!(there.count(), 1);
}

/// Chromium on a scaled screen tells its own buttons in larger steps, but a page in pixels.
#[test]
fn a_page_may_count_in_smaller_steps_than_its_window() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().elements[0].frame = [50, 50, 150, 100];
    let panel = stage.put(PANEL, "", [55, 55, 140, 90]);
    let page = stage.put_in(panel, PAGE, "", [110, 110, 280, 180]);
    for _ in 0..80 {
        stage.put_in(page, BUTTON, "Row", SAVE);
    }
    let group = stage.put_in(page, PANEL, "", [110, 110, 280, 180]);
    let delete = stage.put_in(group, BUTTON, "Delete account", DELETE);
    stage.focus(delete);
    let place = |[x, y, width, height]: [i32; 4]| Rect { x, y, width: width as u32, height: height as u32 };
    assert_eq!((&stage.read()[0].label[..], stage.read()[0].bounds), ("Row", place(SAVE)));
    for places in [&[(220, 135)][..], &[]] {
        let seen = stage.look(places);
        assert_eq!((&seen[0].label[..], seen[0].bounds), ("Delete account", place(DELETE)), "{places:?}");
    }
}

#[test]
fn what_has_the_keyboard_is_found_in_every_app() {
    let Some(stage) = Stage::set() else { return };
    let table = stage.put(LIST, "", [110, 110, 280, 100]);
    for _ in 0..1_000 {
        stage.put_in(table, BUTTON, "Row", SAVE);
    }
    let group = (0..5).fold(0, |outer, _| stage.put_in(outer, PANEL, "", [110, 110, 280, 100]));
    stage.put_a_crowd();
    let secret = stage.put_in(group, PASSWORD, "", SECRET);
    stage.focus(secret);
    // In Qt the open tab says so as well.
    let tab = stage.put(PAGE_TAB, "Profile", DELETE);
    stage.focus(tab);
    // Chromium takes a while on a long page, and sometimes too long. Others have to be searched,
    // but not each long table.
    for finds in [Some(Duration::from_millis(300)), Some(Duration::from_millis(700)), None] {
        stage.told.lock().unwrap().finds = finds;
        let seen = stage.look(&[]);
        let focused: Vec<_> = seen.iter().filter(|el| el.focused).map(|el| &el.label[..]).collect();
        assert!(focused.contains(&"Password field"), "{finds:?}: {focused:?}");
    }
    assert!(!stage.told.lock().unwrap().asked.contains(&table));
}

#[test]
fn an_app_that_the_person_picked_tells_its_buttons_whatever_is_in_front() {
    let Some(stage) = Stage::set() else { return };
    let delete = stage.put(BUTTON, "Delete account", DELETE);
    stage.focus(delete);
    let process = process_identity(stage.programs[0].0.id()).unwrap();
    let driver = NativePlatformDriver::for_app(stage.seat.clone(), stage.window.into(), process);
    // The keys go to the other one until a step brings this one forward, also when the list ends
    // before it gets there.
    for (front, focused) in [(stage.other, false), (stage.window, true)] {
        stage.bring_forward(front);
        let list = block_on(driver.read_a11y_tree()).unwrap().elements;
        assert_eq!((names(&list), list[0].focused), (vec!["Delete account", "Account"], focused));
        let seen = block_on(driver.look(&[(220, 135)])).unwrap().elements;
        assert_eq!((names(&seen), seen[0].focused), (vec!["Delete account", "Account"], focused));
    }
    stage.put_a_crowd();
    let group = stage.put(PANEL, "", [110, 110, 280, 180]);
    let secret = stage.put_in(group, PASSWORD, "", SECRET);
    stage.told.lock().unwrap().elements[delete].states = HERE;
    stage.focus(secret);
    for (front, focused) in [(stage.other, false), (stage.window, true)] {
        stage.bring_forward(front);
        for places in [&[(220, 215)][..], &[]] {
            let seen = block_on(driver.look(places)).unwrap().elements;
            assert_eq!(seen.iter().any(|el| el.focused), focused, "{places:?}");
        }
    }
}

#[test]
fn what_another_window_covers_is_not_what_a_click_meets() {
    let Some(stage) = Stage::set() else { return };
    let delete = stage.put(BUTTON, "Delete account", DELETE);
    stage.focus(delete);
    let over = stage.open("Notes", stage.programs[1].0.id(), [100, 100, 300, 200]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.window, over]);
    assert!(names(&stage.read()).contains(&"Delete account"));
    assert_eq!(stage.hidden(&[(220, 135)]).as_deref(), Some("Notes"));
    // The other way round, the button is in a window that is not in front.
    stage.bring_forward(over);
    stage.bring_forward(stage.window);
    stage.list("_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, stage.root, &[over]);
    let seen = stage.look(&[(220, 135)]);
    assert_eq!((&seen[0].label[..], seen[0].focused), ("Delete account", false));
}

#[test]
fn an_app_that_hangs_does_not_hold_up_the_order() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    stage.told.lock().unwrap().hangs = true;
    let started = Instant::now();
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
    // Nobody knows what a click or a key would press there. That is not the same as nothing.
    assert!(!stage.tells(&[(220, 175)]) && !stage.tells(&[]));
    assert!(started.elapsed() < Duration::from_millis(2_000), "{:?}", started.elapsed());
    // Beside it is an app that tells nothing at all, and it does not wait for this one.
    assert_eq!(stage.hidden(&[(600, 200)]).as_deref(), Some("Notes"));
    assert_eq!(stage.hidden(&[(220, 175)]), None, "this one only takes too long");
    // Once it answers again, it is asked again.
    stage.told.lock().unwrap().hangs = false;
    assert_eq!(names(&stage.read()), ["Save", "Notes", "Account"]);
    assert!(stage.tells(&[(220, 175)]) && stage.tells(&[]));
    stage.told.lock().unwrap().is_lost = true;
    assert!(!stage.tells(&[(220, 175)]) && !stage.tells(&[]));
}

/// It has told what is in its window, and then says nothing to the question that counts.
#[test]
fn an_app_that_falls_silent_halfway_is_not_one_without_buttons() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let set = |change: fn(&mut Told)| change(&mut stage.told.lock().unwrap());
    set(|told| told.breaks_on = Some("GetAccessibleAtPoint"));
    assert!(!stage.tells(&[(220, 135)]));
    set(|told| (told.hangs, told.breaks_on) = (false, Some("GetMatches")));
    assert!(!stage.tells(&[]));
    // It cannot find the one with the keyboard, but it answers when it is searched.
    set(|told| (told.hangs, told.breaks_on, told.mute) = (false, None, Some("GetMatches")));
    assert!(stage.tells(&[]));
    // Nobody gets through any more to ask for the place.
    stage.put(BUTTON, "", SECRET);
    set(|told| (told.mute, told.is_closed) = (Some("GetRelationSet"), false));
    assert!(stage.tells(&[(220, 175)]));
    std::thread::scope(|scope| {
        // The first two ways are open by then: to the session bus and to the app.
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            set(|told| told.is_closed = true);
        });
        assert!(!stage.tells(&[(220, 175)]));
    });
}

/// One entry of its menu has no name, and it does not say what is written beside it.
#[test]
fn an_open_menu_that_is_not_told_completely_is_not_an_empty_one() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SECRET);
    let bar = stage.put(MENU_BAR, "", [100, 100, 300, 20]);
    let file = stage.put_in(bar, MENU, "File", [100, 100, 40, 20]);
    stage.put_in(file, MENU_ITEM, "Open", [100, 120, 150, 30]);
    stage.put_in(file, MENU_ITEM, "", [100, 150, 150, 30]);
    let menu = stage.pop_up([100, 120, 150, 60]);
    assert!(stage.tells(&[(170, 165)]));
    stage.told.lock().unwrap().mute = Some("GetRelationSet");
    // Also when a place was asked for in between, for which it does answer.
    for places in [&[(170, 165)][..], &[(220, 215), (170, 165)]] {
        assert!(!stage.tells(places), "{places:?}");
    }
    // The same with one that hangs altogether.
    stage.told.lock().unwrap().hangs = true;
    assert!(!stage.tells(&[(170, 165)]));
    stage.conn.unmap_window(menu).unwrap();
}

/// What the app opens over its window is in front of it: the click goes there.
#[test]
fn a_click_on_a_small_window_does_not_meet_what_is_under_it() {
    let Some(stage) = Stage::set() else { return };
    let small = [190, 125, 50, 15];
    stage.put(BUTTON, "OK", small);
    let over = [150, 110, 150, 60];
    let there = |stage: &Stage| {
        let seen = stage.look(&[(215, 130)]).into_iter();
        let there = seen.filter(|el| el.role != "window" && el.bounds.contains(215, 130));
        there.map(|el| format!("{} {}", el.role, el.label)).collect::<Vec<_>>()
    };
    assert_eq!(there(&stage), ["button OK"]);
    // Of a tooltip nobody says anything, and it goes when the mouse comes.
    let popup = stage.pop_up(over.map(|edge| edge as i16));
    stage.is(popup, "TOOLTIP");
    assert!(there(&stage).contains(&"button OK".to_string()));
    stage.is(popup, "UTILITY");
    // GTK 3 tells it as one more window, and Firefox as a part of the one below.
    for outer in [APP, 0] {
        let panel = stage.put_in(outer, PANEL, "", over);
        stage.put_in(panel, BUTTON, "Delete account", [160, 115, 130, 50]);
        assert_eq!(there(&stage), ["button Delete account"], "{outer}");
        assert!(names(&stage.read()).contains(&"Delete account"));
        let at = "click 215 130";
        let (asked, heard) = stage.give("tidy up", &[at, "done"]);
        assert!(asked.is_some() && heard.is_empty(), "{outer}: {asked:?} {heard:?}");
        stage.told.lock().unwrap().elements.truncate(panel);
    }
    stage.conn.unmap_window(popup).unwrap();
}

/// GTK 4 tells it as a part of the button that opened it, and a little higher than it is.
#[test]
fn a_click_on_what_a_button_of_gtk_4_opened_meets_what_is_in_it() {
    let Some(stage) = Stage::set() else { return };
    let from_the_window = |[left, top, width, height]: [i32; 4]| [left - 100, top - 100, width, height];
    stage.put(BUTTON, "Save", from_the_window([110, 140, 280, 150]));
    let more = stage.put(MENU_BUTTON, "More", from_the_window([110, 110, 280, 30]));
    let panel = stage.put_in(more, PANEL, "", from_the_window([141, 134, 160, 70]));
    // It leaves out the space at the edge, which is 9.
    let inside = stage.put_in(panel, PANEL, "", from_the_window([144, 148, 154, 52]));
    let delete = stage.put_in(inside, BUTTON, "Delete account", from_the_window([144, 148, 136, 34]));
    stage.is_of_gtk_4();
    stage.focus(delete);
    stage.pop_up([150, 135, 160, 76]);
    let seen = stage.look(&[(225, 175)]);
    let there: Vec<_> = seen.iter().filter(|el| el.role != "window" && el.bounds.contains(225, 175)).collect();
    assert_eq!(there.len(), 1, "{there:?}");
    assert_eq!((&there[0].label[..], there[0].bounds.x, there[0].bounds.y), ("Delete account", 162, 158));
    let keys = stage.look(&[]);
    let keys: Vec<_> = keys.iter().filter(|el| el.focused).map(|el| &el.label[..]).collect();
    assert_eq!(keys, ["Delete account"]);
}

/// It counts what is in a box from the inside of its edge, which is 10 here.
#[test]
fn a_click_into_a_box_of_gtk_4_meets_what_is_there() {
    let Some(stage) = Stage::set() else { return };
    stage.is_of_gtk_4();
    let panel = stage.put(PANEL, "", [20, 20, 200, 60]);
    let panel = stage.put_in(panel, PANEL, "", [20, 20, 180, 40]);
    let save = stage.put_in(panel, BUTTON, "Save", [20, 20, 180, 20]);
    stage.put_in(panel, BUTTON, "Delete account", [20, 40, 180, 20]);
    assert_eq!(stage.first(Some((200, 152))).0, "button Delete account");
    assert_eq!(stage.first(Some((200, 148))).0, "button Save");
    // What is hit is the text of the button. If it does not say what it is in, nothing is known.
    stage.put_in(save, LABEL, "Save", [20, 20, 180, 20]);
    stage.told.lock().unwrap().mute = Some("Parent");
    assert_eq!(names(&stage.read())[..2], ["Save", "Delete account"]);
    // Between two buttons there is nothing.
    stage.told.lock().unwrap().mute = None;
    stage.told.lock().unwrap().elements.truncate(1);
    let panel = stage.put(PANEL, "", [40, 40, 200, 100]);
    stage.put_in(panel, BUTTON, "Delete account", [40, 40, 200, 50]);
    stage.put_in(panel, BUTTON, "Keep", [40, 110, 200, 30]);
    let seen = stage.look(&[(240, 200)]);
    assert!(!seen.iter().any(|el| el.role != "window" && el.bounds.contains(240, 200)), "{seen:?}");
}

/// Nobody can tell from the room in the row how much further on its buttons are.
#[test]
fn where_gtk_4_leaves_a_doubt_both_are_named() {
    let Some(stage) = Stage::set() else { return };
    stage.is_of_gtk_4();
    let row = stage.put(PANEL, "", [0, 40, 300, 48]);
    stage.put_in(row, BUTTON, "Save", [0, 40, 100, 34]);
    stage.put_in(row, BUTTON, "Delete account", [106, 40, 100, 34]);
    assert_eq!(stage.first(Some((216, 165))).0, "button Delete account (Save)");
    assert_eq!(stage.first(Some((240, 165))).0, "button Delete account");
    // The same on a small window.
    let panel = stage.put(PANEL, "", [0, 0, 200, 48]);
    stage.put_in(panel, BUTTON, "Keep", [0, 0, 60, 34]);
    stage.put_in(panel, BUTTON, "Remove", [66, 0, 60, 34]);
    stage.pop_up([150, 200, 200, 48]);
    assert_eq!(stage.first(Some((226, 220))).0, "button Remove (Keep)");
    assert_eq!(stage.first(Some((250, 220))).0, "button Remove");
}

/// The app has so much to tell that the end of its menu is never asked for.
#[test]
fn a_menu_that_is_read_only_in_part_is_not_an_empty_one() {
    let Some(stage) = Stage::set() else { return };
    let menu = stage.put_in(APP, MENU, "", [200, 150, 100, 60]);
    let open = stage.put_in(menu, MENU_ITEM, "Open", [200, 150, 100, 30]);
    let rest = stage.put_in(menu, PANEL, "", [200, 180, 100, 30]);
    stage.put_in(rest, MENU_ITEM, "Delete account", [200, 180, 100, 30]);
    let popup = stage.pop_up([200, 150, 100, 60]);
    stage.is(popup, "MENU");
    assert_eq!(stage.first(Some((250, 195))).0, "menuitem Delete account");
    for _ in 0..1_000 {
        stage.put(PANEL, "", SAVE);
    }
    assert_eq!(stage.first(Some((250, 165))).0, "menuitem Open");
    assert!(!stage.tells(&[(250, 195)]) && !stage.tells(&[]));
    // It is known where the keys go.
    stage.focus(open);
    assert!(stage.tells(&[]));
}

/// GTK 3 draws some of it into its window, and then tells what is under it. So both are named.
#[test]
fn a_click_on_two_things_names_both() {
    let Some(stage) = Stage::set() else { return };
    let delete = stage.put(BUTTON, "Delete account", DELETE);
    stage.put(BUTTON, "Save", [110, 110, 280, 180]);
    // The others know what lies on top.
    assert_eq!(stage.first(Some((220, 135))).0, "button Save");
    stage.told.lock().unwrap().kit = "gtk";
    assert_eq!(stage.first(Some((220, 135))).0, "button Save (Delete account)");
    assert_eq!(stage.first(Some((220, 250))).0, "button Save");
    // A field for a password stays one, whatever lies over it.
    stage.told.lock().unwrap().elements[delete].role = PASSWORD;
    assert_eq!(stage.first(Some((220, 135))), ("field Password field".into(), true));
    // An entry that a button is in is not a second thing.
    stage.told.lock().unwrap().elements.truncate(1);
    let list = stage.put(LIST, "", [110, 110, 280, 180]);
    let entry = stage.put_in(list, LIST_ITEM, "Delete old mails", DELETE);
    stage.put_in(entry, BUTTON, "Open", DELETE);
    assert_eq!(stage.first(Some((220, 135))).0, "button Open");
}

#[test]
fn without_a_screen_nobody_knows_what_is_there() {
    let Some(stage) = Stage::set() else { return };
    let process = process_identity(stage.programs[0].0.id()).unwrap();
    let picked = NativePlatformDriver::for_app(stage.seat.clone(), stage.window.into(), process);
    std::env::remove_var("DISPLAY");
    assert!(!stage.tells(&[(220, 175)]) && !stage.tells(&[]));
    assert!(block_on(picked.look(&[(220, 175)])).is_err());
}

/// Many tabs and bookmarks are no reason to miss the page: it is what the order is about.
#[test]
fn a_full_bar_of_a_browser_does_not_hide_its_page() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Chromium";
    for _ in 0..80 {
        stage.put(BUTTON, "Bookmark", [110, 270, 280, 20]);
    }
    let group = (0..5).fold(0, |outer, _| stage.put_in(outer, PANEL, "", [110, 110, 280, 150]));
    let page = stage.put_in(group, PAGE, "", [110, 110, 280, 150]);
    stage.told.lock().unwrap().elements[page].states |= LOADING;
    assert!(!stage.tells(&[(220, 135)]) && !stage.tells(&[]));
    stage.told.lock().unwrap().elements[page].states = HERE;
    stage.put_in(page, BUTTON, "Delete account", DELETE);
    assert_eq!(names(&stage.read())[..2], ["Delete account", "Bookmark"]);
    assert!(stage.tells(&[(115, 112)]));
}

/// A question of a browser has no page, so there is nothing to wait for.
#[test]
fn a_question_of_a_browser_is_there_at_once() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Chromium";
    stage.told.lock().unwrap().elements[0].role = DIALOG;
    stage.put(BUTTON, "Remove", DELETE);
    let started = Instant::now();
    assert_eq!(stage.first(Some((220, 135))).0, "button Remove");
    assert!(stage.tells(&[(115, 285)]));
    assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
}

/// GTK 3 has the entries of such a menu right in the button that opens it.
#[test]
fn a_menu_on_a_button_is_read() {
    let Some(stage) = Stage::set() else { return };
    let more = stage.put(TOGGLE_BUTTON, "More", [120, 120, 60, 30]);
    stage.put_in(more, MENU_ITEM, "Delete all", [120, 150, 100, 30]);
    stage.put(BUTTON, "Save", SAVE);
    // Closed, the button is all there is.
    assert_eq!(names(&stage.read())[..2], ["More", "Save"]);
    assert_eq!(stage.first(Some((150, 135))).0, "button More");
    stage.pop_up([120, 150, 100, 30]);
    assert_eq!(names(&stage.read())[0], "Delete all");
    assert_eq!(stage.first(Some((170, 165))).0, "menuitem Delete all");
}

/// Qt tells the menu of a button and that of the right mouse button only to somebody who knows
/// their number.
#[test]
fn a_menu_of_qt_that_is_in_no_window_is_read() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Qt";
    stage.put(BUTTON, "Save", SAVE);
    for _ in 0..60 {
        stage.put_in(NOWHERE, PANEL, "", [0; 4]);
    }
    let menu = stage.put_in(NOWHERE, POPUP_MENU, "", [200, 150, 100, 60]);
    stage.put_in(menu, MENU_ITEM, "Open", [200, 150, 100, 30]);
    let delete = stage.put_in(menu, MENU_ITEM, "Delete account", [200, 180, 100, 30]);
    assert_eq!(stage.first(Some((250, 175))).0, "button Save");
    let popup = stage.pop_up([200, 150, 100, 60]);
    stage.is(popup, "POPUP_MENU");
    for (hidden, late) in [(0, "Later"), (300, "Much later")] {
        assert_eq!(names(&stage.read())[..2], ["Open", "Delete account"], "before {late}");
        assert_eq!(stage.first(Some((250, 195))).0, "menuitem Delete account", "before {late}");
        for _ in 0..hidden {
            stage.put_in(NOWHERE, PANEL, "", [0; 4]);
        }
        // What came later has a higher number.
        stage.put(BUTTON, late, SECRET);
    }
    assert_eq!(names(&stage.read())[..2], ["Open", "Delete account"]);
    // The keys go to its marked entry.
    stage.focus(delete);
    let seen = stage.look(&[]);
    assert!(seen.iter().any(|el| el.focused && el.label == "Delete account"), "{:?}", names(&seen));
}

#[test]
fn a_list_of_suggestions_of_qt_is_read() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Qt";
    stage.put(ENTRY, "Name", SAVE);
    let list = stage.put_in(NOWHERE, LIST, "", [120, 190, 200, 60]);
    // What fills it is as large, and in it.
    let inner = stage.put_in(list, PANEL, "", [121, 191, 198, 58]);
    stage.put_in(inner, LIST_ITEM, "Delete account", [121, 191, 198, 20]);
    stage.pop_up([120, 190, 200, 60]);
    let seen = stage.read();
    assert_eq!(names(&seen).iter().filter(|name| **name == "Delete account").count(), 1, "{:?}", names(&seen));
    assert_eq!(stage.first(Some((200, 200))).0, "listitem Delete account");
}

/// GTK 4 says that all its small windows are menus. But one with nothing in it but words is none.
#[test]
fn a_tooltip_of_gtk_4_is_not_a_menu() {
    let Some(stage) = Stage::set() else { return };
    stage.is_of_gtk_4();
    stage.put(BUTTON, "Save", [20, 60, 200, 30]);
    let tip = stage.put(PANEL, "", [0, 0, 120, 24]);
    let inside = stage.put_in(tip, PANEL, "", [0, 0, 100, 16]);
    stage.put_in(inside, LABEL, "Saves it", [0, 0, 100, 16]);
    stage.put(BUTTON, "Other", [0, 0, 60, 20]);
    let popup = stage.pop_up([180, 165, 120, 24]);
    stage.is(popup, "MENU");
    assert_eq!(stage.first(Some((200, 175))).0, "button Save");
    assert!(stage.tells(&[]));
    // A list of suggestions, whose entries it does not tell.
    stage.put_in(inside, SCROLL_PANE, "", [0, 0, 100, 16]);
    assert!(!stage.tells(&[(200, 175)]) && !stage.tells(&[]));
}

/// Chromium tells the entries of a drop-down only as wide as their words.
#[test]
fn a_click_beside_the_words_of_an_entry_meets_it() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let menu = stage.put_in(APP, MENU, "", [120, 150, 200, 60]);
    stage.put_in(menu, MENU_ITEM, "Keep", [121, 151, 40, 28]);
    stage.put_in(menu, MENU_ITEM, "Delete account", [121, 180, 90, 28]);
    stage.pop_up([120, 150, 200, 60]);
    assert_eq!(stage.first(Some((300, 195))).0, "menuitem Delete account");
    assert_eq!(stage.first(Some((300, 165))).0, "menuitem Keep");
    // The menu that it opens has no entry on this line.
    let more = stage.put_in(APP, MENU, "", [320, 150, 60, 60]);
    stage.put_in(more, MENU_ITEM, "Open", [321, 151, 40, 28]);
    let beside = stage.pop_up([320, 150, 60, 60]);
    assert!(!stage.look(&[(370, 195)]).iter().any(|el| el.bounds.contains(370, 195) && el.label == "Delete account"));
    stage.conn.unmap_window(beside).unwrap();
    // Outside of the menu nothing is met.
    assert!(!names(&stage.look(&[(340, 195)])).contains(&"Save"));
}

/// "Nothing is there" would be the wrong answer: there is a menu, and nobody knows what is in it.
#[test]
fn a_menu_that_the_app_does_not_tell_is_not_an_empty_one() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let popup = stage.pop_up([200, 150, 100, 60]);
    stage.is(popup, "POPUP_MENU");
    assert!(!stage.tells(&[(220, 175)]) && !stage.tells(&[]));
    // Beside it, a click only closes the menu.
    assert_eq!(stage.first(Some((150, 175))).0, "button Save");
    // The keys do not go to every small window.
    stage.is(popup, "UTILITY");
    assert!(!stage.tells(&[(220, 175)]) && stage.tells(&[]));
    // A tooltip goes when the mouse comes.
    stage.is(popup, "TOOLTIP");
    assert_eq!(stage.first(Some((220, 175))).0, "button Save");
    assert!(stage.tells(&[]));
    stage.put_a_crowd();
    stage.put(BUTTON, "Delete account", SECRET);
    stage.pop_up([200, 200, 100, 20]);
    assert!(!stage.tells(&[(220, 215)]));
}

/// The list ends before it gets there, so the app has to be asked for the place itself.
#[test]
fn what_is_under_a_tooltip_is_asked_for() {
    let Some(stage) = Stage::set() else { return };
    stage.put_a_crowd();
    stage.put(BUTTON, "Delete account", SECRET);
    let popup = stage.pop_up([200, 200, 100, 20]);
    stage.is(popup, "TOOLTIP");
    assert_eq!(stage.first(Some((220, 215))).0, "button Delete account");
    // It goes, and then the click is for the app next to this one.
    assert!(stage.tells(&[(220, 215)]));
    let popup = stage.pop_up([380, 200, 200, 20]);
    stage.is(popup, "TOOLTIP");
    assert!(stage.tells(&[(390, 215)]));
    assert!(!stage.tells(&[(560, 215)]));
}

/// It comes to the front before the step, and then nothing covers it any more.
#[test]
fn what_covers_the_picked_app_does_not_hide_what_is_in_it() {
    let Some(stage) = Stage::set() else { return };
    stage.put_a_crowd();
    stage.put(BUTTON, "Delete account", SECRET);
    let over = stage.open("Notes", stage.programs[1].0.id(), [100, 100, 300, 200]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.window, over]);
    let process = process_identity(stage.programs[0].0.id()).unwrap();
    let driver = NativePlatformDriver::for_app(stage.seat.clone(), stage.window.into(), process);
    let seen = block_on(driver.look(&[(220, 215)])).unwrap().elements;
    assert_eq!(names(&seen)[0], "Delete account");
    stage.told.lock().unwrap().hangs = true;
    assert!(block_on(driver.look(&[(220, 215)])).is_err());
}

/// In Qt a list has the keyboard, and so has the entry in it where the keys go.
#[test]
fn the_entry_of_a_list_with_the_keyboard_is_found() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().finds = None;
    // The list of buttons ends before it gets there.
    stage.put_a_crowd();
    let list = stage.put(LIST, "", [110, 110, 280, 100]);
    let entry = stage.put_in(list, LIST_ITEM, "Delete account", DELETE);
    stage.focus(list);
    stage.focus(entry);
    let seen = stage.look(&[]);
    assert!(seen.iter().any(|el| el.focused && el.label == "Delete account"), "{:?}", names(&seen));
}

/// The button begins under the mouse, and something else lies over its other end.
#[test]
fn both_ends_of_a_drag_are_known() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Delete account", DELETE);
    stage.put_in(APP, FRAME, "Notes", [250, 100, 150, 200]);
    let over = stage.open("Notes", stage.programs[0].0.id(), [250, 100, 150, 200]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.window, over]);
    assert_eq!(names(&stage.look(&[(130, 135), (300, 135)]))[0], "Delete account");
    assert!(!names(&stage.look(&[(300, 135)])).contains(&"Delete account"));
}

/// Two new documents have the same title and the same size.
#[test]
fn of_two_windows_that_look_the_same_the_one_at_the_place_counts() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let second = stage.put_in(APP, FRAME, "Account", [450, 350, 300, 200]);
    stage.put_in(second, BUTTON, "Delete account", [470, 370, 200, 30]);
    let window = stage.open("Account", stage.programs[0].0.id(), [450, 350, 300, 200]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.other, window, stage.window]);
    assert_eq!(stage.first(Some((570, 385))).0, "button Delete account");
    assert_eq!(stage.first(Some((220, 175))).0, "button Save");
    // On a scaled screen the app counts in larger steps.
    let halves = |frame: &mut [i32; 4]| *frame = frame.map(|number| number / 2);
    stage.told.lock().unwrap().elements.iter_mut().for_each(|said| halves(&mut said.frame));
    assert_eq!(stage.first(Some((570, 385))).0, "button Delete account");
    assert_eq!(stage.first(Some((220, 175))).0, "button Save");
}

/// A yes counts for the window that the question was about, and an app can ask the same in two of them.
#[test]
fn a_look_names_the_window_that_a_step_meets() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let asks = stage.put_in(APP, FRAME, "Sure?", [450, 350, 200, 100]);
    stage.put_in(asks, BUTTON, "Delete account", [470, 370, 160, 30]);
    let asks = stage.open("Sure?", stage.programs[0].0.id(), [450, 350, 200, 100]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.other, stage.window, asks]);
    let name = |places: &[(i32, i32)]| {
        stage.conn.sync().unwrap();
        block_on(NativePlatformDriver::new().look(places)).unwrap().target_app.unwrap()
    };
    assert_eq!((&name(&[])[..], &name(&[(220, 175)])[..]), ("Account", "Account"));
    assert_eq!(name(&[(550, 385)]), "Sure?");
    stage.list("WM_TRANSIENT_FOR", AtomEnum::WINDOW, asks, &[stage.window]);
    assert_eq!(name(&[(550, 385)]), "Sure? | Account");
    let account = stage.programs[0].0.id();
    stage.list("_NET_WM_PID", AtomEnum::CARDINAL, stage.other, &[account]);
    let notes = stage.put_in(APP, FRAME, "Notes", [500, 100, 200, 200]);
    assert_eq!(name(&[(220, 175), (600, 200)]), "Account | Notes");
    stage.told.lock().unwrap().elements.truncate(notes);
    // A menu has no name of its own.
    let menu = stage.put_in(APP, MENU, "", [200, 150, 100, 60]);
    stage.put_in(menu, MENU_ITEM, "Open", [200, 150, 100, 60]);
    stage.pop_up([200, 150, 100, 60]);
    assert_eq!(name(&[(220, 175)]), "Account");
    stage.list("_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, stage.root, &[asks]);
    assert_eq!(name(&[]), "Sure? | Account");
    // Two questions without a title are still two.
    let two = [0, 1].map(|_| {
        let asks = stage.open("", stage.programs[1].0.id(), [500, 350, 200, 100]);
        stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.window, asks]);
        stage.hidden(&[(600, 400)]).expect("it shows nothing")
    });
    assert!(!two[0].is_empty() && two[0] != two[1], "{two:?}");
}

/// Some lists are so long that nobody goes through them for the entry with the keyboard.
#[test]
fn what_was_not_searched_may_have_the_keyboard() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().finds = None;
    let list = stage.put(LIST, "", [110, 110, 280, 100]);
    assert!(stage.tells(&[]));
    for _ in 0..400 {
        stage.put_in(list, LIST_ITEM, "Row", SAVE);
    }
    assert!(!stage.tells(&[]));
    let field = stage.put(ENTRY, "Name", SECRET);
    stage.focus(field);
    assert!(stage.tells(&[]));
    // The same with one that does not say how long it is.
    stage.told.lock().unwrap().elements.truncate(1);
    assert!(stage.tells(&[]));
    stage.put(LIST, "Uncounted", [110, 110, 280, 100]);
    assert!(!stage.tells(&[]));
}

/// A browser reads a page only once somebody asks for it, and on a long one that takes a while.
#[test]
fn a_browser_gets_the_time_to_read_its_page() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Gecko";
    stage.put(BUTTON, "Back", SAVE);
    // Without a page only its own buttons are known.
    assert_eq!(stage.first(Some((220, 175))).0, "button Back");
    assert!(!stage.tells(&[(220, 135)]) && !stage.tells(&[]));
    // Firefox knows what is in it before it knows where, and Chromium says that it is not done.
    let nowhere = [-1; 4];
    let page = stage.put(PAGE, "", nowhere);
    let delete = stage.put_in(page, BUTTON, "Delete account", nowhere);
    assert!(!stage.tells(&[(220, 135)]) && !stage.tells(&[]));
    {
        let elements = &mut stage.told.lock().unwrap().elements;
        elements.truncate(delete);
        elements[page].frame = [110, 110, 280, 45];
        elements[page].states |= LOADING;
    }
    assert!(!stage.tells(&[(220, 135)]) && !stage.tells(&[]));
    // An empty page stays empty.
    stage.told.lock().unwrap().elements[page].states = HERE;
    assert!(stage.tells(&[(220, 135)]) && stage.tells(&[]));
    for place in [Some((220, 135)), None] {
        stage.told.lock().unwrap().elements.truncate(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(250));
                let page = stage.put(PAGE, "", [110, 110, 280, 45]);
                let delete = stage.put_in(page, BUTTON, "Delete account", DELETE);
                stage.focus(delete);
            });
            let there = stage.look(place.as_slice()).into_iter().find(|el| el.focused);
            assert_eq!(there.expect("nothing has the keyboard").label, "Delete account", "{place:?}");
        });
    }
    // Beside its buttons, a page that is there has nothing.
    assert!(stage.tells(&[(115, 112)]));
}

/// Enter in a field of a dialog presses that one.
#[test]
fn the_button_that_enter_presses_is_named() {
    let Some(stage) = Stage::set() else { return };
    let field = stage.put(ENTRY, "Your name", SAVE);
    let delete = stage.put(BUTTON, "Delete account", DELETE);
    stage.focus(field);
    let on_enter = |place: Option<(i32, i32)>| {
        let there = stage.look(place.as_slice()).into_iter().filter(|el| el.role == DEFAULT_BUTTON);
        there.map(|el| (el.label, el.bounds, el.focused)).collect::<Vec<_>>()
    };
    assert_eq!(on_enter(None), []);
    stage.told.lock().unwrap().elements[delete].states |= IS_DEFAULT;
    let named = [("Delete account".to_string(), Rect::default(), false)];
    // No click finds it, so it has no place.
    for place in [None, Some((220, 175))] {
        assert_eq!(on_enter(place), named, "{place:?}");
    }
    assert!(stage.read().iter().all(|el| el.role != DEFAULT_BUTTON));
    // On another button it presses that one.
    let cancel = stage.put(BUTTON, "Cancel", SAVE);
    stage.told.lock().unwrap().elements[field].states = HERE;
    stage.focus(cancel);
    assert_eq!(on_enter(None), []);
    stage.told.lock().unwrap().elements.truncate(cancel);
    stage.focus(field);
    assert_eq!(on_enter(None), named);
    // On nothing that has a name, for example on the text of the question.
    stage.told.lock().unwrap().elements[field].states = HERE;
    let words = stage.put(29, "Really?", SECRET);
    stage.focus(words);
    assert_eq!(on_enter(None), named);
    stage.told.lock().unwrap().elements.truncate(cancel);
    stage.focus(field);
    // A window that is not in front has one as well. The click brings it there.
    stage.bring_forward(stage.other);
    assert_eq!(on_enter(Some((220, 175))), named);
    assert_eq!(stage.hidden(&[]).as_deref(), Some("Notes"));
    stage.bring_forward(stage.window);
    // In a text of several lines, Enter only begins the next one.
    stage.told.lock().unwrap().elements[field].states |= MULTI_LINE;
    for place in [None, Some((220, 175))] {
        assert_eq!(on_enter(place), [], "{place:?}");
    }
    // In Qt the open tab has the keyboard as well, or so it says. Here the list ends before the text.
    let tab = stage.put(PAGE_TAB, "Profile", SECRET);
    stage.focus(tab);
    stage.told.lock().unwrap().elements[field].states &= !FOCUSED;
    stage.put_a_crowd();
    let group = stage.put(PANEL, "", [110, 110, 280, 180]);
    let text = stage.put_in(group, ENTRY, "Notes", SAVE);
    stage.focus(text);
    stage.told.lock().unwrap().elements[text].states |= MULTI_LINE;
    assert_eq!(on_enter(None), []);
}

#[test]
fn without_the_service_there_are_the_windows() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nowhere/bus");
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
    std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
    // Nobody can tell the buttons then.
    assert_eq!(stage.hidden(&[(220, 175)]).as_deref(), Some("Account"));
    assert_eq!(stage.hidden(&[]).as_deref(), Some("Account"));
}

/// Russ, 28 December: "Ask every time".
#[test]
fn an_app_that_shows_nothing_is_not_one_without_buttons() {
    let Some(stage) = Stage::set() else { return };
    let save = stage.put(BUTTON, "Save", SAVE);
    stage.focus(save);
    let beside = (600, 200);
    // For the list there are its windows, as ever.
    assert_eq!(names(&stage.read()), ["Save", "Notes", "Account"]);
    for line in ["click 600 200", "hold mouse left", "drag 600 200 620 220"] {
        let (asked, heard) = stage.give("tidy up", &["move 600 200", line, "done"]);
        assert!(asked.is_some() && !heard.contains(&"click"), "{line}: {asked:?} {heard:?}");
    }
    assert_eq!(stage.hidden(&[beside]).as_deref(), Some("Notes"));
    // Also when only one end of a drag is in it.
    assert_eq!(stage.hidden(&[(220, 175), beside]).as_deref(), Some("Account | Notes"));
    assert_eq!(stage.hidden(&[beside, (220, 175)]).as_deref(), Some("Notes | Account"));
    // The keys go to the one in front, and that tells.
    assert!(stage.tells(&[]));
    stage.bring_forward(stage.other);
    assert_eq!(stage.hidden(&[]).as_deref(), Some("Notes"));
    for line in ["press enter", "press space", r#"type "ada""#] {
        let (asked, heard) = stage.give("tidy up", &[line, "done"]);
        assert!(asked.is_some() && heard.is_empty(), "{line}: {asked:?} {heard:?}");
    }
    assert!(stage.give("tidy up", &["press tab", "done"]).0.is_none(), "it presses nothing");
    // The one behind it still tells.
    assert_eq!(names(&stage.look(&[(220, 175)]))[0], "Save");
}

/// Browsers ask for this once, when they start.
#[test]
fn the_person_can_turn_on_what_browsers_wait_for() {
    let Some(stage) = Stage::set() else { return };
    assert_eq!(accessibility_on(), Some(false));
    turn_on_accessibility().unwrap();
    assert_eq!((accessibility_on(), stage.told.lock().unwrap().is_on), (Some(true), Some(true)));
    // Without the service there is nothing to offer.
    stage.told.lock().unwrap().is_on = None;
    assert!(accessibility_on().is_none() && turn_on_accessibility().is_err());
    std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
    assert!(accessibility_on().is_none() && turn_on_accessibility().is_err());
}

#[test]
fn a_menu_and_a_tooltip_of_an_app_that_shows_nothing_ask_as_well() {
    let Some(stage) = Stage::set() else { return };
    let pid = stage.programs[1].0.id();
    stage.bring_forward(stage.other);
    let of = stage.conn.intern_atom(false, b"_NET_WM_PID").unwrap().reply().unwrap().atom;
    for kind in ["POPUP_MENU", "TOOLTIP", ""] {
        let small = stage.pop_up([520, 150, 100, 60]);
        stage.list("_NET_WM_PID", AtomEnum::CARDINAL, small, &[pid]);
        if !kind.is_empty() {
            stage.is(small, kind);
        }
        assert_eq!(stage.hidden(&[(560, 180)]).as_deref(), Some("Notes"), "{kind}");
        assert_eq!(stage.hidden(&[]).as_deref(), Some("Notes"), "{kind}");
        // Many a program does not say whose it is.
        stage.conn.delete_property(small, of).unwrap();
        assert!(stage.hidden(&[(560, 180)]).is_some(), "{kind}");
        stage.conn.destroy_window(small).unwrap();
    }
}

#[test]
fn the_empty_desktop_and_this_program_itself_do_not_ask() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    assert!(stage.tells(&[(50, 550)]), "there is nothing to press");
    let own = [std::process::id()];
    assert!(!stage.tells(&[(600, 200)]) && !stage.tells(&[(520, 120)]), "it is another program");
    stage.list("_NET_WM_PID", AtomEnum::CARDINAL, stage.other, &own);
    assert!(stage.tells(&[(600, 200)]));
    // It is the only one, so the keys would go to it.
    stage.list("_NET_WM_PID", AtomEnum::CARDINAL, stage.window, &own);
    stage.bring_forward(stage.window);
    assert!(stage.tells(&[]));
    stage.list("_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, stage.root, &[0]);
    assert!(stage.tells(&[]), "nobody has the keyboard");
}

#[test]
fn a_picked_app_that_shows_nothing_says_so() {
    let Some(stage) = Stage::set() else { return };
    let save = stage.put(BUTTON, "Save", SAVE);
    stage.focus(save);
    let pid = stage.programs[1].0.id();
    let driver = NativePlatformDriver::for_app(stage.seat.clone(), stage.other.into(), process_identity(pid).unwrap());
    // At the last place lies the other app, and the step brings this one forward.
    for places in [&[][..], &[(600, 200)], &[(220, 175)]] {
        assert_eq!(hidden(block_on(driver.look(places))).as_deref(), Some("Notes"), "{places:?}");
    }
}

#[test]
fn an_app_in_a_sandbox_is_known_by_its_window() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    stage.told.lock().unwrap().pid = 2;
    assert_eq!(names(&stage.read()), ["Save", "Notes", "Account"]);
    // But only by all of it: the other app has another title.
    stage.bring_forward(stage.other);
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
}

#[test]
fn the_app_that_asks_is_never_asked_itself() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    // Mini is in front when the person has just given the order. The app below it is meant.
    stage.list("_NET_WM_PID", AtomEnum::CARDINAL, stage.other, &[std::process::id()]);
    stage.bring_forward(stage.other);
    stage.list("_NET_CLIENT_LIST_STACKING", AtomEnum::WINDOW, stage.root, &[stage.window, stage.other]);
    assert_eq!(names(&stage.read()), ["Save", "Notes", "Account"]);
    // Without another one it could only wait for itself.
    stage.list("_NET_WM_PID", AtomEnum::CARDINAL, stage.window, &[std::process::id()]);
    stage.bring_forward(stage.window);
    stage.told.lock().unwrap().pid = std::process::id();
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
}

#[test]
fn a_table_with_a_thousand_lines_is_not_asked_for_them() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().elements[0].role = LIST;
    for _ in 0..1_000 {
        stage.put(BUTTON, "Row", SAVE);
    }
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
}

/// The picture and the words in a button are pressed with it, and what is in a password field is
/// as secret as the field.
/// Chromium needs a second for a box with thousands of them, and nothing else gets an answer until then.
#[test]
fn a_box_with_thousands_of_buttons_is_not_asked_for_them() {
    let Some(stage) = Stage::set() else { return };
    let crowd = stage.put(PANEL, "", [110, 110, 280, 100]);
    for _ in 0..1_600 {
        stage.put_in(crowd, BUTTON, "Row", SAVE);
    }
    let delete = stage.put_in(crowd, BUTTON, "Delete account", DELETE);
    stage.focus(delete);
    assert_eq!(names(&stage.read()), ["Notes", "Account"]);
    assert!(!stage.told.lock().unwrap().asked.contains(&crowd));
    // By its place it is known all the same.
    assert_eq!(stage.first(Some((220, 135))).0, "button Delete account");
}

#[test]
fn a_step_meets_the_button_and_not_only_what_is_in_it() {
    let Some(stage) = Stage::set() else { return };
    stage.put_a_crowd();
    let group = stage.put(PANEL, "", [110, 110, 280, 180]);
    let delete = stage.put_in(group, BUTTON, "Delete account", DELETE);
    let help = stage.put_in(delete, LINK, "Help", DELETE);
    let secret = stage.put_in(group, PASSWORD, "", SECRET);
    let typed = stage.put_in(secret, TEXT, "", SECRET);
    stage.told.lock().unwrap().elements[typed].states |= EDITABLE;
    assert_eq!(stage.first(Some((220, 135))), ("button Delete account (Help)".into(), false));
    assert_eq!(stage.first(Some((220, 215))), ("field Password field".into(), true));
    stage.focus(help);
    assert_eq!(stage.first(None), ("button Delete account (Help)".into(), false));
    stage.told.lock().unwrap().elements[help].states = HERE;
    stage.focus(typed);
    assert_eq!(stage.first(None), ("field Password field".into(), true));
}

/// The app itself, above its windows, is not on the screen. And GTK 4 counts from the window.
#[test]
fn a_click_in_gtk_4_meets_what_the_list_has_no_room_for() {
    let Some(stage) = Stage::set() else { return };
    let from_the_window = |[left, top, width, height]: [i32; 4]| [left - 100, top - 100, width, height];
    stage.put_a_crowd();
    let group = stage.put(PANEL, "", [110, 110, 280, 180]);
    stage.put_in(group, BUTTON, "Delete account", DELETE);
    let mut told = stage.told.lock().unwrap();
    told.kit = "GTK";
    told.elements.iter_mut().for_each(|said| said.frame = from_the_window(said.frame));
    drop(told);
    assert_eq!(stage.first(Some((220, 135))).0, "button Delete account");
}

#[test]
fn a_question_without_a_title_is_read_as_well() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Delete", DELETE);
    stage.told.lock().unwrap().elements[0].name = "Warning";
    let nothing = |name: &str| {
        let name = stage.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
        stage.conn.delete_property(stage.window, name).unwrap();
        stage.conn.sync().unwrap();
    };
    nothing("WM_NAME");
    assert_eq!(names(&stage.read())[0], "Delete");
    assert_eq!(stage.first(Some((220, 135))).0, "button Delete");
}

/// LibreOffice forgets the menu above what it draws itself, also when it is asked for a place.
#[test]
fn a_click_in_libreoffice_meets_the_button_that_is_there() {
    let Some(stage) = Stage::set() else { return };
    let below = stage.put(PANEL, "", [100, 125, 300, 175]);
    let drawn = stage.put_in(below, ROOT_PANE, "", [100, 100, 300, 175]);
    stage.put_in(drawn, BUTTON, "Delete account", [120, 110, 200, 25]);
    stage.put_in(drawn, BUTTON, "Save", [120, 140, 200, 25]);
    let bar = stage.put(MENU_BAR, "", [100, 100, 300, 25]);
    stage.put_in(bar, MENU, "View", [100, 100, 300, 25]);
    assert_eq!(stage.first(Some((220, 150))).0, "button Delete account");
    assert_eq!(stage.first(Some((220, 175))).0, "button Save");
    assert_eq!(stage.first(Some((220, 110))).0, "menuitem View");
}

/// Browsers tell the places of their own buttons in steps of a scaled screen, but want to be
/// asked for a place in pixels.
#[test]
fn a_click_in_the_bar_of_a_browser_meets_the_button_that_is_there() {
    let Some(stage) = Stage::set() else { return };
    let twice = |[left, top, width, height]: [i32; 4]| [left * 2, top * 2, width * 2, height * 2];
    stage.put(BUTTON, "Save", [60, 60, 100, 15]);
    stage.put(BUTTON, "Delete account", [160, 135, 35, 12]);
    let mut told = stage.told.lock().unwrap();
    told.elements[0].frame = [50, 50, 150, 100];
    told.elements.iter_mut().for_each(|said| said.really = Some(twice(said.frame)));
    drop(told);
    for kit in ["Chromium", "Gecko"] {
        stage.told.lock().unwrap().kit = kit;
        assert_eq!(stage.first(Some((355, 282))).0, "button Delete account", "{kit}");
    }
}

/// GTK 3 finds what is on the hidden page of a tab where the tab itself is.
#[test]
fn a_click_on_a_tab_does_not_meet_what_is_hidden_behind_it() {
    let Some(stage) = Stage::set() else { return };
    let tab = stage.put(PAGE_TAB, "Payments", DELETE);
    let hidden = stage.put_in(tab, BUTTON, "Delete account", DELETE);
    stage.told.lock().unwrap().elements[hidden].states = 0;
    assert_eq!(stage.first(Some((220, 135))).0, "tab Payments");
}

/// While a menu is open, only its entries are told. A button between them can be clicked as well.
#[test]
fn a_click_on_a_button_in_a_menu_is_known() {
    let Some(stage) = Stage::set() else { return };
    let bar = stage.put(MENU_BAR, "", [100, 100, 300, 20]);
    let file = stage.put_in(bar, MENU, "File", [100, 100, 40, 20]);
    stage.put_in(file, MENU_ITEM, "Open", [100, 120, 150, 30]);
    stage.put_in(file, BUTTON, "Delete all", [100, 150, 150, 30]);
    stage.pop_up([100, 120, 150, 60]);
    assert_eq!(names(&stage.read()), ["File", "Open"]);
    assert_eq!(stage.first(Some((170, 135))).0, "menuitem Open");
    assert_eq!(stage.first(Some((170, 165))).0, "button Delete all");
    // The entries stay the only ones that the keys can reach.
    assert_eq!(names(&stage.look(&[])), ["File", "Open"]);
}

#[test]
fn another_window_of_the_app_that_the_person_picked_is_known_too() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let asks = stage.put_in(APP, FRAME, "Sure?", [500, 350, 200, 100]);
    stage.put_in(asks, BUTTON, "Delete account", [520, 370, 160, 30]);
    let pid = stage.programs[0].0.id();
    let asks = stage.open("Sure?", pid, [500, 350, 200, 100]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.other, stage.window, asks]);
    let driver = NativePlatformDriver::for_app(stage.seat.clone(), stage.window.into(), process_identity(pid).unwrap());
    let seen = block_on(driver.look(&[(600, 385)])).unwrap().elements;
    assert_eq!(names(&seen)[0], "Delete account");
    // Somebody else's window is none of its business.
    let seen = block_on(driver.look(&[(600, 200)])).unwrap().elements;
    assert_eq!(names(&seen)[0], "Save");
}

/// What a picture shows. The windows are white here, and what is black was taken out of it.
struct Shown {
    raw: RawFrame,
    /// An order gets this picture. If not, it was held back.
    is_sent: bool,
}

impl Shown {
    fn is_white(&self, x: i32, y: i32) -> bool {
        self.raw.rgba[4 * (y as usize * self.raw.width as usize + x as usize)] == 255
    }

    /// The black places in this part of the screen, as a box around all of them.
    fn black(&self, [left, top, width, height]: [i32; 4]) -> Option<[i32; 4]> {
        let places = (top..top + height).flat_map(|y| (left..left + width).map(move |x| (x, y)));
        let black: Vec<_> = places.filter(|(x, y)| !self.is_white(*x, *y)).collect();
        let (x, y) = (black.iter().map(|at| at.0), black.iter().map(|at| at.1));
        let (left, top) = (x.clone().min()?, y.clone().min()?);
        Some([left, top, x.max()? - left + 1, y.max()? - top + 1])
    }
}

const ACCOUNT: [i32; 4] = [100, 100, 300, 200];
const NOTES: [i32; 4] = [500, 100, 200, 200];

/// An app rounds the place that it tells, so one step more of its own is black on each side.
fn and_around([left, top, width, height]: [i32; 4], step: i32) -> Option<[i32; 4]> {
    Some([left - step, top - step, width + 2 * step, height + 2 * step])
}

impl Stage {
    fn paint(&self, window: u32) {
        use x11rb::protocol::xproto::ChangeWindowAttributesAux;
        let white = ChangeWindowAttributesAux::new().background_pixel(0xffffff);
        self.conn.change_window_attributes(window, &white).unwrap();
        self.conn.clear_area(false, window, 0, 0, 0, 0).unwrap();
        self.conn.sync().unwrap();
    }

    /// The picture of the whole screen, or of the app alone that the person picked.
    fn photo(&self, picked: bool) -> Shown {
        self.paint(self.window);
        self.paint(self.other);
        let process = process_identity(self.programs[0].0.id()).unwrap();
        let driver = || match picked {
            true => NativePlatformDriver::for_app(self.seat.clone(), self.window.into(), process),
            false => NativePlatformDriver::for_seat(self.seat.clone()),
        };
        let scope = match picked {
            true => CaptureScope::PrivateApp { pid: process.pid, start_time_ns: process.start_time_ns, app_name: "app".into() },
            false => CaptureScope::WholeDisplay { display_index: 0 },
        };
        let mut raw = block_on(driver().capture_raw(&scope)).unwrap().expect("a picture");
        assert_eq!(raw.scale, 1.0);
        blackout_rgba_rects(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects);
        let is_sent = !raw.password_detection_uncertain;
        Shown { raw, is_sent }
    }

    /// What an order gets.
    fn is_held(&self) -> bool {
        let sent = block_on(self.target.refresh_hot_frame(&CaptureScope::WholeDisplay { display_index: 0 }));
        sent.is_err_and(|why| why.to_string().contains(PICTURE_HELD))
    }
}

#[test]
fn a_password_field_is_black_in_the_picture_and_nothing_else_of_the_app() {
    let Some(stage) = Stage::set() else { return };
    stage.put(ENTRY, "Your name", SAVE);
    stage.put(PASSWORD, "", SECRET);
    // Some apps can be asked for their password fields, others have to be searched.
    for finds in [Some(Duration::ZERO), None] {
        stage.told.lock().unwrap().finds = finds;
        for picked in [false, true] {
            let shown = stage.photo(picked);
            assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, and_around(SECRET, 1)), "{finds:?} {picked}");
        }
        assert!(!stage.is_held());
    }
}

/// On a scaled screen some apps count in larger steps.
#[test]
fn a_password_field_is_black_where_the_screen_shows_it_and_not_where_the_app_tells() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().elements[0].frame = [50, 50, 150, 100];
    stage.put(PASSWORD, "", SECRET.map(|number| number / 2));
    for picked in [false, true] {
        assert_eq!(stage.photo(picked).black(ACCOUNT), and_around(SECRET, 2));
    }
}

#[test]
fn a_password_field_is_black_however_much_is_before_it_and_whatever_it_is_in() {
    let Some(stage) = Stage::set() else { return };
    for _ in 0..1_100 {
        stage.put(BUTTON, "Row", SAVE);
    }
    let link = stage.put(LINK, "Sign in", [110, 190, 280, 60]);
    stage.put_in(link, PASSWORD, "", SECRET);
    for finds in [Some(Duration::ZERO), None] {
        stage.told.lock().unwrap().finds = finds;
        let shown = stage.photo(false);
        assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, and_around(SECRET, 1)), "{finds:?}");
    }
}

#[test]
fn a_picture_of_an_app_that_does_not_tell_is_held() {
    let Some(stage) = Stage::set() else { return };
    let held = |why: &str| {
        let started = Instant::now();
        assert!(!stage.photo(false).is_sent, "{why}");
        assert!(!stage.photo(true).is_sent, "{why}, picked");
        assert!(stage.is_held(), "{why}");
        assert!(started.elapsed() < Duration::from_millis(3 * 2_500), "{why}: {:?}", started.elapsed());
    };
    held("nothing is in its window");
    stage.put(PASSWORD, "", SECRET);
    assert!(stage.photo(false).is_sent);
    for mute in ["GetMatches", "GetState", "GetExtents", "Parent"] {
        stage.told.lock().unwrap().mute = Some(mute);
        held(mute);
    }
    stage.told.lock().unwrap().mute = None;
    stage.told.lock().unwrap().hangs = true;
    held("it hangs");
    stage.told.lock().unwrap().hangs = false;
    assert!(stage.photo(false).is_sent);
}

/// Control asks before every step in such an app, so an order there goes on. The picture shows
/// nothing of the app.
#[test]
fn an_app_that_is_not_on_the_bus_is_black_also_in_front() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    stage.bring_forward(stage.other);
    let shown = stage.photo(false);
    assert!(shown.is_sent && !stage.is_held());
    assert_eq!((shown.is_white(600, 200), shown.is_white(200, 250)), (false, true));
    // The person and the AI are told why.
    assert!(stage.is_black());
    stage.is(stage.other, "DESKTOP");
    assert!(!stage.is_black(), "that one is not black");
    stage.bring_forward(stage.window);
    assert!(!stage.is_black());
}

/// A page of WebKit in a window of GTK 3 is another program, and the window does not find what
/// is in it.
#[test]
fn a_password_field_that_a_window_does_not_find_is_black() {
    let Some(stage) = Stage::set() else { return };
    stage.put(PASSWORD, "", SECRET);
    (stage.told.lock().unwrap().kit, stage.told.lock().unwrap().forgets) = ("gtk", true);
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1));
}

/// WebKit says that the boxes around its page do not show, and tells a wrong place for the one
/// around a page in a page.
#[test]
fn a_password_field_in_a_page_of_webkit_is_black() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "gtk";
    let around = stage.put(SCROLL_PANE, "", [105, 105, 290, 190]);
    let page = stage.put_in(around, PAGE, "", [105, 105, 290, 190]);
    let frame = stage.put_in(page, SCROLL_PANE, "", [210, 270, 230, 60]);
    let inner = stage.put_in(frame, PAGE, "", [110, 190, 230, 60]);
    let field = stage.put_in(inner, PASSWORD, "", SECRET);
    for hidden in [around, frame] {
        stage.told.lock().unwrap().elements[hidden].states = 0;
    }
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1));
    // On a tab that is not open.
    stage.told.lock().unwrap().elements[field].states = 0;
    assert_eq!(stage.photo(false).black(ACCOUNT), None);
}

/// GTK 4 begins to count in each box anew. A page of WebKit in it is another program and does not.
#[test]
fn a_password_field_in_a_page_of_webkit_in_gtk_4_is_black() {
    let Some(stage) = Stage::set() else { return };
    stage.is_of_gtk_4();
    let all = stage.put(PANEL, "", [0, 0, 300, 200]);
    let bar = stage.put_in(all, PANEL, "", [0, 0, 280, 34]);
    stage.put_in(bar, BUTTON, "Back", [0, 0, 67, 34]);
    let below = stage.put_in(all, PANEL, "", [0, 0, 300, 160]);
    let around = stage.put_in(below, SCROLL_PANE, "", [0, 40, 300, 160]);
    stage.told.lock().unwrap().elements[around].states = 0;
    stage.told.lock().unwrap().page_from = Some((around, 40));
    let page = stage.put_in(around, PAGE, "", [0, 40, 300, 160]);
    let part = stage.put_in(page, PANEL, "", [10, 50, 280, 140]);
    let [left, top, width, height] = SECRET;
    stage.put_in(part, PASSWORD, "", [left - 100, top - 100, width, height]);
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1));
}

#[test]
fn a_password_field_after_many_others_is_black() {
    let Some(stage) = Stage::set() else { return };
    for _ in 0..100 {
        stage.put(ENTRY, "Field", SAVE);
    }
    let group = stage.put(PANEL, "", [110, 190, 280, 60]);
    stage.put_in(group, PASSWORD, "", SECRET);
    stage.told.lock().unwrap().finds = None;
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1));
}

/// Nobody has asked this window yet when the picture is taken.
#[test]
fn a_question_that_opens_while_the_app_is_read_is_not_in_the_picture_unread() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let pid = stage.programs[0].0.id();
    let (root, first, other) = (stage.root, stage.window, stage.other);
    stage.told.lock().unwrap().then = Some(Box::new(move || {
        let (conn, _) = x11rb::connect(None).unwrap();
        let conn = Box::leak(Box::new(conn));
        let looks = CreateWindowAux::new().background_pixel(0xffffff).override_redirect(0);
        let window = conn.generate_id().unwrap();
        conn.create_window(0, window, root, 420, 100, 60, 200, 0, WindowClass::INPUT_OUTPUT, 0, &looks).unwrap();
        for (of, name, kind, value) in [
            (window, "_NET_WM_PID", AtomEnum::CARDINAL, vec![pid]),
            (root, "_NET_CLIENT_LIST", AtomEnum::WINDOW, vec![other, first, window]),
        ] {
            let name = conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
            conn.change_property32(PropMode::REPLACE, of, name, kind, &value).unwrap();
        }
        conn.map_window(window).unwrap();
        conn.sync().unwrap();
    }));
    let shown = stage.photo(true);
    assert!(stage.told.lock().unwrap().then.is_none());
    assert!(!shown.is_sent || !shown.is_white(450, 200), "nobody knows what it shows");
}

/// Some programs ask for a password in a window that no window manager knows.
#[test]
fn a_window_that_belongs_to_no_known_app_is_black_unless_a_person_only_reads_in_it() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let list = |windows: &[u32]| stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, windows);
    let prompt = stage.open("Password", 1, [450, 400, 100, 50]);
    stage.paint(prompt);
    let shown = stage.photo(false);
    assert_eq!((shown.is_sent, shown.black(ACCOUNT), shown.is_white(500, 420)), (true, None, false));
    stage.is(prompt, "NOTIFICATION");
    assert!(stage.photo(false).is_white(500, 420));
    // The window manager tells nothing at all.
    list(&[]);
    let shown = stage.photo(false);
    assert!(!shown.is_sent || !shown.is_white(200, 250) && !shown.is_white(600, 200));
}

#[test]
fn a_password_field_on_a_small_window_is_black_also_over_another_app() {
    let Some(stage) = Stage::set() else { return };
    // The other app lies over the window, and what the window opened lies over both.
    let place = x11rb::protocol::xproto::ConfigureWindowAux::new().x(100).y(100);
    stage.conn.configure_window(stage.other, &place).unwrap();
    stage.is(stage.other, "DOCK");
    let popup = stage.pop_up([110, 190, 220, 50]);
    let above = x11rb::protocol::xproto::ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE);
    stage.conn.configure_window(stage.other, &above).unwrap();
    stage.conn.configure_window(popup, &above).unwrap();
    let group = stage.put(PANEL, "", [110, 190, 220, 50]);
    stage.put_in(group, PASSWORD, "", SECRET);
    stage.paint(popup);
    for finds in [Some(Duration::ZERO), None] {
        stage.told.lock().unwrap().finds = finds;
        let shown = stage.photo(false);
        assert!(shown.is_sent && !shown.is_white(150, 210) && !shown.is_white(310, 220), "{finds:?}");
    }
}

/// Chromium goes through the whole page to find them, and a page can be very long.
#[test]
fn an_app_in_front_that_needs_long_to_find_its_password_fields_is_waited_for() {
    let Some(stage) = Stage::set() else { return };
    stage.put(PASSWORD, "", SECRET);
    stage.told.lock().unwrap().finds = Some(Duration::from_millis(700));
    let shown = stage.photo(false);
    assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, and_around(SECRET, 1)));
}

/// Clicks do not get through a window of this program, so the model may not see what it hides.
#[test]
fn this_program_itself_is_black_in_the_picture_and_the_app_beside_it_is_not() {
    use x11rb::protocol::{shape::{ConnectionExt as _, SK, SO}, xproto::ClipOrdering};
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let own = stage.open("Mini", std::process::id(), [300, 150, 150, 50]);
    stage.paint(stage.window);
    stage.paint(own);
    // What it shows over the whole screen lets clicks through, and hides nothing.
    let glass = stage.open("Mini", std::process::id(), [0, 0, 800, 600]);
    stage.conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, glass, 0, 0, &[]).unwrap().check().unwrap();
    let driver = NativePlatformDriver::for_other_apps(stage.seat.clone());
    let mut raw = block_on(driver.capture_raw(&CaptureScope::OtherApps { display_index: 0 })).unwrap().expect("a picture");
    blackout_rgba_rects(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects);
    let shown = Shown { is_sent: !raw.password_detection_uncertain, raw };
    assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, Some([300, 150, 100, 50])));
}

/// Behind the app in front lies another one, and that can show a password as well.
#[test]
fn what_nobody_knows_beside_the_app_in_front_is_black() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let shown = stage.photo(false);
    assert_eq!((shown.is_sent, shown.black(ACCOUNT), shown.black(NOTES)), (true, None, Some(NOTES)));
    // Only what can be seen of it.
    let place = x11rb::protocol::xproto::ConfigureWindowAux::new().x(300).y(150);
    stage.conn.configure_window(stage.other, &place).unwrap();
    let shown = stage.photo(false);
    assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, None));
    assert_eq!(shown.black([400, 100, 200, 250]), Some([400, 100, 200, 250]));
    // Nobody types a password into a bar of the desktop.
    stage.is(stage.other, "DOCK");
    assert!(stage.photo(false).is_white(450, 200));
}

#[test]
fn a_password_field_of_the_app_behind_is_black() {
    let Some(stage) = Stage::set() else { return };
    stage.put(PASSWORD, "", SECRET);
    // Another window of the same app is in front, and that tells its own things.
    let pid = stage.programs[0].0.id();
    let second = stage.open("Second", pid, [420, 100, 60, 200]);
    stage.list("_NET_CLIENT_LIST", AtomEnum::WINDOW, stage.root, &[stage.other, stage.window, second]);
    let frame = [420, 100, 60, 200];
    stage.told.lock().unwrap().elements.push(Said { outer: APP, role: FRAME, name: "Second", states: HERE, frame, really: None });
    let top = stage.told.lock().unwrap().elements.len() - 1;
    stage.put_in(top, BUTTON, "Save", [430, 120, 40, 30]);
    stage.bring_forward(second);
    stage.paint(second);
    for picked in [false, true] {
        let shown = stage.photo(picked);
        assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, and_around(SECRET, 1)), "{picked}");
        assert!(shown.is_white(450, 200), "{picked}");
    }
}

#[test]
fn a_field_that_moves_while_the_picture_is_taken_is_black_where_it_was() {
    let Some(stage) = Stage::set() else { return };
    let field = stage.put(PASSWORD, "", SECRET);
    stage.told.lock().unwrap().moves = 1;
    let shown = stage.photo(false);
    let [left, top, width, height] = SECRET;
    assert_eq!((shown.is_sent, shown.black(ACCOUNT)), (true, and_around([left, top + 7, width, height], 1)));
    // It never comes to rest: nobody can tell where it was.
    stage.told.lock().unwrap().elements[field].frame = [120, 100, 200, 30];
    stage.told.lock().unwrap().moves = usize::MAX;
    assert!(!stage.photo(false).is_sent);
}

#[test]
fn a_page_that_a_browser_has_not_read_yet_is_not_one_without_passwords() {
    let Some(stage) = Stage::set() else { return };
    stage.told.lock().unwrap().kit = "Chromium";
    stage.put(BUTTON, "Reload", DELETE);
    assert!(!stage.photo(false).is_sent, "no page at all");
    let page = stage.put(PAGE, "", [110, 110, 280, 180]);
    stage.told.lock().unwrap().elements[page].states |= LOADING;
    assert!(!stage.photo(false).is_sent, "not read");
    stage.told.lock().unwrap().elements[page].states = HERE;
    assert!(stage.photo(false).is_sent, "an empty page");
    stage.put_in(page, PASSWORD, "", SECRET);
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1));
}

#[test]
fn a_small_window_that_the_app_does_not_tell_is_black_unless_it_is_a_menu() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    (stage.told.lock().unwrap().finds, stage.told.lock().unwrap().kit) = (None, "Qt");
    let popup = stage.pop_up([200, 200, 100, 60]);
    stage.paint(popup);
    assert_eq!(stage.photo(false).black(ACCOUNT), Some([200, 200, 100, 60]));
    stage.is(popup, "POPUP_MENU");
    assert_eq!(stage.photo(false).black(ACCOUNT), None);
}

/// GTK 4 calls such a field a text like any other, and gives away what was typed.
#[test]
fn a_hidden_text_of_gtk_4_is_a_password_field() {
    let Some(stage) = Stage::set() else { return };
    stage.is_of_gtk_4();
    let [left, top, width, height] = SECRET;
    let field = stage.put(TEXT, "Code", [left - 100, top - 100, width, height]);
    stage.told.lock().unwrap().elements[field].states |= EDITABLE;
    for (drawn, is_secret) in [("", false), ("Anna", false), ("●●●●", true), ("****", true), ("*.pdf", false)] {
        stage.told.lock().unwrap().drawn = drawn;
        let there = stage.read();
        let field = there.iter().find(|el| el.role == "field").unwrap();
        assert_eq!((&field.label[..], field.sensitive), (if is_secret { "Password field" } else { "Code" }, is_secret), "{drawn}");
        let shown = stage.photo(false);
        // GTK 4 does not tell the space around it, so some more may be black.
        let is_black = shown.black(SECRET) == Some(SECRET);
        assert_eq!((shown.is_sent, is_black, shown.black(ACCOUNT).is_some()), (true, is_secret, is_secret), "{drawn}");
    }
}

/// The field shines through such a window. A window that hides it leaves nothing to black out.
#[test]
fn a_password_field_is_black_under_a_window_that_does_not_hide_it() {
    use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
    let Some(stage) = Stage::set() else { return };
    stage.put(PASSWORD, "", SECRET);
    let above = stage.open("Notice", 1, [100, 100, 300, 200]);
    stage.is(above, "NOTIFICATION");
    stage.paint(above);
    assert_eq!(stage.photo(false).black(ACCOUNT), None);
    stage.list("_NET_WM_WINDOW_OPACITY", AtomEnum::CARDINAL, above, &[u32::MAX / 2]);
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1), "see-through");
    stage.list("_NET_WM_WINDOW_OPACITY", AtomEnum::CARDINAL, above, &[u32::MAX]);
    let none = x11rb::protocol::xproto::ClipOrdering::UNSORTED;
    stage.conn.shape_rectangles(SO::SET, SK::INPUT, none, above, 0, 0, &[]).unwrap();
    stage.conn.sync().unwrap();
    assert_eq!(stage.photo(false).black(ACCOUNT), and_around(SECRET, 1), "clicks go through it");
}

/// This program cannot ask itself, and it has fields for keys.
#[test]
fn windows_of_this_program_are_black_where_they_take_clicks() {
    let Some(stage) = Stage::set() else { return };
    stage.put(BUTTON, "Save", SAVE);
    let own = stage.open("Mini", std::process::id(), [450, 400, 100, 50]);
    stage.paint(own);
    let shown = stage.photo(false);
    assert_eq!((shown.is_sent, shown.black(ACCOUNT), shown.is_white(500, 420)), (true, None, false));
}
