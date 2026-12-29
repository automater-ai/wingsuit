// SPDX-License-Identifier: Apache-2.0
//! The buttons and fields of the app in front on a Mac, read through Accessibility.
//!
//! What is worth naming is decided here without macOS calls, so its tests run on every
//! system. Only `native` talks to macOS.

use automater_wingsuit_core::{Rect, SemanticElement};
use std::collections::VecDeque;

#[cfg(target_os = "macos")]
pub(crate) use native::{
    activate, bring_forward, hand_over_keyboard, has_keyboard, is_in_front, let_through, look_now, own_windows,
    place_in_use, read, takes_click, windows,
};

/// An app may have thousands of elements. Reading more of them would only slow the order down.
const MOST_VISITED: usize = 400;
const MOST_NAMED: usize = 60;

/// Left, top, width and height in points.
type Frame = [f64; 4];

/// Left, top, right and bottom of the part of the screen where an element can be seen.
type Sight = [f64; 4];
const EVERYWHERE: Sight = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];

/// How much of a menu macOS covers with an arrow where the menu goes on beyond its edge.
const ARROW: f64 = 27.0;

/// What surrounds an element. A text in a list is an entry to click. On a web page it is not:
/// there every link and button has a name, and a text field in a list is a real field.
#[derive(Clone, Copy, PartialEq)]
enum Around {
    Window,
    List,
    WebPage,
    /// A field, a link or a button. Inside is what the field contains, or once more the words
    /// of the link. Only a menu that it opened is worth naming there.
    Control,
}

/// A window on the screen. The higher its layer, the more it covers.
pub(crate) struct Window {
    pub number: i64,
    pub pid: i32,
    pub app: String,
    pub layer: i64,
    pub frame: Frame,
}

/// The app that a person would call the one in front. `windows` starts with the top one.
/// Bars, notifications and floating panels are on other layers than 0.
fn in_front(windows: &[Window], own: i32) -> Option<&Window> {
    windows.iter().find(|window| window.layer == 0 && window.pid != own)
}

/// Who gets the keys when this app gives them away. The Finder draws the icons on the desktop.
fn behind(windows: &[Window], own: i32) -> Option<&Window> {
    const DESKTOP_ICONS: i64 = -2147483603;
    in_front(windows, own).or_else(|| windows.iter().find(|window| window.layer == DESKTOP_ICONS))
}

/// macOS may list the pointer as a window of its own, above everything else.
const POINTER: i64 = 2147483630;

/// The window that has to be in front for a click there. None when the click arrives as it is:
/// on an open menu, on a window of this app or beside all windows.
fn clicked<'a>(windows: &'a [Window], own: i32, x: f64, y: f64, through: Option<&[i64]>) -> Option<&'a Window> {
    let mut there = windows.iter().filter(|window| {
        let [left, top, width, height] = window.frame;
        x >= left && y >= top && x < left + width && y < top + height
    });
    let top = there.find(|window| match (window.layer, through) {
        // With the host out of the way, its browser still takes clicks. Nothing behind
        // that window should be activated, even when the browser floats above layer 0.
        (_, Some(apps)) if window.pid == own => apps.contains(&window.number),
        (0, _) => true,
        // Panels. What this app floats over the screen lets clicks through or stays on top.
        (1..=19, _) => window.pid != own,
        // The menu bar and the menus take a click whatever is in front.
        (24 | 100..POINTER, _) => true,
        // The Dock and the Notification Center lie over the whole screen, mostly unseen.
        _ => false,
    })?;
    (top.layer < 20 && top.pid != own).then_some(top)
}

/// Whether a click goes to this app when macOS sends it to the window with this number.
#[cfg(any(target_os = "macos", test))]
fn lands_in(windows: &[Window], number: i64, pid: i32, in_front: bool) -> bool {
    windows.iter().find(|window| window.number == number).is_some_and(|there| match there.layer {
        // The menu bar is drawn by macOS and shows the menus of the app in front.
        24 if there.app == "Window Server" => in_front,
        // Below all windows are the icons on the desktop, which the Finder draws.
        layer => layer >= 0 && there.pid == pid,
    })
}

/// The open menus: whose they are, and a place on each. macOS draws them on a layer of their
/// own. A menu of this app is left out, because an app cannot ask itself.
fn open_menus(windows: &[Window], own: i32) -> Vec<(i32, f64, f64)> {
    let menus = windows.iter().filter(|window| window.layer == 101 && window.pid != own);
    menus.map(|menu| (menu.pid, menu.frame[0] + menu.frame[2] / 2.0, menu.frame[1] + menu.frame[3] / 2.0)).collect()
}

/// What an element tells about itself. A text it does not have is empty.
#[derive(Clone, Default)]
struct Node {
    role: String,
    subrole: String,
    title: String,
    description: String,
    placeholder: String,
    /// Asked only for the entries of a list, never for a field.
    value: String,
    enabled: bool,
    focused: bool,
    frame: Frame,
}

/// Goes down from `roots` level by level. `look` is told whether an element is in a list,
/// `children` which of its children are asked for and how many at most.
fn walk<E>(
    roots: Vec<E>,
    scale: f64,
    look: impl Fn(&E, bool) -> Node,
    children: impl Fn(&E, &'static str, usize) -> Vec<E>,
) -> Vec<SemanticElement> {
    let mut found: Vec<SemanticElement> = Vec::new();
    let mut menu_open = false;
    let mut queue: VecDeque<_> = roots.into_iter().map(|root| (root, Around::Window, EVERYWHERE)).collect();
    for _ in 0..MOST_VISITED {
        let Some((element, around, sight)) = queue.pop_front().filter(|_| found.len() < MOST_NAMED) else { break };
        let in_list = around == Around::List;
        let mut node = look(&element, in_list);
        let [left, top, width, height] = node.frame;
        let (right, bottom) = (left + width, top + height);
        // A click goes to the middle, so only the part that can be seen counts.
        let seen = [left.max(sight[0]), top.max(sight[1]), right.min(sight[2]), bottom.min(sight[3])];
        node.frame = [seen[0], seen[1], seen[2] - seen[0], seen[3] - seen[1]];
        // Too small to hit is not worth a place in the list.
        let fits = |el: &SemanticElement| el.bounds.width >= 6 && el.bounds.height >= 6;
        let named = named(&node, in_list, scale).filter(|el| around != Around::Control && fits(el));
        // A menu has entries that show only while a key is held. They lie on the line of
        // another entry, and a click would hit that one. An entry at the edge is not whole.
        let hidden = named.as_ref().filter(|entry| entry.role == "menuitem").is_some_and(|own| {
            let twice = found.iter().any(|other| other.role == "menuitem" && other.bounds == own.bounds);
            let covered = menu_open && around == Around::WebPage;
            twice || covered || node.frame[3] < height - 1.0
        });
        found.extend(named.filter(|_| !hidden));
        // A web page can call its own list of links a menu.
        let menu = node.role == "AXMenu" && around != Around::WebPage;
        let (around, mut sight) = match node.role.as_str() {
            // A closed menu has all its entries, but no size.
            "AXMenu" if width < 1.0 => continue,
            // These reach over the edge of what they belong to.
            _ if menu => {
                menu_open = true;
                (Around::Window, [left, top, right, bottom])
            }
            "AXPopover" | "AXSheet" => (Around::Window, EVERYWHERE),
            "AXTextField" | "AXTextArea" | "AXLink" | "AXButton" | "AXCheckBox" | "AXRadioButton" => (Around::Control, sight),
            "AXWindow" | "AXScrollArea" => (around, seen),
            "AXWebArea" => (Around::WebPage, sight),
            "AXRow" | "AXList" if around == Around::Window => (Around::List, sight),
            _ => (around, sight),
        };
        let (asked, most) = match node.role.as_str() {
            "AXTable" | "AXOutline" => ("AXVisibleRows", 40),
            "AXList" => ("AXVisibleChildren", 40),
            // Any part of a long menu can be the one in sight.
            "AXMenu" => ("AXChildren", MOST_VISITED),
            _ => ("AXChildren", 40),
        };
        let inside = children(&element, asked, most);
        if menu {
            let frame = |entry: Option<&E>| entry.map(|entry| look(entry, false).frame).filter(|frame| frame[3] > 0.0);
            if frame(inside.first()).is_some_and(|first| first[1] < top) {
                sight[1] += ARROW;
            }
            if frame(inside.last()).is_some_and(|last| last[1] + last[3] > bottom) {
                sight[3] -= ARROW;
            }
        }
        let mut inside = inside.into_iter();
        if node.role == "AXRow" && around == Around::List {
            // The first cell has the name of the entry, the others a date, a size or a button.
            queue.extend(inside.next().map(|cell| (cell, Around::List, sight)));
            queue.extend(inside.map(|cell| (cell, Around::Window, sight)));
        } else {
            queue.extend(inside.map(|child| (child, around, sight)));
        }
    }
    // macOS spends a click beside an open menu on closing it. A password field is told all the
    // same: pictures of the screen are blacked out there.
    found.retain(|element| !menu_open || element.role == "menuitem" || element.sensitive);
    for (element, ref_id) in found.iter_mut().zip(1..) {
        element.ref_id = ref_id;
    }
    found
}

/// The element as Control names it. Nothing when it cannot be clicked or has no name.
fn named(node: &Node, in_list: bool, scale: f64) -> Option<SemanticElement> {
    let sensitive = node.subrole == "AXSecureTextField";
    let role = match node.role.as_str() {
        _ if sensitive => "field",
        // Someone is writing in it, so it does not name its entry.
        "AXTextField" if node.focused => "field",
        "AXStaticText" | "AXTextField" | "AXImage" if in_list => "listitem",
        "AXButton" | "AXMenuButton" => "button",
        "AXTextField" | "AXTextArea" => "field",
        "AXLink" => "link",
        "AXCheckBox" => "checkbox",
        "AXRadioButton" if node.subrole == "AXTabButton" => "tab",
        "AXRadioButton" => "radio",
        "AXPopUpButton" | "AXComboBox" => "combobox",
        "AXMenuBarItem" | "AXMenuItem" => "menuitem",
        _ => return None,
    };
    let texts = match role {
        "listitem" => [&node.title, &node.value, ""],
        _ => [node.title.as_str(), &node.description, &node.placeholder],
    };
    // One line with plain spaces, as a person says it.
    let mut texts = texts.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" ")).into_iter();
    let label = match texts.find(|text| !text.is_empty()) {
        _ if sensitive => "Password field".into(),
        Some(text) => text.chars().take(80).collect(),
        None if role == "field" => String::new(),
        None => return None,
    };
    let [left, top, width, height] = node.frame.map(|points| (points * scale).round());
    let bounds = Rect { x: left as i32, y: top as i32, width: width as u32, height: height as u32 };
    Some(SemanticElement {
        ref_id: 0,
        role: role.into(),
        label,
        bounds,
        enabled: node.enabled,
        focused: node.focused,
        sensitive,
        value_preview: None,
    })
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use automater_std::err::{bail, Context, Result};
    use automater_wingsuit_core::{safety::DEFAULT_BUTTON, SemanticTree};
    use core_foundation::{
        array::{CFArray, CFArrayRef},
        base::{CFType, CFTypeID, CFTypeRef, TCFType},
        boolean::CFBoolean,
        dictionary::{CFDictionary, CFDictionaryRef},
        number::CFNumber,
        string::{CFString, CFStringRef},
    };
    use core_graphics::{
        display::CGDisplay,
        geometry::{CGPoint, CGRect},
        window::{
            copy_window_info, kCGNullWindowID, kCGWindowBounds, kCGWindowLayer, kCGWindowListOptionOnScreenOnly,
            kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
        },
    };
    use std::{
        ffi::{c_char, c_void},
        ptr,
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> i32;
        fn AXUIElementCopyElementAtPosition(app: CFTypeRef, x: f32, y: f32, element: *mut CFTypeRef) -> i32;
        fn AXUIElementPerformAction(element: CFTypeRef, name: CFStringRef) -> i32;
        fn AXUIElementSetAttributeValue(element: CFTypeRef, name: CFStringRef, value: CFTypeRef) -> i32;
        fn AXUIElementCopyAttributeValue(element: CFTypeRef, name: CFStringRef, value: *mut CFTypeRef) -> i32;
        fn AXUIElementCopyAttributeValues(
            element: CFTypeRef,
            name: CFStringRef,
            first: isize,
            most: isize,
            values: *mut CFArrayRef,
        ) -> i32;
        fn AXUIElementCopyMultipleAttributeValues(
            element: CFTypeRef,
            names: CFArrayRef,
            options: u32,
            values: *mut CFArrayRef,
        ) -> i32;
        fn AXValueGetTypeID() -> CFTypeID;
        fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> u8;
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *const c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
        // On an Intel Mac an answer as large as a rectangle comes another way.
        #[cfg(target_arch = "x86_64")]
        fn objc_msgSend_stret();
    }

    const MOST_TIME: Duration = Duration::from_millis(250);
    const NO_ANSWER: &str = "the app does not tell in time what is there";

    /// The app that was picked, or the one that gets the keys: that says so itself, unless it hangs.
    /// All that it shows can be a question, and that lies higher than a window does.
    fn front(windows: &[Window], picked: Option<i32>) -> Option<&Window> {
        let mut shown = windows.iter().filter(|window| (0..20).contains(&window.layer));
        if picked.is_some() {
            return shown.find(|window| picked == Some(window.pid));
        }
        if has_keyboard() {
            return in_front(windows, own());
        }
        let (mut asked, mut silent) = (vec![own()], None);
        let active = shown.find(|window| {
            if asked.contains(&window.pid) {
                return false;
            }
            asked.push(window.pid);
            let told = ask(&app(window.pid), "AXFrontmost");
            if told.is_err() {
                silent = silent.or(Some(*window));
            }
            told.is_ok_and(is_on)
        });
        active.or(silent).or_else(|| in_front(windows, own()))
    }

    /// The place of the top window of the app in use, which is never this one.
    pub(crate) fn place_in_use() -> Option<Frame> {
        front(&windows(), None).map(|window| window.frame)
    }

    /// The app in front, or the one that was picked. Without the Accessibility permission
    /// this is the name of the app and nothing else.
    pub(crate) fn read(picked: Option<i32>) -> Result<SemanticTree> {
        let windows = windows();
        front(&windows, picked).map_or_else(|| Ok(SemanticTree::default()), |front| list(&windows, front, picked))
    }

    fn list(windows: &[Window], front: &Window, picked: Option<i32>) -> Result<SemanticTree> {
        let mut tree = SemanticTree { target_app: Some(front.app.clone()), ..Default::default() };
        let app = app(front.pid);
        // A menu can hang where this reading does not look, such as below a list of files.
        let menus = open_menus(windows, own()).into_iter().filter(|(pid, ..)| picked.is_none_or(|picked| picked == *pid));
        let mut roots: Vec<_> = menus.filter_map(menu_at).collect();
        roots.extend(attribute(&app, "AXFocusedWindow").or_else(|| attribute(&app, "AXMainWindow")));
        // Only the active app shows its menu bar.
        if is(&app, "AXFrontmost") {
            roots.extend(attribute(&app, "AXMenuBar"));
        }
        let asked = CFArray::from_CFTypes(&ASKED.map(CFString::from_static_string));
        let scale = crate::mac_input::screen()?.scale;
        // A slow app is read only in part, so that the order goes on.
        let started = Instant::now();
        let in_time = || started.elapsed() < MOST_TIME;
        let look = |element: &_, in_list| match in_time() {
            true => look(element, in_list, &asked).unwrap_or_default(),
            false => Node::default(),
        };
        let children = |element: &_, asked, most| if in_time() { children(element, asked, most) } else { Vec::new() };
        tree.elements = walk(roots, scale, look, children);
        Ok(tree)
    }

    /// The same right before a step, with what that meets: the list ends early, and it has nothing
    /// of an app that is not in front. An error: an app does not tell.
    pub(crate) fn look_now(picked: Option<i32>, places: &[(i32, i32)]) -> Result<SemanticTree> {
        let started = Instant::now();
        let windows = windows();
        let front = front(&windows, picked);
        let mut tree = front.map_or_else(|| Ok(SemanticTree::default()), |front| list(&windows, front, picked))?;
        if tree.elements.is_empty() && started.elapsed() >= MOST_TIME {
            bail!(NO_ANSWER);
        }
        let scale = crate::mac_input::screen()?.scale;
        let (mut names, mut met) = (Vec::new(), Vec::new());
        let mut meets = |owner: &Window, window: Option<CFType>, there: Option<(SemanticElement, bool)>| -> Result<()> {
            // Two windows of one app are two places. A sheet has no title, only the window behind it.
            let parts = std::iter::successors(window.clone(), |part| attribute(part, "AXParent")).take(5);
            let titles = parts.filter_map(|part| Some(attribute(&part, "AXTitle")?.downcast::<CFString>()?.to_string()));
            let titles = titles.filter(|title| !title.is_empty()).chain([owner.app.clone()]);
            names.push(titles.collect::<Vec<_>>().join(" - "));
            let (control, has_lines) = there.unzip();
            met.extend(control);
            // In a text of several lines Enter begins the next one.
            if let Some(window) = window.filter(|_| has_lines != Some(true)) {
                let button = control_of(ask(&window, "AXDefaultButton")?, scale)?;
                met.extend(button.map(|(button, _)| SemanticElement {
                    role: DEFAULT_BUTTON.into(),
                    bounds: Rect::default(),
                    focused: false,
                    ..button
                }));
            }
            Ok(())
        };
        for &(x, y) in places {
            let (left, top) = ((f64::from(x) + 0.5) / scale, (f64::from(y) + 0.5) / scale);
            // The menu bar is drawn by macOS and shows the menus of the app in front.
            let gets_it = || {
                let number = window_at((left, top));
                windows.iter().find(|window| window.number == number && window.app != "Window Server")
            };
            let owner = if picked.is_some() { front } else { gets_it().or(front) };
            // An app cannot ask itself.
            let Some(owner) = owner.filter(|owner| owner.pid != own()) else { continue };
            let part = element_at(&app(owner.pid), left, top)?;
            // A sheet has buttons of its own, and what is on it still names the window behind.
            let around = |part: &_| attribute(part, "AXTopLevelUIElement").or_else(|| attribute(part, "AXWindow"));
            let window = part.as_ref().and_then(around);
            let mut there = control_of(part, scale)?;
            if let Some((control, _)) = &mut there {
                if !control.bounds.contains(x, y) {
                    control.bounds = Rect { x, y, width: 1, height: 1 };
                }
                // What the list has there can lie below it.
                tree.elements.retain(|el| !el.bounds.contains(x, y));
            }
            meets(owner, window, there)?;
        }
        // While a menu is open, the keys choose one of its entries.
        let menu = open_menus(&windows, own()).iter().any(|(pid, ..)| picked.is_none_or(|picked| picked == *pid));
        if let Some(front) = front.filter(|_| places.is_empty() && !menu) {
            let app = app(front.pid);
            let window = ask(&app, "AXFocusedWindow")?.or_else(|| attribute(&app, "AXMainWindow"));
            let mut focused = control_of(ask(&app, "AXFocusedUIElement")?, scale)?;
            if let Some((control, _)) = &mut focused {
                tree.elements.retain(|el| !el.focused);
                control.focused = true;
            }
            meets(front, window, focused)?;
        }
        tree.elements.append(&mut met);
        if !names.is_empty() {
            tree.target_app = Some(names.join(" | "));
        }
        Ok(tree)
    }

    /// The control that this is a part of, as the words on a button are, and whether Enter only
    /// begins a new line there.
    fn control_of(mut part: Option<CFType>, scale: f64) -> Result<Option<(SemanticElement, bool)>> {
        let asked = CFArray::from_CFTypes(&ASKED.map(CFString::from_static_string));
        for _ in 0..8 {
            let Some(element) = part else { break };
            let node = look(&element, false, &asked)?;
            if let Some(control) = named(&node, false, scale) {
                return Ok(Some((control, node.role == "AXTextArea")));
            }
            part = ask(&element, "AXParent")?;
        }
        Ok(None)
    }

    /// Whether a click there goes to this app.
    pub(crate) fn takes_click(pid: i32, at: (f64, f64)) -> bool {
        lands_in(&windows(), window_at(at), pid, is_in_front(pid))
    }

    /// The window that macOS gives a click there to. One that lets clicks through is none, such
    /// as what this app shows over the whole screen. AppKit wants to be asked on the main thread.
    fn window_at((x, y): (f64, f64)) -> i64 {
        extern "C" fn answer(job: *mut c_void) {
            // SAFETY: the box handed over below; macOS runs this exactly once. A question to the
            // class itself, with the arguments and the answer that AppKit declares for it.
            unsafe {
                let (at, reply) = *Box::from_raw(job.cast::<(CGPoint, mpsc::Sender<isize>)>());
                let class = objc_getClass(c"NSWindow".as_ptr());
                let question = sel_registerName(c"windowNumberAtPoint:belowWindowWithWindowNumber:".as_ptr());
                let ask: extern "C" fn(*const c_void, *const c_void, CGPoint, isize) -> isize =
                    std::mem::transmute(objc_msgSend as *const c_void);
                let _ = reply.send(ask(class, question, at, 0));
            }
        }
        // AppKit counts from the lower edge of the main screen.
        let at = CGPoint::new(x, CGDisplay::main().bounds().size.height - y);
        let (reply, window) = mpsc::channel::<isize>();
        crate::mac_input::on_main_thread(Box::into_raw(Box::new((at, reply))).cast(), answer);
        window.recv_timeout(Duration::from_secs(2)).map_or(0, |number| number as i64)
    }

    /// The windows of this very app that would get a click there, or without a place anywhere.
    /// macOS learns a moment later what this app did to one of them, so each is asked itself, too.
    /// Returns the host windows and the browser windows separately so the latter stay in captures.
    pub(crate) fn own_windows(place: Option<(f64, f64)>) -> (Vec<i64>, Vec<i64>) {
        let at = place.map(|(x, y)| CGPoint::new(x, CGDisplay::main().bounds().size.height - y));
        let (mut found, mut apps) = (Vec::new(), Vec::new());
        crate::mac_input::on_main_thread_now(|| {
            let gets_it = place.map_or(0, window_at) as isize;
            // SAFETY: the messages have the arguments and the answers that AppKit declares for them.
            unsafe {
                let send = objc_msgSend as *const c_void;
                #[cfg(target_arch = "x86_64")]
                let send_for_place = objc_msgSend_stret as *const c_void;
                #[cfg(not(target_arch = "x86_64"))]
                let send_for_place = send;
                let get: extern "C" fn(*const c_void, *const c_void) -> *const c_void = std::mem::transmute(send);
                let count: extern "C" fn(*const c_void, *const c_void) -> isize = std::mem::transmute(send);
                let is: extern "C" fn(*const c_void, *const c_void) -> bool = std::mem::transmute(send);
                let nth: extern "C" fn(*const c_void, *const c_void, isize) -> *const c_void =
                    std::mem::transmute(send);
                let frame: extern "C" fn(*const c_void, *const c_void) -> CGRect =
                    std::mem::transmute(send_for_place);
                let app =
                    get(objc_getClass(c"NSApplication".as_ptr()), sel_registerName(c"sharedApplication".as_ptr()));
                let windows = get(app, sel_registerName(c"windows".as_ptr()));
                for index in 0..count(windows, sel_registerName(c"count".as_ptr())) {
                    let window = nth(windows, sel_registerName(c"objectAtIndex:".as_ptr()), index);
                    let number = count(window, sel_registerName(c"windowNumber".as_ptr()));
                    if crate::picked_app::counts_as_app(window as u64) {
                        apps.push(number as i64);
                        continue;
                    }
                    let takes_it = is(window, sel_registerName(c"isVisible".as_ptr()))
                        && !is(window, sel_registerName(c"ignoresMouseEvents".as_ptr()))
                        && at.is_none_or(|at| frame(window, sel_registerName(c"frame".as_ptr())).contains(&at));
                    if takes_it || (number > 0 && number == gets_it) {
                        found.push(number as i64);
                    }
                }
            }
        });
        (found, apps)
    }

    /// Lets the mouse through a window of this very app, or no longer. AppKit wants to be asked
    /// on the main thread, so it happens a moment later.
    pub(crate) fn let_through(window: i64, on: bool) {
        extern "C" fn change(job: *mut c_void) {
            // SAFETY: the box handed over below; macOS runs this exactly once. The messages have
            // the arguments and the answers that AppKit declares for them.
            unsafe {
                let (number, on) = *Box::from_raw(job.cast::<(isize, bool)>());
                let send = objc_msgSend as *const c_void;
                let shared: extern "C" fn(*const c_void, *const c_void) -> *const c_void = std::mem::transmute(send);
                let find: extern "C" fn(*const c_void, *const c_void, isize) -> *const c_void =
                    std::mem::transmute(send);
                let set: extern "C" fn(*const c_void, *const c_void, bool) = std::mem::transmute(send);
                let app =
                    shared(objc_getClass(c"NSApplication".as_ptr()), sel_registerName(c"sharedApplication".as_ptr()));
                let window = find(app, sel_registerName(c"windowWithWindowNumber:".as_ptr()), number);
                if !window.is_null() {
                    set(window, sel_registerName(c"setIgnoresMouseEvents:".as_ptr()), on);
                }
            }
        }
        crate::mac_input::on_main_thread(Box::into_raw(Box::new((window as isize, on))).cast(), change);
    }

    /// Whether the keys go to this app now.
    pub(crate) fn is_in_front(pid: i32) -> bool {
        is(&app(pid), "AXFrontmost") && !has_keyboard()
    }

    /// macOS spends a click on a window that is not in front on bringing it there, and the
    /// button under it is not pressed. So the window comes forward before the click. `through`:
    /// what this app has there lets the click through.
    pub(crate) fn bring_forward((x, y): (f64, f64), through: bool) -> Result<()> {
        let windows = windows();
        let apps = through.then(|| own_windows(None).1);
        let Some(under) = clicked(&windows, own(), x, y, apps.as_deref()) else { return Ok(()) };
        let app = app(under.pid);
        let window = element_at(&app, x, y).ok().flatten().and_then(|there| attribute(&there, "AXWindow"));
        window.iter().for_each(do_not_wait_long_for);
        if let Some(window) = window.filter(|window| !is(window, "AXMain")) {
            switch_on(&window, "AXMain");
            let raise = CFString::from_static_string("AXRaise");
            // SAFETY: an action of the window, without anything to release.
            unsafe { AXUIElementPerformAction(window.as_CFTypeRef(), raise.as_concrete_TypeRef()) };
        }
        // A panel may belong to an app that never comes to the front, and takes the click anyway.
        if !activate(under.pid) && under.layer == 0 {
            bail!("{} did not come to the front, so nothing was clicked.", under.app);
        }
        Ok(())
    }

    /// Whether keys go to this app now.
    pub(crate) fn has_keyboard() -> bool {
        is(&app(own()), "AXFrontmost")
    }

    /// Keys go to the active app. That is this one when the order was typed in its own window,
    /// and then the one behind it comes forward first.
    pub(crate) fn hand_over_keyboard() -> Result<()> {
        if !has_keyboard() {
            return Ok(());
        }
        let windows = windows();
        let next = behind(&windows, own()).context("No other app is open, so nothing was typed.")?;
        if !activate(next.pid) {
            bail!("{} did not come to the front, so nothing was typed.", next.app);
        }
        Ok(())
    }

    /// Brings the app to the front. False when it did not get there. An app that hangs cannot
    /// tell, so there its window has to be the top one.
    pub(crate) fn activate(pid: i32) -> bool {
        let app = app(pid);
        let answer = || attribute(&app, "AXFrontmost").and_then(|value| value.downcast::<CFBoolean>()).map(bool::from);
        // The app that was in front until now still says so for a moment after this one took over.
        let there = |told| told == Some(true) && !has_keyboard();
        if there(answer()) {
            return true;
        }
        switch_on(&app, "AXFrontmost");
        let started = Instant::now();
        loop {
            let told = answer();
            if there(told) {
                return true;
            }
            if started.elapsed() > Duration::from_millis(500) {
                let on_top = || in_front(&windows(), own()).is_some_and(|front| front.pid == pid);
                return told.is_none() && !has_keyboard() && on_top();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Nothing there is an answer as well. An error: the app is busy, hangs or has ended.
    fn answered(code: i32) -> Result<()> {
        const CANNOT_COMPLETE: i32 = -25204;
        if code == CANNOT_COMPLETE {
            bail!(NO_ANSWER);
        }
        Ok(())
    }

    fn element_at(app: &CFType, x: f64, y: f64) -> Result<Option<CFType>> {
        let mut there = ptr::null();
        // SAFETY: an element that is not null is ours to release.
        let there = unsafe {
            answered(AXUIElementCopyElementAtPosition(app.as_CFTypeRef(), x as f32, y as f32, &mut there))?;
            (!there.is_null()).then(|| CFType::wrap_under_create_rule(there))
        };
        there.iter().for_each(do_not_wait_long_for);
        Ok(there)
    }

    /// The menu to which the entry at this place belongs.
    fn menu_at((pid, x, y): (i32, f64, f64)) -> Option<CFType> {
        let mut element = element_at(&app(pid), x, y).ok()??;
        for _ in 0..3 {
            if attribute(&element, "AXRole")?.downcast::<CFString>()? == "AXMenu" {
                return Some(element);
            }
            element = attribute(&element, "AXParent")?;
        }
        None
    }

    /// Every window on the screen, the top one first. This needs no permission.
    pub(crate) fn windows() -> Vec<Window> {
        let list = copy_window_info(kCGWindowListOptionOnScreenOnly, kCGNullWindowID);
        let window = |entry: *const c_void| {
            // SAFETY: every entry is a dictionary with texts as keys; macOS defines the keys.
            let (entry, [name, pid, app, layer, place]) = unsafe {
                let entry = CFDictionary::<CFString, CFType>::wrap_under_get_rule(entry as CFDictionaryRef);
                (entry, [kCGWindowNumber, kCGWindowOwnerPID, kCGWindowOwnerName, kCGWindowLayer, kCGWindowBounds])
            };
            let number = |key| entry.find(key)?.downcast::<CFNumber>()?.to_i64();
            let place = CGRect::from_dict_representation(&entry.find(place)?.downcast::<CFDictionary>()?)?;
            Some(Window {
                number: number(name)?,
                pid: number(pid)? as i32,
                app: entry.find(app)?.downcast::<CFString>()?.to_string(),
                layer: number(layer)?,
                frame: [place.origin.x, place.origin.y, place.size.width, place.size.height],
            })
        };
        list.iter().flat_map(|list| list.iter()).filter_map(|entry| window(*entry)).collect()
    }

    fn own() -> i32 {
        std::process::id() as i32
    }

    fn app(pid: i32) -> CFType {
        // SAFETY: gives an element that is ours to release, for any process number.
        let app = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid)) };
        do_not_wait_long_for(&app);
        app
    }

    fn is(element: &CFType, name: &'static str) -> bool {
        is_on(attribute(element, name))
    }

    fn is_on(value: Option<CFType>) -> bool {
        value.and_then(|value| value.downcast::<CFBoolean>()).is_some_and(bool::from)
    }

    fn switch_on(element: &CFType, name: &'static str) {
        let (name, on) = (CFString::from_static_string(name), CFBoolean::true_value());
        // SAFETY: macOS keeps neither the name nor the value.
        unsafe {
            AXUIElementSetAttributeValue(element.as_CFTypeRef(), name.as_concrete_TypeRef(), on.as_CFTypeRef())
        };
    }

    /// An app that hangs must not hold up the order. macOS itself would wait six seconds.
    fn do_not_wait_long_for(element: &CFType) {
        // SAFETY: a setting of this element here, nothing is asked of the app.
        unsafe { AXUIElementSetMessagingTimeout(element.as_CFTypeRef(), 0.1) };
    }

    fn attribute(element: &CFType, name: &'static str) -> Option<CFType> {
        ask(element, name).ok().flatten()
    }

    fn ask(element: &CFType, name: &'static str) -> Result<Option<CFType>> {
        do_not_wait_long_for(element);
        let (name, mut value) = (CFString::from_static_string(name), ptr::null());
        // SAFETY: a value that is not null is ours to release.
        unsafe {
            answered(AXUIElementCopyAttributeValue(element.as_CFTypeRef(), name.as_concrete_TypeRef(), &mut value))?;
            Ok((!value.is_null()).then(|| CFType::wrap_under_create_rule(value)))
        }
    }

    const ASKED: [&str; 9] = [
        "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXPlaceholderValue", "AXEnabled", "AXFocused", "AXPosition",
        "AXSize",
    ];

    /// Asks for everything in one go. For what an element does not have, macOS puts an error
    /// in its place, which is of another type and so counts as missing.
    fn look(element: &CFType, in_list: bool, asked: &CFArray<CFString>) -> Result<Node> {
        do_not_wait_long_for(element);
        let (names, mut told) = (asked.as_concrete_TypeRef(), ptr::null());
        // SAFETY: a list that is not null is ours to release.
        let told = unsafe {
            answered(AXUIElementCopyMultipleAttributeValues(element.as_CFTypeRef(), names, 0, &mut told))?;
            if told.is_null() {
                return Ok(Node::default());
            }
            CFArray::<CFType>::wrap_under_create_rule(told)
        };
        let text = |i| Some(told.get(i)?.downcast::<CFString>()?.to_string());
        let flag = |i| Some(bool::from(told.get(i)?.downcast::<CFBoolean>()?));
        // Kind 1 is a place, kind 2 a size. Both are two numbers of 64 bits.
        let pair = |i, kind| {
            let mut pair = [0.0f64; 2];
            if let Some(value) = told.get(i) {
                // SAFETY: only for a value of this type; it fills in `pair` or leaves it.
                unsafe {
                    if value.type_of() == AXValueGetTypeID() {
                        AXValueGetValue(value.as_CFTypeRef(), kind, pair.as_mut_ptr().cast());
                    }
                }
            }
            pair
        };
        let ([left, top], [width, height]) = (pair(7, 1), pair(8, 2));
        let mut node = Node {
            role: text(0).unwrap_or_default(),
            subrole: text(1).unwrap_or_default(),
            title: text(2).unwrap_or_default(),
            description: text(3).unwrap_or_default(),
            placeholder: text(4).unwrap_or_default(),
            value: String::new(),
            enabled: flag(5).unwrap_or(true),
            focused: flag(6).unwrap_or(false),
            frame: [left, top, width, height],
        };
        let names_an_entry = match node.role.as_str() {
            "AXStaticText" => in_list,
            "AXTextField" => in_list && !node.focused && node.subrole != "AXSecureTextField",
            _ => false,
        };
        if names_an_entry {
            let value = attribute(element, "AXValue").and_then(|value| value.downcast::<CFString>());
            node.value = value.map(|value| value.to_string()).unwrap_or_default();
        }
        Ok(node)
    }

    fn children(element: &CFType, asked: &'static str, most: usize) -> Vec<CFType> {
        let ask = |name| {
            let (name, most, mut children) = (CFString::from_static_string(name), most as isize, ptr::null());
            // SAFETY: a list that is not null is ours to release.
            unsafe {
                AXUIElementCopyAttributeValues(element.as_CFTypeRef(), name.as_concrete_TypeRef(), 0, most, &mut children);
                (!children.is_null()).then(|| CFArray::<CFType>::wrap_under_create_rule(children))
            }
        };
        // Not every list tells which of its entries are in sight.
        let children = ask(asked).or_else(|| if asked == "AXChildren" { None } else { ask("AXChildren") });
        children.iter().flat_map(|children| children.iter()).map(|child| child.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An element with its children, as an app would show them.
    #[derive(Clone, Default)]
    struct Shown {
        node: Node,
        children: Vec<Shown>,
    }

    fn shown(role: &str, title: &str, frame: Frame, children: Vec<Shown>) -> Shown {
        let node = Node { role: role.into(), title: title.into(), enabled: true, frame, ..Node::default() };
        Shown { node, children }
    }

    fn read(roots: Vec<Shown>, scale: f64) -> Vec<SemanticElement> {
        walk(
            roots,
            scale,
            |shown, in_list| Node {
                value: if in_list { shown.node.value.clone() } else { String::new() },
                ..shown.node.clone()
            },
            |shown, _, most| shown.children.iter().take(most).cloned().collect(),
        )
    }

    fn names(roots: Vec<Shown>) -> Vec<(String, String)> {
        read(roots, 1.0).into_iter().map(|e| (e.role, e.label)).collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected.iter().map(|(role, label)| (role.to_string(), label.to_string())).collect()
    }

    const PLACE: Frame = [10.0, 10.0, 80.0, 20.0];

    #[test]
    fn everything_that_can_be_clicked_is_named_and_nothing_else() {
        let node = |role: &str, subrole: &str, title: &str, description: &str, placeholder: &str| {
            let mut shown = shown(role, title, PLACE, vec![]);
            shown.node.subrole = subrole.into();
            shown.node.description = description.into();
            shown.node.placeholder = placeholder.into();
            shown
        };
        let window = shown(
            "AXWindow",
            "Letter",
            [0.0, 0.0, 800.0, 600.0],
            vec![
                node("AXButton", "", "Save draft", "", ""),
                node("AXButton", "", " ", "New Tab", ""),
                node("AXButton", "AXCloseButton", "", "", ""),
                node("AXMenuButton", "", "", "Tab Group picker", ""),
                node("AXLink", "", "Read the manual", "", ""),
                node("AXCheckBox", "", "Remember me", "", ""),
                node("AXRadioButton", "", "Yearly", "", ""),
                node("AXRadioButton", "AXTabButton", "Start Page", "", ""),
                node("AXPopUpButton", "", "Colour", "", ""),
                node("AXTextField", "", "", "", "Search here"),
                node("AXTextArea", "", "", "", ""),
                node("AXStaticText", "", "Only text", "", ""),
                node("AXImage", "", "Only a picture", "", ""),
            ],
        );
        let menu_bar = shown("AXMenuBar", "", PLACE, vec![node("AXMenuBarItem", "", "File", "", "")]);
        assert_eq!(
            names(vec![window, menu_bar]),
            pairs(&[
                ("button", "Save draft"),
                ("button", "New Tab"),
                ("button", "Tab Group picker"),
                ("link", "Read the manual"),
                ("checkbox", "Remember me"),
                ("radio", "Yearly"),
                ("tab", "Start Page"),
                ("combobox", "Colour"),
                ("field", "Search here"),
                ("field", ""),
                ("menuitem", "File"),
            ])
        );
    }

    #[test]
    fn a_list_entry_is_named_by_its_first_text() {
        let text = |role: &str, value: &str| {
            let mut shown = shown(role, "", PLACE, vec![]);
            shown.node.value = value.into();
            shown
        };
        let cell = |entry| shown("AXCell", "", PLACE, vec![entry]);
        let row = |cells| shown("AXRow", "", PLACE, cells);
        let table = shown(
            "AXTable",
            "",
            PLACE,
            vec![
                row(vec![cell(text("AXTextField", "letter.txt")), cell(text("AXStaticText", "Yesterday, 16:04"))]),
                row(vec![cell(text("AXStaticText", "Documents")), cell(shown("AXButton", "Share", PLACE, vec![]))]),
            ],
        );
        let icons = shown("AXList", "", PLACE, vec![shown("AXImage", "photo.png", PLACE, vec![])]);
        assert_eq!(
            names(vec![table, icons]),
            pairs(&[("listitem", "photo.png"), ("listitem", "letter.txt"), ("listitem", "Documents"), ("button", "Share")])
        );
    }

    #[test]
    fn a_password_field_is_marked_and_tells_nothing_of_its_content() {
        for around in ["AXGroup", "AXRow"] {
            let mut field = shown("AXTextField", "hunter2", PLACE, vec![]);
            field.node.subrole = "AXSecureTextField".into();
            field.node.value = "hunter2".into();
            let found = read(vec![shown(around, "", PLACE, vec![field])], 1.0);
            let [field] = &found[..] else { panic!("{found:?}") };
            assert!(field.sensitive);
            assert_eq!((field.role.as_str(), field.label.as_str()), ("field", "Password field"));
            assert_eq!(field.value_preview, None);
        }
    }

    #[test]
    fn what_is_in_a_field_is_never_told_and_a_link_only_once() {
        // Safari shows the content of a field and the words of a link as texts of their own.
        let with_text = |role: &str, title: &str, text: &str| {
            let mut content = shown("AXStaticText", "", PLACE, vec![]);
            content.node.value = text.into();
            shown(role, title, PLACE, vec![shown("AXGroup", "", PLACE, vec![content])])
        };
        let list = |entries| shown("AXList", "", PLACE, entries);
        let entries = vec![
            with_text("AXTextArea", "Notes", "my secret plan"),
            with_text("AXLink", "Read the manual", "Read the manual"),
            with_text("AXButton", "Save", "Save"),
        ];
        assert_eq!(
            names(vec![list(entries)]),
            pairs(&[("field", "Notes"), ("link", "Read the manual"), ("button", "Save")])
        );
        let page = shown("AXWebArea", "", PLACE, vec![list(vec![with_text("AXTextField", "", "my other secret")])]);
        assert_eq!(names(vec![page]), pairs(&[("field", "")]));
    }

    #[test]
    fn a_menu_is_found_wherever_it_hangs() {
        // TextEdit hangs its right-click menu into the text, beside what is written there.
        for opened_by in ["AXTextArea", "AXTextField", "AXLink", "AXButton"] {
            let mut written = shown("AXStaticText", "", PLACE, vec![]);
            written.node.value = "my secret plan".into();
            let menu = shown("AXMenu", "", [10.0, 10.0, 80.0, 90.0], vec![shown("AXMenuItem", "Paste", PLACE, vec![])]);
            let list = shown("AXList", "", PLACE, vec![shown(opened_by, "Notes", PLACE, vec![written, menu])]);
            assert_eq!(names(vec![list]), pairs(&[("menuitem", "Paste")]), "{opened_by}");
        }
    }

    #[test]
    fn places_are_told_in_the_pixels_that_commands_use() {
        let mut button = shown("AXButton", "Save", [100.5, 40.0, 81.0, 30.0], vec![]);
        button.node.enabled = false;
        button.node.focused = true;
        let speck = shown("AXButton", "Speck", [0.0, 0.0, 2.0, 30.0], vec![]);
        let found = read(vec![speck, button], 2.0);
        let [button] = &found[..] else { panic!("{found:?}") };
        assert_eq!((button.bounds.x, button.bounds.y, button.bounds.width, button.bounds.height), (201, 80, 162, 60));
        assert_eq!((button.ref_id, button.enabled, button.focused), (1, false, true));
    }

    #[test]
    fn only_what_is_in_sight_is_named() {
        let button = |title, top| shown("AXButton", title, [20.0, top, 60.0, 20.0], vec![]);
        let page = shown(
            "AXScrollArea",
            "",
            [0.0, 100.0, 400.0, 300.0],
            vec![shown(
                "AXWebArea",
                "",
                [0.0, -500.0, 400.0, 3000.0],
                vec![
                    button("Scrolled away", 80.0),
                    button("In sight", 120.0),
                    button("Far below", 2000.0),
                    // A popover reaches over the edge of the page.
                    shown("AXPopover", "", [0.0, 390.0, 100.0, 90.0], vec![button("Copy link", 450.0)]),
                ],
            )],
        );
        let closed = shown("AXMenu", "", [0.0, 768.0, 0.0, 0.0], vec![shown("AXMenuItem", "Quit", PLACE, vec![])]);
        let window = shown("AXWindow", "", [0.0, 50.0, 400.0, 350.0], vec![page, button("Out of the window", 700.0)]);
        assert_eq!(names(vec![window, closed]), pairs(&[("button", "In sight"), ("button", "Copy link")]));
    }

    #[test]
    fn of_what_is_partly_in_sight_the_visible_part_is_told() {
        // The text of a long letter reaches far below its window. The middle of it is no place to click.
        let letter = shown("AXTextArea", "Letter", [100.0, 80.0, 600.0, 4000.0], vec![]);
        let scrolled = shown("AXScrollArea", "", [100.0, 100.0, 600.0, 400.0], vec![letter]);
        let found = read(vec![shown("AXWindow", "", [100.0, 50.0, 600.0, 450.0], vec![scrolled])], 2.0);
        let [letter] = &found[..] else { panic!("{found:?}") };
        assert_eq!((letter.bounds.x, letter.bounds.y, letter.bounds.width, letter.bounds.height), (200, 200, 1200, 800));
    }

    #[test]
    fn a_menu_entry_that_needs_a_held_key_is_not_named() {
        // macOS lists it on the line of the entry that is shown. A click would hit that one.
        let entry = |title, top| shown("AXMenuItem", title, [99.0, top, 385.0, 24.0], vec![]);
        let entries = vec![entry("Close Tab", 263.0), entry("Close Other Tabs", 263.0), entry("Print", 488.0)];
        let menu = shown("AXMenu", "", [99.0, 30.0, 385.0, 487.0], entries);
        assert_eq!(names(vec![menu]), pairs(&[("menuitem", "Close Tab"), ("menuitem", "Print")]));
    }

    #[test]
    fn while_a_menu_is_open_only_its_entries_and_the_menu_bar_are_named() {
        // macOS spends any other click on closing the menu.
        let entry = |role: &str, title: &str, left, children| shown(role, title, [left, 40.0, 60.0, 24.0], children);
        let desk = |menu_size: f64| {
            let menu = shown(
                "AXMenu",
                "",
                [0.0, 30.0, menu_size, menu_size],
                vec![entry("AXMenuItem", "New Window", 0.0, vec![])],
            );
            vec![
                shown("AXWindow", "", [0.0, 0.0, 800.0, 600.0], vec![entry("AXButton", "Save draft", 200.0, vec![])]),
                shown("AXMenuBar", "", PLACE, vec![entry("AXMenuBarItem", "File", 100.0, vec![menu])]),
            ]
        };
        assert_eq!(names(desk(0.0)), pairs(&[("button", "Save draft"), ("menuitem", "File")]));
        let found = read(desk(300.0), 1.0);
        let told: Vec<_> = found.iter().map(|e| (e.ref_id, e.label.as_str())).collect();
        assert_eq!(told, [(1, "File"), (2, "New Window")]);
    }

    #[test]
    fn keys_go_to_the_app_behind_and_on_an_empty_desktop_to_the_finder() {
        let desktop = [window(MINI, 0, SCREEN), window(1, 20, SCREEN), window(9, -2147483603, SCREEN)];
        assert_eq!(behind(&desktop, MINI).map(|window| window.pid), Some(9));
        let safari = window(7, 0, SCREEN);
        let [mini, dock, finder] = desktop;
        assert_eq!(behind(&[mini, dock, safari, finder], MINI).map(|window| window.pid), Some(7));
    }

    #[test]
    fn a_menu_on_a_web_page_hides_nothing_else() {
        // A page can call its own list of links a menu. A click beside that is an ordinary click.
        let menu = || shown("AXMenu", "", [10.0, 10.0, 80.0, 90.0], vec![shown("AXMenuItem", "Products", PLACE, vec![])]);
        let page = || {
            let buy = shown("AXButton", "Buy", [200.0, 10.0, 80.0, 20.0], vec![]);
            shown("AXWindow", "", SCREEN, vec![shown("AXWebArea", "", SCREEN, vec![menu(), buy])])
        };
        assert_eq!(names(vec![page()]), pairs(&[("button", "Buy"), ("menuitem", "Products")]));
        let copy = shown("AXMenuItem", "Copy", [300.0, 10.0, 80.0, 20.0], vec![]);
        let opened = shown("AXMenu", "", [300.0, 10.0, 80.0, 90.0], vec![copy]);
        assert_eq!(names(vec![opened, page()]), pairs(&[("menuitem", "Copy")]), "a click closes the open menu");
    }

    #[test]
    fn a_password_field_is_told_while_a_menu_is_open_too() {
        // Pictures of the screen are blacked out where it says so.
        let mut secret = shown("AXTextField", "", PLACE, vec![]);
        secret.node.subrole = "AXSecureTextField".into();
        let menu = shown("AXMenu", "", [10.0, 10.0, 80.0, 90.0], vec![shown("AXMenuItem", "Paste", PLACE, vec![])]);
        let window = shown("AXWindow", "", SCREEN, vec![secret, shown("AXButton", "Sign in", PLACE, vec![])]);
        let found = read(vec![menu, window], 1.0);
        let told: Vec<_> = found.iter().map(|e| (e.label.as_str(), e.sensitive)).collect();
        assert_eq!(told, [("Paste", false), ("Password field", true)]);
    }

    #[test]
    fn of_a_menu_longer_than_the_screen_only_the_visible_entries_are_named() {
        // A hundred countries, as a real Mac shows them. An arrow covers the last line that
        // would fit, and the first one as well when the list starts in the middle.
        let countries = |frame: Frame, first: f64| {
            let place = |i| [95.0, first + 22.0 * f64::from(i - 1), 147.0, 22.0];
            let entry = |i: i32| shown("AXMenuItem", &i.to_string(), place(i), vec![]);
            let found = names(vec![shown("AXMenu", "", frame, (1..=100).map(entry).collect())]);
            [found.first(), found.last()].map(|entry| entry.map(|(_, label)| label.clone()).unwrap_or_default())
        };
        assert_eq!(countries([95.0, 210.0, 147.0, 494.0], 215.0), ["1", "21"]);
        assert_eq!(countries([95.0, 6.0, 147.0, 698.0], -1083.0), ["52", "80"]);
    }

    #[test]
    fn a_text_field_in_a_list_names_its_entry_until_someone_writes_in_it() {
        // The Finder shows the name of a file as such a field.
        let file = |writing| {
            let mut name = shown("AXTextField", "", PLACE, vec![]);
            name.node.value = "letter.txt".into();
            name.node.focused = writing;
            names(vec![shown("AXRow", "", PLACE, vec![shown("AXCell", "", PLACE, vec![name])])])
        };
        assert_eq!(file(false), pairs(&[("listitem", "letter.txt")]));
        assert_eq!(file(true), pairs(&[("field", "")]));
    }

    #[test]
    fn a_name_is_one_line_with_plain_spaces() {
        // The Finder writes a space that does not break between these two words.
        let entry = shown("AXButton", " iCloud\u{a0}Drive\n (off)", PLACE, vec![]);
        assert_eq!(names(vec![entry]), pairs(&[("button", "iCloud Drive (off)")]));
    }

    #[test]
    fn an_app_with_endless_buttons_is_read_only_in_part() {
        let next = || shown("AXButton", "Next", PLACE, vec![]);
        let bar = || shown("AXGroup", "", PLACE, vec![next(); 100]);
        assert_eq!(names(vec![shown("AXWindow", "", PLACE, vec![bar(); 5])]).len(), 60);
        let label = "é".repeat(200);
        assert_eq!(names(vec![shown("AXButton", &label, PLACE, vec![])])[0].1, "é".repeat(80));
    }

    const MINI: i32 = 1;
    const SAFARI: i32 = 2;
    const TEXTEDIT: i32 = 3;
    const SCREEN: Frame = [0.0, 0.0, 1024.0, 768.0];

    fn window(pid: i32, layer: i64, frame: Frame) -> Window {
        Window { number: 0, pid, app: format!("app {pid}"), layer, frame }
    }

    /// As on a real Mac: the Notification Center and the Dock lie over everything.
    fn desk(top: Vec<Window>) -> Vec<Window> {
        let mut windows = vec![window(90, 21, SCREEN), window(91, 20, SCREEN)];
        windows.extend(top);
        windows.push(window(TEXTEDIT, 0, [180.0, 435.0, 420.0, 180.0]));
        windows.push(window(SAFARI, 0, [0.0, 30.0, 1024.0, 678.0]));
        windows.push(window(92, -2147483603, SCREEN));
        windows
    }

    #[test]
    fn the_app_in_front_is_the_one_with_the_top_window_and_never_this_one() {
        let name = |windows: &[Window]| in_front(windows, MINI).map(|window| window.app.clone());
        assert_eq!(name(&desk(vec![])), Some("app 3".into()));
        assert_eq!(name(&desk(vec![window(MINI, 3, SCREEN), window(MINI, 0, SCREEN)])), Some("app 3".into()));
        assert_eq!(name(&[window(92, -2147483603, SCREEN)]), None);
    }

    #[test]
    fn an_open_menu_is_looked_for_where_its_window_is() {
        // Also that of another app in the menu bar. This app cannot ask itself.
        let menu = |pid| window(pid, 101, [337.0, 302.0, 231.0, 402.0]);
        assert_eq!(open_menus(&desk(vec![menu(SAFARI), menu(MINI)]), MINI), [(SAFARI, 452.5, 503.0)]);
        assert_eq!(open_menus(&desk(vec![]), MINI), []);
    }

    #[test]
    fn a_floating_browser_keeps_the_app_below_it_from_coming_forward() {
        let browser = Window { number: 42, ..window(MINI, 3, SCREEN) };
        let windows = desk(vec![window(MINI, 0, SCREEN), browser]);
        let to = |apps: &[i64]| clicked(&windows, MINI, 300.0, 500.0, Some(apps)).map(|window| window.pid);
        assert_eq!(to(&[]), Some(TEXTEDIT));
        assert_eq!(to(&[42]), None);
    }

    #[test]
    fn a_click_goes_to_the_app_whose_window_is_seen_there() {
        let to = |top, x, y| clicked(&desk(top), MINI, x, y, None).map(|window| window.pid);
        assert_eq!(to(vec![], 300.0, 500.0), Some(TEXTEDIT));
        assert_eq!(to(vec![], 81.0, 290.0), Some(SAFARI));
        assert_eq!(to(vec![window(SAFARI, 3, [200.0, 450.0, 200.0, 100.0])], 300.0, 500.0), Some(SAFARI));
        assert_eq!(to(vec![], 81.0, 740.0), None);
        // An open menu closes as soon as another app comes forward.
        assert_eq!(to(vec![window(SAFARI, 101, [250.0, 440.0, 200.0, 300.0])], 300.0, 500.0), None);
        assert_eq!(to(vec![window(SAFARI, 101, [250.0, 440.0, 200.0, 300.0])], 81.0, 290.0), Some(SAFARI));
        // The menu bar takes a click whatever is in front, also where a window reaches under it.
        let under_the_bar = vec![window(93, 24, [0.0, 0.0, 1024.0, 30.0]), window(SAFARI, 0, SCREEN)];
        assert_eq!(to(under_the_bar, 300.0, 10.0), None);
        // The pointer is a window as well, the top one, and often already there.
        assert_eq!(to(vec![window(94, 2147483630, [295.0, 495.0, 28.0, 40.0])], 300.0, 500.0), Some(TEXTEDIT));
        // What this app draws over the screen lets clicks through. Its own window does not.
        assert_eq!(to(vec![window(MINI, 3, SCREEN)], 300.0, 500.0), Some(TEXTEDIT));
        assert_eq!(to(vec![window(MINI, 0, [100.0, 400.0, 400.0, 300.0])], 300.0, 500.0), None);
    }

    #[test]
    fn a_click_lands_in_the_picked_app_only_on_its_windows_and_its_menu_bar() {
        const FINDER: i32 = 92;
        let numbered = |(number, pid, layer)| Window { number, ..window(pid, layer, SCREEN) };
        let mut windows = [
            (31, 93, 24),
            (40, FINDER, 101),
            (41, FINDER, 0),
            (42, SAFARI, 0),
            (43, MINI, 3),
            (44, SAFARI, 24),
            (14, FINDER, -2147483603),
        ]
        .map(numbered);
        windows[0].app = "Window Server".into();
        for (number, in_front, expected) in [
            (40, false, true),
            (41, false, true),
            (42, true, false),
            (43, true, false),
            (44, true, false),
            // The icons on the desktop are no window that anyone picks.
            (14, true, false),
            // The menu bar shows the menus of the app in front.
            (31, true, true),
            (31, false, false),
            (99, true, false),
        ] {
            assert_eq!(lands_in(&windows, number, FINDER, in_front), expected, "window {number}");
        }
    }
}
