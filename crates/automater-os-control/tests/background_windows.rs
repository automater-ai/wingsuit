// SPDX-License-Identifier: Apache-2.0
//! Background, and Drive in one app that the person picked or on the whole screen without this
//! very program, against the real windows of another one.
//!
//! These tests open windows and take the front, so they run on a test machine only:
//! `cargo test -p automater-os-control --test background_windows -- --ignored --test-threads=1`
#![cfg(windows)]

use automater_os_control::{
    process_identity, BackgroundApp, LocalDesktopTarget, NativePlatformDriver, PlatformDriver, RawFrame,
};
use automater_std::{err::Result, runtime::block_on};
use automater_wingsuit_core::{
    ActionResult, CaptureScope, Command, ExecutionMode, MouseButton, SemanticElement, SemanticTree,
    VerifiedCommand, WingsuitSeatArbiter, WingsuitTarget,
};
use std::{
    os::windows::process::CommandExt,
    process::Child,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};
use windows::{
    core::{w, BOOL, HSTRING, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_NCRENDERING_ENABLED},
            Gdi::{
                CreateRectRgn, CreateSolidBrush, GetWindowRgn, GetWindowRgnBox, InvalidateRect, MonitorFromPoint,
                MONITOR_DEFAULTTOPRIMARY, RGN_ERROR,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                InitCommonControlsEx, BST_CHECKED, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_TAB_CLASSES,
                INITCOMMONCONTROLSEX, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_INSERTITEMW, LVN_ITEMCHANGED, LVS_LIST,
                NMHDR, NMLISTVIEW, TBBUTTON, TBSTATE_ENABLED, TBSTYLE_LIST, TB_ADDBUTTONSW, TB_BUTTONSTRUCTSIZE,
                TCIF_TEXT, TCITEMW, TCM_GETCURSEL, TCM_GETITEMW, TCM_INSERTITEMW, TCN_SELCHANGE,
            },
            HiDpi::{
                GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                MDT_EFFECTIVE_DPI,
            },
            Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_F24},
            WindowsAndMessaging::*,
        },
    },
};

// Keep the fixture UI visible without opening an extra console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const HOST: &str = "AUTOMATER_BACKGROUND_TEST_APP";
const SAVE: i32 = 1;
const REMEMBER: i32 = 2;
const RED: i32 = 4;
const NAME: i32 = 5;
const CITY: i32 = 6;
const LOCKED: i32 = 7;
const SECRET: i32 = 8;
const LONG: i32 = 9;
const LIST: i32 = 10;
const TABS: i32 = 11;
const ROWS: i32 = 13;
const ASK: i32 = 14;
const INSIDE: i32 = 15;
const STATUS: i32 = 99;
/// Sent to the app under test: be busy for so many milliseconds.
const BE_BUSY: u32 = WM_APP;
/// Sent to the app under test: come to the front, as if the person had clicked on it.
const BE_USED: u32 = WM_APP + 1;
/// Sent to the app under test: go away as soon as somebody asks what is in this window.
const BE_SHY: u32 = WM_APP + 2;
/// Sent to the app under test: let nobody take a picture of this window.
const BE_SECRET: u32 = WM_APP + 3;

// The colours of the app and of the window over it.
const GREY: u32 = 0xd0d0d0;
const PINK: u32 = 0xff00ff;

/// Fixture kind for the Win32 helper launched via `itself()` (no console host).
const KIND: &str = "AUTOMATER_BACKGROUND_TEST_KIND";
const KIND_FORMS: &str = "forms";
const KIND_WPF: &str = "wpf";
const KIND_NO_FRAME: &str = "no_frame";

/// Menu / control ids used by the forms and wpf fixture windows.
const DO_IT: i32 = 100;
const TWIN_A: i32 = 101;
const TWIN_B: i32 = 102;
const HANG: i32 = 110;
const BUSY: i32 = 111;
const ROW_LIST: i32 = 112;
const ROLL: i32 = 113;
const FORMS_ASK: i32 = 120;
const FORMS_LARGE: i32 = 121;
const FORMS_LIST: i32 = 122;
const FORMS_TABS: i32 = 123;
/// Posted after Hang is pressed so Invoke can return before the UI thread sleeps.
const BE_HANG: u32 = WM_APP + 4;

/// A page in a browser. Its title tells what the page itself noticed.
const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>TITLE</title>
<button id="Send">Send</button> <label>Name <input id="Name"></label>
<label>Milk <input id="Milk" type="checkbox"></label>
<div id="Story" contenteditable role="textbox" aria-label="Story">&nbsp;</div>
<div id="Letter" contenteditable role="textbox" aria-label="Letter"><p><br></p></div>
<label>Once <input id="Once"></label>
<div id="Shown" role="group" aria-label="Shown" tabindex="0" style="height: 80px; overflow: auto"><p style="height: 3000px">Text</div>
<div id="Hidden" role="group" aria-label="Hidden" tabindex="0" style="position: absolute; left: -3000px; top: 0; width: 600px; height: 450px; overflow: auto"><p style="height: 3000px">Text</div>
<script>
document.getElementById("Story").textContent = "";
document.addEventListener("click", event => {
    document.title += ` [${event.target.id}]`;
    if (event.target.id == "Milk") event.target.remove();
});
document.addEventListener("input", event => {
    document.title += ` [${event.target.id}=${event.target.value}]`;
    if (event.target.id == "Once") event.target.remove();
});
document.addEventListener("scroll", event => document.title += ` [${event.target.id} moved]`, true);
</script>"#;

/// The other program. The harness starts this very file a second time with `HOST` set.
#[test]
#[ignore = "helper: the app that the other tests act on"]
fn app_under_test() {
    let Ok(title) = std::env::var(HOST) else { return };
    let kind = std::env::var(KIND).unwrap_or_default();
    unsafe {
        let classes = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_LISTVIEW_CLASSES | ICC_TAB_CLASSES,
        };
        assert!(InitCommonControlsEx(&classes).as_bool());
        match kind.as_str() {
            KIND_FORMS => forms_app(&title),
            KIND_WPF => wpf_app(&title),
            KIND_NO_FRAME => no_frame_app(&title),
            _ => default_app(&title),
        }
    }
}

unsafe fn child(
    app: HWND, class: PCWSTR, text: &str, style: u32, id: i32, (x, y, w, h): (i32, i32, i32, i32),
) -> HWND {
    CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        &HSTRING::from(text),
        WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
        x, y, w, h,
        Some(app),
        Some(HMENU(id as usize as *mut _)),
        None,
        None,
    )
    .unwrap()
}

unsafe fn default_app(title: &str) {
    let app = window(w!("AutomaterBackgroundApp"), title, Some(app_proc), GREY, 60, 60, 620, 620);
    let (button, edit, label) = (w!("BUTTON"), w!("EDIT"), w!("STATIC"));
    let border = WS_BORDER.0;
    child(app, button, "Save it", BS_PUSHBUTTON as u32, SAVE, (10, 40, 120, 28));
    child(app, button, "Remember me", BS_AUTOCHECKBOX as u32, REMEMBER, (140, 40, 140, 28));
    child(app, button, "Blue", BS_AUTORADIOBUTTON as u32 | WS_GROUP.0, 3, (290, 40, 80, 28));
    child(app, button, "Red", BS_AUTORADIOBUTTON as u32, RED, (380, 40, 80, 28));
    child(app, button, "Ask me", BS_PUSHBUTTON as u32, ASK, (470, 40, 110, 28));
    for (row, (name, text, style, id)) in [
        ("Name", "", 0, NAME),
        ("City", "Berlin", 0, CITY),
        ("Locked", "", ES_READONLY as u32, LOCKED),
        ("Secret", "", ES_PASSWORD as u32, SECRET),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 80 + 34 * row as i32;
        child(app, label, name, WS_GROUP.0, -1, (10, y, 70, 24));
        child(app, edit, text, style | border | ES_AUTOHSCROLL as u32, id, (90, y, 300, 24));
    }
    let lines = (1..=300).map(|n| format!("Line {n}")).collect::<Vec<_>>().join("\r\n");
    let long = border | WS_VSCROLL.0 | (ES_MULTILINE | ES_AUTOVSCROLL) as u32;
    child(app, label, "Story", WS_GROUP.0, -1, (10, 220, 70, 24));
    child(app, edit, &lines, long, LONG, (90, 220, 300, 110));
    let list = child(app, w!("LISTBOX"), "", border | LBS_NOTIFY as u32, LIST, (10, 340, 150, 80));
    for entry in ["Apple", "Pear", "Plum"] {
        SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(HSTRING::from(entry).as_ptr() as isize)));
    }
    let tabs = child(app, w!("SysTabControl32"), "", 0, TABS, (170, 340, 300, 80));
    for (at, name) in ["First", "Second", "Third"].into_iter().enumerate() {
        let mut text: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let tab = TCITEMW { mask: TCIF_TEXT, pszText: windows::core::PWSTR(text.as_mut_ptr()), ..Default::default() };
        SendMessageW(tabs, TCM_INSERTITEMW, Some(WPARAM(at)), Some(LPARAM(&tab as *const _ as isize)));
    }
    let inside = child(app, button, "Inside", BS_AUTOCHECKBOX as u32, INSIDE, (20, 34, 120, 28));
    SetParent(inside, Some(tabs)).unwrap();
    let rows = child(app, w!("SysListView32"), "", border | LVS_LIST, ROWS, (10, 430, 300, 80));
    for (at, name) in ["Alpha", "Beta"].into_iter().enumerate() {
        let mut text: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let row = LVITEMW { mask: LVIF_TEXT, iItem: at as i32, pszText: windows::core::PWSTR(text.as_mut_ptr()), ..Default::default() };
        SendMessageW(rows, LVM_INSERTITEMW, None, Some(LPARAM(&row as *const _ as isize)));
    }
    let bar = child(app, w!("ToolbarWindow32"), "", TBSTYLE_LIST, 12, (0, 0, 600, 30));
    SendMessageW(bar, TB_BUTTONSTRUCTSIZE, Some(WPARAM(size_of::<TBBUTTON>())), None);
    let (bold, italic) = (HSTRING::from("Bold"), HSTRING::from("Italic"));
    let tools = [(20, &bold), (21, &italic)].map(|(id, text)| TBBUTTON {
        iBitmap: -2, // I_IMAGENONE
        idCommand: id,
        fsState: TBSTATE_ENABLED as u8,
        iString: text.as_ptr() as isize,
        ..Default::default()
    });
    SendMessageW(bar, TB_ADDBUTTONSW, Some(WPARAM(tools.len())), Some(LPARAM(tools.as_ptr() as isize)));
    let (menu, file) = (CreateMenu().unwrap(), CreatePopupMenu().unwrap());
    AppendMenuW(file, MF_STRING, 30, w!("Open")).unwrap();
    AppendMenuW(menu, MF_POPUP, file.0 as usize, w!("File")).unwrap();
    AppendMenuW(menu, MF_STRING, 31, w!("Act now")).unwrap();
    SetMenu(app, Some(menu)).unwrap();
    child(app, label, "", WS_GROUP.0, STATUS, (10, 520, 560, 24));
    let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
    pump();
}

/// Win32 stand-in for the old WinForms PowerShell fixture: title records what happened.
unsafe fn forms_app(title: &str) {
    let app = window(w!("AutomaterFormsApp"), title, Some(forms_proc), GREY, 60, 60, 560, 300);
    let button = w!("BUTTON");
    let ask = child(app, button, "Ask", BS_PUSHBUTTON as u32, FORMS_ASK, (10, 40, 100, 26));
    child(app, button, "Small", BS_AUTORADIOBUTTON as u32 | WS_GROUP.0, 130, (120, 40, 80, 26));
    child(app, button, "Large", BS_AUTORADIOBUTTON as u32, FORMS_LARGE, (210, 40, 80, 26));
    let list = child(app, w!("LISTBOX"), "", WS_BORDER.0 | LBS_NOTIFY as u32, FORMS_LIST, (10, 80, 150, 80));
    for entry in ["Item A", "Item B"] {
        SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(HSTRING::from(entry).as_ptr() as isize)));
    }
    let tabs = child(app, w!("SysTabControl32"), "", 0, FORMS_TABS, (180, 80, 250, 80));
    for (at, name) in ["Page A", "Page B"].into_iter().enumerate() {
        let mut text: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let tab = TCITEMW { mask: TCIF_TEXT, pszText: windows::core::PWSTR(text.as_mut_ptr()), ..Default::default() };
        SendMessageW(tabs, TCM_INSERTITEMW, Some(WPARAM(at)), Some(LPARAM(&tab as *const _ as isize)));
    }
    let (menu, _) = (CreateMenu().unwrap(), ());
    AppendMenuW(menu, MF_STRING, DO_IT as usize, w!("Do it")).unwrap();
    AppendMenuW(menu, MF_STRING, TWIN_A as usize, w!("Twin")).unwrap();
    AppendMenuW(menu, MF_STRING, TWIN_B as usize, w!("Twin")).unwrap();
    SetMenu(app, Some(menu)).unwrap();
    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(ask));
    let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
    pump();
}

unsafe fn title_note(window: HWND, note: &str) {
    rename(window, &format!("{}{note}", text_of(window)));
}

unsafe extern "system" fn forms_proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    match message {
        WM_COMMAND => {
            let (id, code) = ((wide.0 & 0xffff) as i32, (wide.0 >> 16) as u32);
            if code == 0 && matches!(id, DO_IT | TWIN_A | TWIN_B) {
                let label = match id {
                    DO_IT => "Do it",
                    _ => "Twin",
                };
                title_note(window, &format!("[{label}]"));
            } else if code == BN_CLICKED && id == FORMS_ASK {
                let answer = MessageBoxW(Some(window), w!("Really?"), w!("Question"), MB_YESNO);
                title_note(window, if answer == IDYES { " Yes" } else { " No" });
            } else if code == BN_CLICKED && id == FORMS_LARGE {
                title_note(window, "[Large]");
            } else if id == FORMS_LIST && code == LBN_SELCHANGE {
                let list = GetDlgItem(Some(window), FORMS_LIST).unwrap();
                let at = SendMessageW(list, LB_GETCURSEL, None, None).0;
                let mut text = [0u16; 64];
                let length = SendMessageW(list, LB_GETTEXT, Some(WPARAM(at as usize)), Some(LPARAM(text.as_mut_ptr() as isize)));
                if length.0 > 0 {
                    title_note(window, &format!("[{}]", String::from_utf16_lossy(&text[..length.0 as usize])));
                }
            }
        }
        WM_NOTIFY => {
            let header = *(long.0 as *const NMHDR);
            if header.code == TCN_SELCHANGE && header.idFrom == FORMS_TABS as usize {
                let tabs = GetDlgItem(Some(window), FORMS_TABS).unwrap();
                let at = SendMessageW(tabs, TCM_GETCURSEL, None, None).0 as usize;
                let mut buf = [0u16; 64];
                let mut item = TCITEMW {
                    mask: TCIF_TEXT,
                    pszText: windows::core::PWSTR(buf.as_mut_ptr()),
                    cchTextMax: buf.len() as i32,
                    ..Default::default()
                };
                SendMessageW(tabs, TCM_GETITEMW, Some(WPARAM(at)), Some(LPARAM(&mut item as *mut _ as isize)));
                let name = String::from_utf16_lossy(buf.split(|&c| c == 0).next().unwrap_or(&[]));
                if !name.is_empty() {
                    title_note(window, &format!("[{name}]"));
                }
            }
        }
        _ => {}
    }
    DefWindowProcW(window, message, wide, long)
}

/// Win32 stand-in for the old WPF PowerShell fixture: hang/busy/row/roll behaviours.
unsafe fn wpf_app(title: &str) {
    let app = window(w!("AutomaterWpfApp"), title, Some(wpf_proc), GREY, 60, 60, 400, 200);
    let button = w!("BUTTON");
    child(app, button, "Hang", BS_PUSHBUTTON as u32, HANG, (10, 10, 80, 28));
    child(app, button, "Busy", BS_AUTOCHECKBOX as u32, BUSY, (100, 10, 80, 28));
    // A silent listbox item: Select moves the mark without an app-visible change, so Background
    // refuses with "needs Drive" instead of invoking a click that would open the row.
    let rows = child(app, w!("LISTBOX"), "", WS_BORDER.0 | LBS_NOTIFY as u32, ROW_LIST, (10, 50, 120, 50));
    SendMessageW(rows, LB_ADDSTRING, None, Some(LPARAM(HSTRING::from("Row").as_ptr() as isize)));
    // Enough lines for one Background scroll notch, then no further — matches the old Roll peer.
    let lines = (1..=20).map(|n| format!("Line {n}")).collect::<Vec<_>>().join("\r\n");
    child(
        app,
        w!("EDIT"),
        &lines,
        WS_BORDER.0 | WS_VSCROLL.0 | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        ROLL,
        (140, 50, 220, 100),
    );
    let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
    pump();
}

unsafe extern "system" fn wpf_proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    match message {
        WM_COMMAND => {
            let (id, code) = ((wide.0 & 0xffff) as i32, (wide.0 >> 16) as u32);
            if code == BN_CLICKED && id == HANG {
                // Return from Invoke first; sleep on the next turn so reads time out.
                let _ = PostMessageW(Some(window), BE_HANG, WPARAM(0), LPARAM(0));
            } else if code == BN_CLICKED && id == BUSY {
                // Block the UI thread inside the toggle so Background reports "did not answer".
                std::thread::sleep(Duration::from_secs(90));
            }
        }
        BE_HANG => std::thread::sleep(Duration::from_secs(90)),
        _ => {}
    }
    DefWindowProcW(window, message, wide, long)
}

static NO_FRAME_CLICKS: AtomicU32 = AtomicU32::new(0);
static NO_FRAME_NOTHING: AtomicUsize = AtomicUsize::new(0);
const LIME_BRUSH: u32 = 0x0000_ff00; // COLORREF BGR for RGB lime

/// Borderless lime window plus a transparent full-screen overlay (old NO_FRAME fixture).
unsafe fn no_frame_app(title: &str) {
    NO_FRAME_CLICKS.store(0, Ordering::SeqCst);
    let instance = GetModuleHandleW(None).unwrap().into();
    let class = w!("AutomaterNoFrameApp");
    let kind = WNDCLASSW {
        lpfnWndProc: Some(no_frame_proc),
        hInstance: instance,
        lpszClassName: class,
        hbrBackground: CreateSolidBrush(COLORREF(LIME_BRUSH)),
        ..Default::default()
    };
    assert_ne!(RegisterClassW(&kind), 0);
    let app = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        &HSTRING::from(title),
        WS_POPUP | WS_VISIBLE,
        60, 60, 400, 300,
        None, None, Some(instance), None,
    )
    .unwrap();

    let nothing_title = format!("{title} nothing");
    let screen_w = GetSystemMetrics(SM_CXSCREEN);
    let screen_h = GetSystemMetrics(SM_CYSCREEN);
    let show = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    let nothing = CreateWindowExW(
        show,
        w!("STATIC"),
        &HSTRING::from(&nothing_title),
        WS_POPUP,
        0, 0, screen_w, screen_h,
        None, None, None, None,
    )
    .unwrap();
    SetLayeredWindowAttributes(nothing, COLORREF(0), 0, LWA_ALPHA).unwrap();
    NO_FRAME_NOTHING.store(nothing.0 as usize, Ordering::SeqCst);
    let _ = ShowWindow(nothing, SW_SHOWNOACTIVATE);
    let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
    pump();
}

unsafe extern "system" fn no_frame_proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    match message {
        WM_LBUTTONDOWN => {
            let clicks = NO_FRAME_CLICKS.fetch_add(1, Ordering::SeqCst) + 1;
            if clicks == 1 {
                // Red 20×20 sign; colour checks use the window middle, which stays lime.
                let sign = child(window, w!("STATIC"), "", 0, 1, (80, 80, 20, 20));
                let _ = SetClassLongPtrW(
                    sign,
                    GCLP_HBRBACKGROUND,
                    CreateSolidBrush(COLORREF(0x0000_00ff)).0 as isize,
                );
                let _ = InvalidateRect(Some(sign), None, true);
            } else if clicks == 2 {
                SetWindowDisplayAffinity(window, WDA_MONITOR).unwrap();
            }
            title_note(window, " [clicked]");
        }
        WM_DESTROY => {
            let nothing = NO_FRAME_NOTHING.swap(0, Ordering::SeqCst);
            if nothing != 0 {
                let _ = DestroyWindow(HWND(nothing as *mut _));
            }
        }
        _ => {}
    }
    DefWindowProcW(window, message, wide, long)
}

static SHY: AtomicBool = AtomicBool::new(false);

/// Writes whatever it notices into its status line, where the tests can read it.
unsafe extern "system" fn app_proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    let noticed = match message {
        WM_COMMAND => {
            let (id, code) = ((wide.0 & 0xffff) as i32, (wide.0 >> 16) as u32);
            (code == BN_CLICKED || (id == LIST && code == LBN_SELCHANGE)).then_some(id)
        }
        WM_NOTIFY => match (*(long.0 as *const NMHDR)).code {
            TCN_SELCHANGE => Some(TABS),
            LVN_ITEMCHANGED if (*(long.0 as *const NMLISTVIEW)).uNewState & LVIS_SELECTED.0 != 0 => Some(ROWS),
            _ => None,
        },
        BE_BUSY => {
            std::thread::sleep(Duration::from_millis(wide.0 as u64));
            None
        }
        BE_USED => {
            to_front(window);
            None
        }
        BE_SHY => {
            SHY.store(true, Ordering::SeqCst);
            None
        }
        BE_SECRET => {
            SetWindowDisplayAffinity(window, WINDOW_DISPLAY_AFFINITY(wide.0 as u32)).unwrap();
            None
        }
        WM_GETOBJECT if SHY.load(Ordering::SeqCst) => {
            let _ = SetWindowPos(window, None, units(700), units(60), 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            None
        }
        // A key, while no part of the app has the focus.
        WM_CHAR => Some(wide.0 as i32),
        _ => None,
    };
    if let (Some(id), Ok(status)) = (noticed, GetDlgItem(Some(window), STATUS)) {
        rename(status, &format!("{}[{id}]", text_of(status)));
        if id == ASK && MessageBoxW(Some(window), w!("Really?"), w!("Question"), MB_YESNO) == IDYES {
            rename(status, &format!("{}[yes]", text_of(status)));
        }
    }
    DefWindowProcW(window, message, wide, long)
}

/// While this is set, a window that is done painting begins again.
static PAINTS: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn plain_proc(window: HWND, message: u32, wide: WPARAM, long: LPARAM) -> LRESULT {
    let answer = DefWindowProcW(window, message, wide, long);
    if message == WM_PAINT && PAINTS.load(Ordering::SeqCst) {
        let _ = InvalidateRect(Some(window), None, true);
    }
    answer
}

#[allow(clippy::too_many_arguments)]
unsafe fn window(class: PCWSTR, title: &str, proc: WNDPROC, colour: u32, x: i32, y: i32, w: i32, h: i32) -> HWND {
    let instance = GetModuleHandleW(None).unwrap().into();
    let kind = WNDCLASSW {
        lpfnWndProc: proc,
        hInstance: instance,
        lpszClassName: class,
        hbrBackground: CreateSolidBrush(COLORREF(colour)),
        ..Default::default()
    };
    assert_ne!(RegisterClassW(&kind), 0);
    CreateWindowExW(
        WINDOW_EX_STYLE(0), class, &HSTRING::from(title), WS_OVERLAPPEDWINDOW, x, y, w, h, None, None,
        Some(instance), None,
    )
    .unwrap()
}

unsafe fn pump() {
    let mut message = MSG::default();
    while GetMessageW(&mut message, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&message);
        DispatchMessageW(&message);
    }
}

unsafe fn text_of(window: HWND) -> String {
    let mut text = [0u16; 512];
    let length = SendMessageW(window, WM_GETTEXT, Some(WPARAM(text.len())), Some(LPARAM(text.as_mut_ptr() as isize)));
    String::from_utf16_lossy(&text[..length.0 as usize])
}

/// `SetWindowText` cannot change a field of another program, this message can.
unsafe fn rename(window: HWND, text: &str) {
    SendMessageW(window, WM_SETTEXT, None, Some(LPARAM(HSTRING::from(text).as_ptr() as isize)));
}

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

// What the person must not notice.
static SENT_INPUT: AtomicU32 = AtomicU32::new(0);
static POINTER_LEFT: AtomicBool = AtomicBool::new(false);
/// The window and the place that it opens to when the next mouse input goes out.
static OPENS: Mutex<Option<(usize, [i32; 4])>> = Mutex::new(None);

unsafe extern "system" fn mouse_hook(code: i32, wide: WPARAM, long: LPARAM) -> LRESULT {
    if code >= 0 && (*(long.0 as *const MSLLHOOKSTRUCT)).flags & LLMHF_INJECTED != 0 {
        SENT_INPUT.fetch_add(1, Ordering::SeqCst);
        if let Some((window, [x, y, w, h])) = OPENS.lock().unwrap().take() {
            SetWindowPos(HWND(window as *mut _), None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
        }
    }
    CallNextHookEx(None, code, wide, long)
}

unsafe extern "system" fn key_hook(code: i32, wide: WPARAM, long: LPARAM) -> LRESULT {
    if code >= 0 && (*(long.0 as *const KBDLLHOOKSTRUCT)).flags.contains(LLKHF_INJECTED) {
        SENT_INPUT.fetch_add(1, Ordering::SeqCst);
    }
    CallNextHookEx(None, code, wide, long)
}

/// The window in front, in words, so that a failure names the one that took the front.
fn in_front() -> String {
    unsafe {
        let (front, mut class, mut pid) = (GetForegroundWindow(), [0u16; 128], 0);
        let length = GetClassNameW(front, &mut class) as usize;
        GetWindowThreadProcessId(front, Some(&mut pid));
        format!("{:?} {} \"{}\" of process {pid}", front.0, String::from_utf16_lossy(&class[..length]), text_of(front))
    }
}

fn pointer() -> (i32, i32) {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at) }.unwrap();
    (at.x, at.y)
}

/// Windows lets a program take the front only right after input, and an app that was just started
/// until the person presses a key. No app knows this one. A tap on Alt opens the menu of the app in
/// front, and on a busy PC that takes the next step.
fn to_front(window: HWND) {
    for flags in [Default::default(), KEYEVENTF_KEYUP] {
        let key = KEYBDINPUT { wVk: VK_F24, dwFlags: flags, ..Default::default() };
        let tap = INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } };
        unsafe { SendInput(&[tap], size_of::<INPUT>() as i32) };
    }
    let _ = unsafe { SetForegroundWindow(window) };
}

/// Lengths in the app under test on this screen. The app was laid out for one without scaling.
fn units(of_the_app: i32) -> i32 {
    let (mut dpi, mut same) = (0, 0);
    let main = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    unsafe { GetDpiForMonitor(main, MDT_EFFECTIVE_DPI, &mut dpi, &mut same) }.unwrap();
    of_the_app * dpi as i32 / 96
}

fn place_of(window: HWND) -> RECT {
    let mut place = RECT::default();
    unsafe { GetWindowRect(window, &mut place) }.unwrap();
    place
}

/// Another program with a window over this place.
struct Stranger(Child, HWND);

impl Stranger {
    /// It stays on top of all others.
    fn over(place: RECT) -> Self {
        let (child, window) = start(&format!("{} stranger", Stage::title()), itself());
        let (width, height) = (place.right - place.left, place.bottom - place.top);
        unsafe { SetWindowPos(window, Some(HWND_TOPMOST), place.left, place.top, width, height, SWP_NOACTIVATE) }.unwrap();
        Self(child, window)
    }

    /// It is in front because the person uses it, and got the last input.
    fn in_use(place: RECT) -> Self {
        let stranger = Self::over(place);
        let as_it_is = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(stranger.1, Some(HWND_NOTOPMOST), 0, 0, 0, 0, as_it_is) }.unwrap();
        unsafe { SendMessageW(stranger.1, BE_USED, None, None) };
        until("the other program in front", || unsafe { GetForegroundWindow() } == stranger.1);
        stranger
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// This very file as the other program, see `app_under_test`.
fn itself() -> std::process::Command {
    let mut app = std::process::Command::new(std::env::current_exe().unwrap());
    app.creation_flags(CREATE_NO_WINDOW);
    app.args(["--exact", "app_under_test", "--ignored", "--nocapture"]);
    app
}

/// Starts a program and waits for the window with this title.
fn start(title: &str, mut app: std::process::Command) -> (Child, HWND) {
    let child = app.env(HOST, title).spawn().unwrap();
    let name = HSTRING::from(title);
    let mut window = HWND::default();
    until("the app window", || {
        window = unsafe { FindWindowW(None, &name) }.unwrap_or_default();
        !window.0.is_null() && unsafe { IsWindowVisible(window) }.as_bool()
    });
    (child, window)
}

/// The person works in `front`; Mini works in the app behind it.
struct Stage {
    child: Child,
    app: HWND,
    front: HWND,
    front_field: HWND,
    pointer: (i32, i32),
    seat: Arc<WingsuitSeatArbiter>,
    mode: ExecutionMode,
    target: LocalDesktopTarget<NativePlatformDriver>,
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = unsafe { PostMessageW(Some(self.front), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        // The helpers of a browser let go of their files a moment later.
        for _ in 0..50 {
            if std::fs::remove_dir_all(Self::dir()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Stage {
    /// Where a stage writes. Every test has a thread of its own.
    fn dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("background-{}-{:?}", std::process::id(), std::thread::current().id()))
    }

    fn set() -> Self {
        Self::with(&Self::title(), itself())
    }

    /// Launch the Win32 fixture helper (`itself`) in a forms / wpf / no_frame shape.
    fn kind(kind: &str) -> Self {
        let mut app = itself();
        app.env(KIND, kind);
        Self::with(&Self::title(), app)
    }

    fn forms() -> Self {
        Self::kind(KIND_FORMS)
    }

    fn wpf() -> Self {
        Self::kind(KIND_WPF)
    }

    fn no_frame() -> Self {
        Self::kind(KIND_NO_FRAME)
    }

    fn browser() -> Self {
        let title = Self::title();
        let home = Self::dir();
        std::fs::create_dir_all(&home).unwrap();
        let page = home.join("page.html");
        std::fs::write(&page, PAGE.replace("TITLE", &title)).unwrap();
        let mut app = std::process::Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe");
        app.creation_flags(CREATE_NO_WINDOW);
        app.args(["--no-first-run", "--no-default-browser-check", "--window-position=60,60", "--window-size=620,500"])
            .arg(format!("--user-data-dir={}", home.join("profile").display()))
            .arg(format!("--app=file:///{}", page.display().to_string().replace('\\', "/")));
        Self::with(&title, app)
    }

    fn title() -> String {
        format!("Automater app {} {}", std::process::id(), now_ms())
    }

    fn with(title: &str, app: std::process::Command) -> Self {
        // Mini knows about scaled screens. The app under test does not, like many older ones.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let (child, app) = start(title, app);
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            // One class per stage: the tests of one run share a process.
            let class = HSTRING::from(format!("AutomaterFront{:?}", std::thread::current().id()));
            let [x, y, w, h] = [200, 120, 420, 300].map(units);
            let front = window(PCWSTR(class.as_ptr()), "Automater front", Some(plain_proc), PINK, x, y, w, h);
            let field = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("EDIT"), w!(""), WS_CHILD | WS_VISIBLE | WS_BORDER, 10, 10, 300, 24,
                Some(front), None, None, None,
            )
            .unwrap();
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0).unwrap();
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), None, 0).unwrap();
            let _ = ShowWindow(front, SW_SHOW);
            to_front(front);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(field));
            tell.send((front.0 as usize, field.0 as usize)).unwrap();
            pump();
        });
        let (front, front_field) = told.recv().unwrap();
        let (front, front_field) = (HWND(front as *mut _), HWND(front_field as *mut _));
        until("the front window", || unsafe { GetForegroundWindow() } == front);
        unsafe { SetCursorPos(units(777), units(333)) }.unwrap();
        std::thread::sleep(Duration::from_millis(300));

        let seat = Arc::new(WingsuitSeatArbiter::new(&Self::dir(), "mini", "Mini", 1, std::process::id()));
        assert!(seat.try_claim(now_ms(), true).unwrap());
        let place = Arc::new(BackgroundApp::default());
        place.set(Some(app.0 as usize as u64));
        let target = LocalDesktopTarget::new("local", NativePlatformDriver::for_background(seat.clone(), place));
        Self { child, app, front, front_field, pointer: pointer(), seat, mode: ExecutionMode::Background, target }
    }

    /// The person picked the app and switched to Drive.
    fn picked(mut self) -> Self {
        self.target = LocalDesktopTarget::new("local", self.driver());
        self.mode = ExecutionMode::Drive;
        self
    }

    /// Drive on the whole screen, by a program that leaves its own windows out. The one in front
    /// belongs to it, as that of Mini does.
    fn everywhere(mut self) -> Self {
        self.target = LocalDesktopTarget::new("local", NativePlatformDriver::for_other_apps(self.seat.clone()));
        self.mode = ExecutionMode::Drive;
        self
    }

    /// The middle of a part of the app on the screen.
    fn middle(&self, id: i32) -> (i32, i32) {
        let place = place_of(self.part(id));
        ((place.left + place.right) / 2, (place.top + place.bottom) / 2)
    }

    fn driver(&self) -> NativePlatformDriver {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(self.app, Some(&mut pid)) };
        NativePlatformDriver::for_app(self.seat.clone(), self.app.0 as usize as u64, process_identity(pid).unwrap())
    }

    fn scope(&self) -> CaptureScope {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(self.app, Some(&mut pid)) };
        let start_time_ns = process_identity(pid).unwrap().start_time_ns;
        CaptureScope::PrivateApp { pid, start_time_ns, app_name: "app".into() }
    }

    /// The picture that Drive takes of the app, before anything is blacked out in it.
    fn picture(&self) -> RawFrame {
        let started = Instant::now();
        let picture = block_on(self.driver().capture_raw(&self.scope())).unwrap().expect("a picture");
        println!("a picture of {}x{} in {:?}", picture.width, picture.height, started.elapsed());
        picture
    }

    fn front_comes_back(&self) {
        to_front(self.front);
        until("the front window", || unsafe { GetForegroundWindow() } == self.front);
    }

    /// What the app writes about itself: only what came since the last look.
    fn noticed(&self) -> String {
        // What a click triggers arrives a moment later.
        std::thread::sleep(Duration::from_millis(250));
        let noticed = self.text(STATUS);
        unsafe { rename(self.part(STATUS), "") };
        noticed
    }

    /// Tries a step that must not go out, and gives the reason.
    fn refused(&self, command: Command) -> String {
        SENT_INPUT.store(0, Ordering::SeqCst);
        let refused = self.attempt(command.clone()).expect_err("the step went out").to_string();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(SENT_INPUT.load(Ordering::SeqCst), 0, "{command:?} sent mouse or keyboard input");
        refused
    }

    fn read(&self) -> SemanticTree {
        block_on(self.target.query_semantic_tree()).unwrap()
    }

    fn find(&self, label: &str) -> SemanticElement {
        let tree = self.read();
        let found = tree.elements.iter().find(|el| el.label.starts_with(label)).cloned();
        found.unwrap_or_else(|| panic!("no {label} in {:#?}", tree.elements))
    }

    fn attempt(&self, command: Command) -> Result<ActionResult> {
        let step = VerifiedCommand { command: command.clone(), mode: self.mode, observation_id: None, ax_only: false };
        let result = block_on(self.target.execute(step));
        match &result {
            Ok(result) => println!("{command:?} -> {} {}", result.ok, result.message),
            Err(refused) => println!("{command:?} -> {refused}"),
        }
        result
    }

    fn execute(&self, command: Command) -> ActionResult {
        self.attempt(command).unwrap()
    }

    fn run(&self, command: Command) -> ActionResult {
        self.unnoticed(&format!("{command:?}"), || self.execute(command.clone()))
    }

    /// Does something while watching everything that belongs to the person.
    fn unnoticed<T>(&self, what: &str, act: impl FnOnce() -> T) -> T {
        let front = in_front();
        assert_eq!(unsafe { GetForegroundWindow() }, self.front, "before {what}: {front}");
        SENT_INPUT.store(0, Ordering::SeqCst);
        POINTER_LEFT.store(false, Ordering::SeqCst);
        let watching = Arc::new(AtomicBool::new(true));
        let (on, home) = (watching.clone(), self.pointer);
        let watcher = std::thread::spawn(move || {
            while on.load(Ordering::SeqCst) {
                if pointer() != home {
                    POINTER_LEFT.store(true, Ordering::SeqCst);
                }
                std::thread::yield_now();
            }
        });
        let result = act();
        // What a click triggers arrives a moment later.
        std::thread::sleep(Duration::from_millis(250));
        watching.store(false, Ordering::SeqCst);
        watcher.join().unwrap();
        assert_eq!(SENT_INPUT.load(Ordering::SeqCst), 0, "{what} sent mouse or keyboard input");
        assert!(!POINTER_LEFT.load(Ordering::SeqCst), "{what} moved the pointer");
        assert_eq!(pointer(), self.pointer, "{what} left the pointer somewhere else");
        assert_eq!(in_front(), front, "{what} changed the front window");
        let mut keys = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let thread = unsafe { GetWindowThreadProcessId(self.front, None) };
        unsafe { GetGUIThreadInfo(thread, &mut keys) }.unwrap();
        assert_eq!(keys.hwndFocus, self.front_field, "{what} took the focus from the front field");
        result
    }

    fn part(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(Some(self.app), id) }.unwrap()
    }

    fn text(&self, id: i32) -> String {
        unsafe { text_of(self.part(id)) }
    }

    fn ask(&self, id: i32, message: u32) -> isize {
        unsafe { SendMessageW(self.part(id), message, None, None) }.0
    }

    fn press(&self, label: &str) -> ActionResult {
        self.run(Command::PressElement { ref_id: self.find(label).ref_id })
    }

    fn fill(&self, label: &str, text: &str) -> ActionResult {
        self.run(Command::TypeElement { ref_id: self.find(label).ref_id, text: text.into() })
    }
}

#[test]
#[ignore = "opens windows"]
fn presses_controls_of_an_app_behind_the_front_window() {
    let stage = Stage::set();
    assert!(stage.press("Save it").ok);
    assert_eq!(stage.text(STATUS), format!("[{SAVE}]"));
    assert!(stage.press("Remember me").ok);
    assert_eq!(stage.ask(REMEMBER, BM_GETCHECK), BST_CHECKED.0 as isize);
    assert!(stage.press("Red").ok);
    assert_eq!(stage.ask(RED, BM_GETCHECK), BST_CHECKED.0 as isize);
    assert!(stage.press("Beta").ok);
    assert!(stage.text(STATUS).ends_with(&format!("[{ROWS}]")));
    // An old list box would move its mark, and the app would not notice.
    let pear = stage.press("Pear");
    assert!(!pear.ok && pear.message.contains("needs Drive"), "{}", pear.message);
    assert_eq!(stage.ask(LIST, LB_GETCURSEL), -1);
    // The same goes for a tab, but not for what lies on it.
    assert!(!stage.press("Second").ok);
    assert!(stage.press("Inside").ok);
    let inside = unsafe { GetDlgItem(Some(stage.part(TABS)), INSIDE) }.unwrap();
    assert_eq!(unsafe { SendMessageW(inside, BM_GETCHECK, None, None) }.0, BST_CHECKED.0 as isize);

    // "press Save it" reaches the driver as a click on the middle of the button.
    let (x, y) = stage.find("Save it").bounds.center();
    let click = |x, y| Command::Click { x, y, button: MouseButton::Left, count: 1 };
    assert!(stage.run(click(x, y)).ok);
    assert_eq!(stage.text(STATUS).matches(&format!("[{SAVE}]")).count(), 2);
    let beside = stage.run(click(x + 1, y));
    assert!(!beside.ok && beside.message.contains("needs Drive"), "{}", beside.message);
}

#[test]
#[ignore = "opens windows"]
fn fills_an_empty_field_and_takes_the_text_back() {
    let stage = Stage::set();
    let undo = || Command::Press { chord: "ctrl+z".into() };
    assert!(stage.fill("Name", "Grace Hopper").ok);
    assert_eq!(stage.text(NAME), "Grace Hopper");
    assert!(stage.run(undo()).ok);
    assert_eq!(stage.text(NAME), "");
    let nothing_left = stage.run(undo());
    assert!(!nothing_left.ok && nothing_left.message.contains("needs Drive"), "{}", nothing_left.message);

    // Text that is not Mini's stays: written over it is gone for good.
    let city = stage.fill("City", "Paris");
    assert!(!city.ok && city.message.contains("needs Drive"), "{}", city.message);
    assert_eq!(stage.text(CITY), "Berlin");
    assert!(stage.fill("Name", "Grace").ok);
    unsafe { rename(stage.part(NAME), "Grace and Ada") };
    assert!(!stage.run(undo()).ok);
    assert_eq!(stage.text(NAME), "Grace and Ada");

    // Drive could not write here either, so Mini does not send the person there.
    let locked = stage.fill("Locked", "x");
    assert!(!locked.ok && !locked.message.contains("needs Drive"), "{}", locked.message);
    assert_eq!(stage.text(LOCKED), "");
    assert!(!stage.fill("Password field", "x").ok);
    assert_eq!(stage.ask(SECRET, WM_GETTEXTLENGTH), 0);

    unsafe { rename(stage.part(NAME), "") };
    let blank = stage.fill("Name", "  ");
    assert!(!blank.ok && !blank.message.contains("needs Drive"), "{}", blank.message);
    assert_eq!(stage.text(NAME), "", "nobody sees blanks that are left in a field");
}

/// "Open the calculator and press Seven": the next step belongs to the app that came up,
/// maybe behind the front window, and never to the one that was there before.
#[test]
#[ignore = "opens windows"]
fn goes_on_in_an_app_that_it_opened() {
    let stage = Stage::set();
    let open = |target: &str| assert!(stage.execute(Command::Open { target: target.into() }).ok);
    // This one shows no window.
    open("rundll32.exe");
    let nothing = stage.read();
    assert!(nothing.elements.is_empty() && nothing.target_app.is_none(), "{nothing:#?}");

    // Windows may keep the window of an app that was closed, and use it again.
    for round in 1..=2 {
        open("calc");
        let calculator = stage.read();
        let seven = calculator.elements.iter().find(|el| el.label == "Seven").map(|el| el.ref_id);
        let pressed = seven.map(|ref_id| stage.execute(Command::PressElement { ref_id }));
        let window = unsafe { FindWindowW(w!("ApplicationFrameWindow"), w!("Calculator")) }.unwrap();
        let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        assert_eq!(calculator.target_app.as_deref(), Some("Calculator"), "round {round}");
        assert!(pressed.is_some_and(|pressed| pressed.ok), "round {round}: {calculator:#?}");
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// The app answers nobody while its question is open, and the question is a window of its own.
#[test]
#[ignore = "opens windows"]
fn presses_a_button_that_opens_a_question_and_answers_it() {
    let stage = Stage::set();
    let asked = stage.press("Ask me");
    assert!(asked.ok && asked.elapsed_ms < 2_000, "{asked:?}");
    assert!(stage.press("Yes").ok);
    assert_eq!(stage.text(STATUS), format!("[{ASK}][yes]"));
}

/// Windows Forms gives many controls no identity, and its radio buttons ignore a selection.
/// They are pressed all the same, as long as it is clear which one is meant.
#[test]
#[ignore = "opens windows"]
fn presses_controls_of_a_windows_forms_app() {
    let stage = Stage::forms();
    for label in ["Large", "Do it"] {
        let pressed = stage.press(label);
        assert!(pressed.ok, "{label}: {}", pressed.message);
        let title = unsafe { text_of(stage.app) };
        assert!(title.ends_with(&format!("[{label}]")), "{label} did nothing: {title}");
    }
    let before = unsafe { text_of(stage.app) };
    // "Twin" is there twice. The app would not notice the other two.
    for label in ["Twin", "Item B", "Page B"] {
        let refused = stage.press(label);
        assert!(!refused.ok && refused.message.contains("needs Drive"), "{label}: {}", refused.message);
    }
    assert_eq!(unsafe { text_of(stage.app) }, before);
}

/// The question keeps this app from answering at all. The person hears that soon.
#[test]
#[ignore = "opens windows"]
fn gives_up_soon_on_an_app_that_does_not_answer() {
    let stage = Stage::forms();
    let ask = stage.find("Ask").ref_id;
    let started = Instant::now();
    let asked = stage.run(Command::PressElement { ref_id: ask });
    assert!(!asked.ok && asked.message.contains("did not answer"), "{}", asked.message);
    stage.read();
    assert!(!stage.run(Command::PressElement { ref_id: ask }).ok);
    assert!(started.elapsed() < Duration::from_secs(20), "took {:?}", started.elapsed());
}

#[test]
#[ignore = "opens windows"]
fn looks_only_briefly_at_an_app_that_hangs() {
    let stage = Stage::wpf();
    assert!(stage.press("Hang").ok);
    for look in 1..=3 {
        let started = Instant::now();
        assert!(stage.read().elements.is_empty());
        assert!(started.elapsed() < Duration::from_secs(8), "look {look} took {:?}", started.elapsed());
    }
}

/// The box is ticked, or it is not: nobody can tell while the app is silent.
#[test]
#[ignore = "opens windows"]
fn does_not_say_done_when_the_app_goes_silent_right_after_the_step() {
    let stage = Stage::wpf();
    let busy = stage.press("Busy");
    assert!(!busy.ok && busy.message.contains("did not answer"), "{}", busy.message);
}

/// "Press Row" marks it, as one click does. It must not open what it could not mark.
#[test]
#[ignore = "opens windows"]
fn never_opens_a_row_that_does_not_let_itself_be_selected() {
    let stage = Stage::wpf();
    let row = stage.press("Row");
    assert!(!row.ok && row.message.contains("Drive"), "{}", row.message);
    let title = unsafe { text_of(stage.app) };
    assert!(!title.ends_with("[Row]"), "the row was opened: {title}");
}

/// A browser shows its page only some time after somebody asked for it. And a page hears
/// nothing of text that is put into an editor of its own: it would send an empty message.
#[test]
#[ignore = "opens windows"]
fn works_in_a_page_of_a_browser() {
    let stage = Stage::browser();
    assert!(stage.press("Send").ok);
    assert!(stage.fill("Name", "Grace").ok);
    for editor in ["Story", "Letter"] {
        let filled = stage.fill(editor, "Once");
        assert!(!filled.ok && filled.message.contains("needs Drive"), "{}", filled.message);
    }
    let title = || unsafe { text_of(stage.app) };
    assert!(title().ends_with("[Send] [Name=Grace]"), "the page noticed: {}", title());

    // A box that goes away once it is ticked, as in a list of things to do.
    let milk = stage.press("Milk");
    assert!(milk.ok, "{}", milk.message);
    assert!(title().ends_with("[Milk]"), "the page noticed: {}", title());

    // This one takes the text and goes away. Drive could not write into it either.
    let once = stage.fill("Once", "Grace");
    assert!(!once.ok && !once.message.contains("needs Drive"), "{}", once.message);
    assert!(title().ends_with("[Once=Grace]"), "the page noticed: {}", title());
}

/// The largest part of this page that can scroll lies outside of it.
#[test]
#[ignore = "opens windows"]
fn scrolls_a_part_of_a_page_that_can_be_seen() {
    let stage = Stage::browser();
    stage.read();
    assert!(stage.run(Command::Scroll { x: 0, y: 0, dx: 0, dy: 240 }).ok);
    let title = || unsafe { text_of(stage.app) };
    until("the page to notice", || title().contains(" moved]"));
    assert!(title().contains("[Shown moved]") && !title().contains("[Hidden moved]"), "{}", title());
}

/// This part goes two steps and refuses a third, and it cannot say how far across it is.
#[test]
#[ignore = "opens windows"]
fn what_went_some_way_has_scrolled() {
    let stage = Stage::wpf();
    let down = Command::Scroll { x: 0, y: 0, dx: 0, dy: 240 };
    let some_way = stage.run(down.clone());
    assert!(some_way.ok, "{}", some_way.message);
    let at_the_end = stage.run(down);
    // The mouse would not get any further either.
    assert_eq!((at_the_end.ok, at_the_end.message.as_str()), (false, "It does not scroll any further."));
}

/// How long an app may take to answer counts for everybody in this program.
#[test]
#[ignore = "opens windows"]
fn leaves_the_wait_limit_of_ui_automation_as_it_was() {
    use windows::Win32::{
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
        UI::Accessibility::{CUIAutomation8, IUIAutomation2},
    };
    let uia: IUIAutomation2 = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap()
    };
    unsafe { uia.SetTransactionTimeout(12_345) }.unwrap();
    let stage = Stage::set();
    assert!(stage.press("Save it").ok);
    assert_eq!(unsafe { uia.TransactionTimeout() }.unwrap(), 12_345);
}

/// Nothing is held down here. The person may be holding a key or dragging something.
#[test]
#[ignore = "opens windows"]
fn a_stop_lets_go_of_nothing_that_the_person_holds() {
    let stage = Stage::set();
    stage.unnoticed("a stop", || block_on(stage.target.stop_all())).unwrap();
}

#[test]
#[ignore = "opens windows"]
fn scrolls_the_app_behind_the_front_window() {
    let stage = Stage::set();
    let top = |stage: &Stage| stage.ask(LONG, windows::Win32::UI::Controls::EM_GETFIRSTVISIBLELINE);
    let scroll = |dy| Command::Scroll { x: stage.pointer.0, y: stage.pointer.1, dx: 0, dy };
    assert!(stage.run(scroll(240)).ok);
    assert!(top(&stage) > 0);
    assert!(stage.run(scroll(-240)).ok);
    assert_eq!(top(&stage), 0);
    let at_the_top = stage.run(scroll(-240));
    assert!(!at_the_top.ok && !at_the_top.message.contains("needs Drive"), "{}", at_the_top.message);
}

#[test]
#[ignore = "opens windows"]
fn a_step_for_an_app_that_changed_does_nothing() {
    let mut stage = Stage::set();
    let save = stage.find("Save it").ref_id;
    // The same button now means something else than what the person agreed to.
    unsafe { rename(stage.part(SAVE), "Delete all") };
    assert!(!stage.run(Command::PressElement { ref_id: save }).ok);
    let delete = stage.find("Delete all").ref_id;
    assert_ne!(delete, save, "a number stands for one control and one name");
    assert!(!stage.run(Command::PressElement { ref_id: save }).ok);
    assert_eq!(stage.text(STATUS), "");
    // Reading again does not make a number that still fits invalid.
    stage.read();
    assert!(stage.run(Command::PressElement { ref_id: delete }).ok);

    stage.child.kill().unwrap();
    stage.child.wait().unwrap();
    assert!(!stage.run(Command::PressElement { ref_id: delete }).ok);
    assert!(stage.read().elements.is_empty());
}

/// Whatever the app shows: it is pressed without the mouse and the app notices, or Mini
/// says that the step needs Drive.
#[test]
#[ignore = "opens windows"]
fn every_press_uses_no_mouse_and_reaches_the_app() {
    let stage = Stage::set();
    let own_frame = ["Minimize", "Maximize", "Close", "System", "Minimieren", "Maximieren", "Schließen"];
    let (mut pressed, mut unnoticed) = (0, Vec::new());
    for element in stage.read().elements {
        if element.enabled && !own_frame.contains(&element.label.as_str()) {
            println!("{} {:?}", element.role, element.label);
            let before = stage.text(STATUS);
            let result = stage.run(Command::PressElement { ref_id: element.ref_id });
            pressed += 1;
            // Scroll bars tell nobody, the first tab is the open one already, and the box
            // inside the tabs tells only them.
            let silent = ["First", "Line up", "Page down", "Line down", "Inside"].contains(&element.label.as_str());
            if result.ok && !silent && stage.text(STATUS) == before {
                unnoticed.push(element.label.clone());
            }
            if element.label == "Ask me" {
                assert!(stage.press("No").ok, "the open question keeps the other controls switched off");
            }
        }
    }
    assert!(pressed > 12, "only {pressed} controls seen");
    assert!(unnoticed.is_empty(), "the app did not notice {unnoticed:?}: {}", stage.text(STATUS));
}

fn click((x, y): (i32, i32)) -> Command {
    Command::Click { x, y, button: MouseButton::Left, count: 1 }
}

/// The colour at a place on the screen, as 0xRRGGBB.
fn colour(picture: &RawFrame, x: i32, y: i32) -> u32 {
    let (column, row) = ((x as f32 / picture.scale) as usize, (y as f32 / picture.scale) as usize);
    let at = 4 * (row * picture.width as usize + column);
    u32::from_be_bytes([0, picture.rgba[at], picture.rgba[at + 1], picture.rgba[at + 2]])
}

#[test]
#[ignore = "opens windows"]
fn the_picture_of_a_picked_app_shows_that_app_and_nothing_else() {
    let stage = Stage::set().picked();
    // The way an order asks for it.
    let sent = block_on(stage.target.capture_latest_frame(&stage.scope())).unwrap();
    assert!(sent.is_some_and(|frame| !frame.jpeg_bytes.is_empty()));

    let picture = stage.picture();
    // The pink window lies over this field and over part of the grey one.
    let (x, y) = stage.find("City").bounds.center();
    assert_eq!(colour(&picture, x, y), 0xffffff, "the field is empty there");
    assert_eq!(colour(&picture, x, y + units(17)), GREY, "between two fields");
    assert_eq!(colour(&picture, x, units(660)), GREY, "below the pink window");
    let app = place_of(stage.app);
    let (right, bottom) = (picture.width as f32 * picture.scale, picture.height as f32 * picture.scale);
    for y in (0..bottom as i32).step_by(3) {
        for x in (0..right as i32).step_by(3) {
            let inside = (app.left - 2..app.right + 2).contains(&x) && (app.top - 2..app.bottom + 2).contains(&y);
            let there = colour(&picture, x, y);
            assert!(there != PINK && (inside || there == 0), "something else is at {x},{y}: {there:06x}");
        }
    }
    // The password is blacked out before anybody gets the picture.
    let secret = place_of(stage.part(SECRET));
    let hidden = picture.sensitive_rects.iter().any(|dark| {
        let near = |edge: i32, there: i32| (there as f32 / picture.scale - edge as f32).abs() < 2.5;
        let (right, bottom) = (dark.x + dark.width as i32, dark.y + dark.height as i32);
        near(dark.x, secret.left) && near(dark.y, secret.top) && near(right, secret.right) && near(bottom, secret.bottom)
    });
    assert!(hidden, "{:?} does not cover {secret:?}", picture.sensitive_rects);
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front, "a look brings nothing to the front");
}

/// Waits for a window of this class and gives its place, once the picture of the app shows it.
fn appears(stage: &Stage, before: &RawFrame, class: PCWSTR) -> RECT {
    let mut window = HWND::default();
    until("the new window", || {
        window = unsafe { FindWindowW(class, None) }.unwrap_or_default();
        !window.0.is_null() && unsafe { IsWindowVisible(window) }.as_bool()
    });
    std::thread::sleep(Duration::from_millis(500));
    let (after, place) = (stage.picture(), place_of(window));
    let (mut all, mut new) = (0, 0);
    for y in (place.top + 10..place.bottom - 10).step_by(4) {
        for x in (place.left + 10..place.right - 10).step_by(4) {
            all += 1;
            new += i32::from(colour(before, x, y) != colour(&after, x, y));
        }
    }
    assert!(new * 10 > all * 9, "only {new} of {all} pixels at {place:?} changed");
    place
}

#[test]
#[ignore = "opens windows"]
fn a_question_of_the_picked_app_is_in_its_picture() {
    let stage = Stage::set().picked();
    let before = stage.picture();
    unsafe { PostMessageW(Some(stage.part(ASK)), BM_CLICK, WPARAM(0), LPARAM(0)) }.unwrap();
    appears(&stage, &before, w!("#32770"));
    // And its buttons can be named.
    assert!(stage.execute(Command::PressElement { ref_id: stage.find("Yes").ref_id }).ok);
    assert_eq!(stage.noticed(), format!("[{ASK}][yes]"));
}

#[test]
#[ignore = "opens windows"]
fn a_menu_of_the_picked_app_is_in_its_picture_and_takes_a_click() {
    let stage = Stage::set().picked();
    let before = stage.picture();
    assert!(stage.execute(Command::PressElement { ref_id: stage.find("File").ref_id }).ok);
    let menu = appears(&stage, &before, w!("#32768"));
    assert!(stage.execute(click(((menu.left + menu.right) / 2, (menu.top + menu.bottom) / 2))).ok);
    assert_eq!(stage.noticed(), "[30]");
}

#[test]
#[ignore = "opens windows"]
fn a_picked_app_that_hangs_does_not_hold_up_the_picture() {
    let stage = Stage::wpf().picked();
    assert!(stage.execute(Command::PressElement { ref_id: stage.find("Hang").ref_id }).ok);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_secs(1));
        let started = Instant::now();
        let picture = block_on(stage.driver().capture_raw(&stage.scope())).unwrap();
        println!("a picture: {} after {:?}", picture.is_some(), started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
    }
}

#[test]
#[ignore = "opens windows"]
fn drive_works_in_the_picked_app_and_not_in_the_one_in_front() {
    let stage = Stage::set().picked();
    let tree = stage.read();
    assert_eq!(tree.target_app, Some(unsafe { text_of(stage.app) }));
    let front_field = place_of(stage.front_field);
    let other = tree.elements.iter().find(|el| (el.bounds.x, el.bounds.y) == (front_field.left, front_field.top));
    assert_eq!(other, None, "this field is not in the picked app");

    // The field lies under the window in front.
    assert!(stage.execute(Command::TypeElement { ref_id: stage.find("City").ref_id, text: " West".into() }).ok);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(stage.text(CITY), "Berlin West");
    assert_eq!(unsafe { GetForegroundWindow() }, stage.app);
    // Keys go to the app in front, whoever that is.
    stage.front_comes_back();
    assert!(stage.execute(Command::Type { text: "!".into() }).ok);
    assert_eq!(stage.noticed(), "[33]");
    assert_eq!(unsafe { text_of(stage.front_field) }, "");
    // "Scroll down" comes with the place of the pointer, and that is beside the app. Until Windows
    // has drawn the app in front, it loses about one in three.
    let top = || stage.ask(LONG, windows::Win32::UI::Controls::EM_GETFIRSTVISIBLELINE);
    for _ in 0..25 {
        let before = top();
        stage.front_comes_back();
        unsafe { SetCursorPos(units(777), units(333)) }.unwrap();
        let dy = if before == 0 { 360 } else { -360 };
        assert!(stage.execute(Command::Scroll { x: units(777), y: units(333), dx: 0, dy }).ok);
        until("the text to move", || top() != before);
    }
}

/// Right before a step the safety check asks what is there.
#[test]
#[ignore = "opens windows"]
fn a_look_tells_what_is_there_in_the_picked_app() {
    let stage = Stage::set().picked();
    let save = stage.find("Save it");
    let look = |(x, y): (i32, i32)| {
        let seen = block_on(stage.target.look(&[(x, y)])).unwrap();
        (seen.element_at(x, y).map(|el| el.label.clone()), seen.elements.len())
    };
    // The window in front lies over this field, and only the list of the app tells.
    assert_eq!(look(stage.find("City").bounds.center()).0.as_deref(), Some("City"));
    // Such a list can end early. What can be seen tells for itself, with whatever has the focus.
    let (there, all) = look(save.bounds.center());
    assert_eq!((there.as_deref(), all < 3), (Some("Save it"), true), "{all} controls");
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front, "a look brings nothing to the front");
    // The numbers from before the look still count.
    assert!(stage.execute(Command::PressElement { ref_id: save.ref_id }).ok);
    assert_eq!(stage.noticed(), format!("[{SAVE}]"));
}

/// What a step meets counts once the app is reached, whatever lay over it before.
#[test]
#[ignore = "opens windows"]
fn a_picked_app_tells_what_a_step_meets_once_it_is_reached() {
    let stage = Stage::set().picked();
    let (save, city) = (stage.find("Save it").bounds.center(), stage.find("City").bounds.center());
    let meets = |(x, y): (i32, i32)| {
        let there = block_on(stage.target.reach(&[(x, y)])).unwrap().expect("an app is picked").unwrap();
        assert!(there.elements.len() < 3, "this is a list: {there:#?}");
        there.element_at(x, y).map(|el| el.label.clone())
    };
    assert_eq!(meets(city).as_deref(), Some("City"));
    assert_eq!(unsafe { GetForegroundWindow() }, stage.app);
    // Mini stays on top. This window belongs to the program that looks, as that of Mini does.
    let [x, y, w, h] = [40, 40, 700, 500].map(units);
    unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
    assert_eq!(meets(save).as_deref(), Some("Save it"));
    let gets_a_click = unsafe { GetAncestor(WindowFromPoint(POINT { x: save.0, y: save.1 }), GA_ROOT) };
    assert_eq!(gets_a_click, stage.front, "the person can use all of Mini again");
    assert_eq!(stage.noticed(), "", "nothing was pressed");
}

/// An app that is not in front does not tell what has the focus in it.
#[test]
#[ignore = "opens windows"]
fn the_picked_app_tells_what_a_key_goes_to_once_it_is_reached() {
    let stage = Stage::forms().picked();
    let focused = |seen: SemanticTree| {
        let mut names: Vec<_> = seen.elements.into_iter().filter(|el| el.focused).map(|el| el.label).collect();
        names.dedup();
        names
    };
    let title = unsafe { text_of(stage.app) };
    assert_eq!(focused(block_on(stage.target.look(&[])).unwrap()), [""; 0], "this is not in the picked app");
    let there = block_on(stage.target.reach(&[])).unwrap().expect("an app is picked").unwrap();
    assert_eq!(unsafe { GetForegroundWindow() }, stage.app);
    assert_eq!(focused(there), ["Ask"]);
    assert_eq!(unsafe { text_of(stage.app) }, title, "it only comes to the front");
}

/// Mini says so instead, and the order ends.
#[test]
#[ignore = "opens windows"]
fn a_step_that_another_app_would_get_is_not_sent() {
    let stage = Stage::set().picked();
    let (city, save) = (stage.find("City").bounds.center(), stage.find("Save it").bounds.center());
    let beside = stage.refused(click((units(900), units(700))));
    assert!(beside.contains(automater_os_control::APP_OUT_OF_REACH), "{beside}");
    // Some windows stay on top, whichever app is in front.
    let _stranger = Stranger::over(place_of(stage.front));
    stage.refused(click(city));
    stage.refused(Command::Drag { x1: save.0, y1: save.1, x2: city.0, y2: city.1 });
    stage.refused(Command::HoldMouse { button: MouseButton::Left });
    assert_eq!(stage.noticed(), "");
    // Beside that window the app gets the click. A window that lets clicks through is in
    // nobody's way: on such a one Mini shows what it does.
    let show = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    let overlay = unsafe {
        let overlay =
            CreateWindowExW(show, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 1000, 700, None, None, None, None).unwrap();
        SetLayeredWindowAttributes(overlay, COLORREF(0), 90, LWA_ALPHA).unwrap();
        let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
        overlay
    };
    assert!(stage.execute(click(save)).ok);
    assert_eq!(stage.noticed(), format!("[{SAVE}]"));
    unsafe { DestroyWindow(overlay) }.unwrap();
}

/// Another app can open over the place while the picked one comes to the front.
#[test]
#[ignore = "opens windows"]
fn what_opens_over_the_picked_app_while_it_comes_forward_gets_nothing() {
    // At once, and while Mini waits until the app takes all that it gets.
    for after in [0, 40] {
        let stage = Stage::set().picked();
        let city = stage.find("City").bounds.center();
        let [left, top, right, bottom] = [760, 600, 900, 700].map(units);
        let stranger = Stranger::over(RECT { left, top, right, bottom });
        let (app, other) = (stage.app.0 as usize, stranger.1.0 as usize);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                until("the picked app in front", || unsafe { GetForegroundWindow() }.0 as usize == app);
                std::thread::sleep(Duration::from_millis(after));
                let (over, as_it_is) = (HWND(other as *mut _), SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                unsafe { SetWindowPos(over, None, city.0 - 30, city.1 - 60, 0, 0, as_it_is) }.unwrap();
            });
            let why = stage.refused(click(city));
            assert!(why.contains(automater_os_control::APP_OUT_OF_REACH), "{why}");
        });
        assert_eq!(stage.noticed(), "", "the other app opened {after} ms later");
    }
}

/// Who asks what is at a place and gets an answer does not know yet that it was still the app.
#[test]
#[ignore = "opens windows"]
fn a_look_during_which_the_picked_app_goes_away_does_not_count() {
    let stage = Stage::set().picked();
    let empty = (units(600), units(400));
    block_on(stage.target.reach(&[empty])).unwrap().expect("an app is picked").unwrap();
    unsafe { SendMessageW(stage.app, BE_SHY, None, None) };
    let why = block_on(stage.target.reach(&[empty])).expect_err("the app is not there any more").to_string();
    assert!(why.contains(automater_os_control::APP_OUT_OF_REACH), "{why}");
}

/// Windows gives the number of a closed window to a new one, and that can belong to anybody.
#[test]
#[ignore = "opens windows"]
fn a_window_that_belongs_to_another_program_by_now_is_not_read_and_gets_nothing() {
    let mut stage = Stage::set().picked();
    let save = stage.find("Save it").bounds.center();
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(stage.app, Some(&mut pid)) };
    let mut closed = process_identity(pid).unwrap();
    closed.start_time_ns -= 1;
    let driver = NativePlatformDriver::for_app(stage.seat.clone(), stage.app.0 as usize as u64, closed);
    stage.target = LocalDesktopTarget::new("local", driver);
    let read = stage.read();
    assert_eq!((read.target_app, read.elements.len()), (None, 0));
    stage.refused(click(save));
    stage.refused(Command::Type { text: "!".into() });
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front, "the other program came to the front");
}

/// Mini itself stays on top, and the person gives the order in it. What the app has under it
/// can be used all the same, also while the app is busy.
#[test]
#[ignore = "opens windows"]
fn a_step_goes_through_the_window_of_mini_itself() {
    let stage = Stage::set().picked();
    let (save, long) = (stage.find("Save it").bounds.center(), stage.find("Story").bounds.center());
    let top = || stage.ask(LONG, windows::Win32::UI::Controls::EM_GETFIRSTVISIBLELINE);
    // This window belongs to the program that sends the click, as that of Mini does.
    let [x, y, w, h] = [40, 40, 700, 500].map(units);
    unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
    let gets = |(x, y)| unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    for busy in [0, 700] {
        assert_eq!(gets(save), stage.front, "Mini is not on top");
        unsafe { PostMessageW(Some(stage.app), BE_BUSY, WPARAM(busy), LPARAM(0)) }.unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(stage.execute(click(save)).ok);
        std::thread::sleep(Duration::from_millis(1000));
        assert_eq!(stage.noticed(), format!("[{SAVE}]"), "the app was busy for {busy} ms");
    }
    assert!(stage.execute(Command::Scroll { x: long.0, y: long.1, dx: 0, dy: 360 }).ok);
    until("the text to move", || top() > 0);
    // From one place under Mini to another one.
    let words = place_of(stage.part(LONG));
    let row = words.top + 8;
    assert!(stage.execute(Command::Drag { x1: words.left + 6, y1: row, x2: words.left + 60, y2: row }).ok);
    until("the text to be marked", || {
        let marked = stage.ask(LONG, windows::Win32::UI::Controls::EM_GETSEL) as u32;
        marked >> 16 > marked & 0xffff
    });
    // The person can use all of Mini again.
    for place in [save, long, (words.left + 6, row), (words.left + 60, row)] {
        assert_eq!(gets(place), stage.front, "a click on Mini at {place:?} goes somewhere else");
    }
}

/// Windows decides who gets a click only when the app comes to it. Mini opens after an order or
/// during it, and lies over the place then. An app with many small jobs seems to be free between
/// two of them.
#[test]
#[ignore = "opens windows"]
fn a_busy_app_gets_its_click_although_mini_opens_over_the_place() {
    for drive in [Stage::picked, Stage::everywhere] {
        let stage = drive(Stage::set());
        let save = stage.middle(SAVE);
        let front = stage.front.0 as usize;
        let mini_at = |left| {
            let [x, y, w, h] = [left, 40, 300, 500].map(units);
            unsafe { SetWindowPos(HWND(front as *mut _), Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
        };
        let (one, many) = (vec![700], (0..60).map(|job| job * 7 % 25).collect::<Vec<_>>());
        for (jobs, during) in [(&one, false), (&one, true), (&many, false)] {
            mini_at(700);
            for job in jobs {
                unsafe { PostMessageW(Some(stage.app), BE_BUSY, WPARAM(*job), LPARAM(0)) }.unwrap();
            }
            std::thread::sleep(Duration::from_millis(50));
            std::thread::scope(|scope| {
                if during {
                    scope.spawn(|| {
                        std::thread::sleep(Duration::from_millis(200));
                        mini_at(40);
                    });
                }
                assert!(stage.execute(click(save)).ok);
                mini_at(40);
            });
            std::thread::sleep(Duration::from_millis(1000));
            let told = format!("{} jobs, Mini opened during the step: {during}", jobs.len());
            assert_eq!(stage.noticed(), format!("[{SAVE}]"), "{told}");
        }
    }
}

/// Mini opens by itself while an order runs, and that can be between its last look at the place
/// and the click.
#[test]
#[ignore = "opens windows"]
fn a_click_reaches_the_app_although_mini_opens_right_before_it() {
    for drive in [Stage::picked, Stage::everywhere] {
        let stage = drive(Stage::set());
        let save = stage.middle(SAVE);
        // Its bar is above the place or below it, and opens towards the middle of the screen.
        for (bar, open) in [([40, 40, 700, 60], [40, 40, 700, 500]), ([40, 560, 700, 60], [40, 60, 700, 560])] {
            let [x, y, w, h] = bar.map(units);
            unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
            *OPENS.lock().unwrap() = Some((stage.front.0 as usize, open.map(units)));
            assert!(stage.execute(click(save)).ok);
            assert_eq!(stage.noticed(), format!("[{SAVE}]"), "Mini opened from {bar:?} to {open:?}");
            // After the step the person sees all of Mini and can use it.
            let there = unsafe { GetAncestor(WindowFromPoint(POINT { x: save.0, y: save.1 }), GA_ROOT) };
            assert_eq!(there, stage.front, "Mini did not open from {bar:?} to {open:?}");
            until("the whole window of Mini", || unsafe { GetWindowRgnBox(stage.front, &mut RECT::default()) } == RGN_ERROR);
        }
    }
}

/// Windows draws the frame of a window with a shape itself, and that code gives the window a shape
/// of its own: over the hole, or after the step. It is at work while Mini paints and whenever Mini
/// comes to the front or leaves it.
#[test]
#[ignore = "opens windows"]
fn every_step_goes_through_mini_and_leaves_it_whole_while_it_paints() {
    const STEPS: usize = 30;
    for drive in [Stage::picked, Stage::everywhere] {
        let stage = drive(Stage::set());
        let save = stage.middle(SAVE);
        let [x, y, w, h] = [40, 40, 700, 500].map(units);
        unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
        PAINTS.store(true, Ordering::SeqCst);
        let _ = unsafe { InvalidateRect(Some(stage.front), None, true) };
        let as_before = || unsafe {
            let mut frame = BOOL(0);
            let size = size_of::<BOOL>() as u32;
            DwmGetWindowAttribute(stage.front, DWMWA_NCRENDERING_ENABLED, &mut frame as *mut _ as *mut _, size).unwrap();
            frame.as_bool() && GetWindowRgnBox(stage.front, &mut RECT::default()) == RGN_ERROR
        };
        for step in 1..=STEPS {
            assert!(stage.seat.try_claim(now_ms(), true).unwrap());
            stage.front_comes_back();
            let there = block_on(stage.target.reach(&[save])).unwrap_or_else(|error| panic!("look {step}: {error}"));
            let there = there.expect("a look").unwrap();
            let meets = there.element_at(save.0, save.1).map(|el| el.label.as_str());
            assert_eq!(meets, Some("Save it"), "look {step}: {there:#?}");
            until("Mini to be whole after a look", as_before);
            stage.front_comes_back();
            assert!(stage.execute(click(save)).ok, "step {step}");
            until("Mini to be whole after a step", as_before);
        }
        PAINTS.store(false, Ordering::SeqCst);
        assert_eq!(stage.noticed(), format!("[{SAVE}]").repeat(STEPS));
    }
}

/// Who asks Windows for the control at a place gets one of Mini if the shape of Mini cannot be read
/// just then. That happens whenever Mini paints, and here because another one reads it as well.
#[test]
#[ignore = "opens windows"]
fn a_look_through_mini_tells_about_the_app_and_never_about_mini() {
    for drive in [Stage::picked, Stage::everywhere] {
        let stage = drive(Stage::set());
        let save = stage.middle(SAVE);
        let [x, y, w, h] = [40, 40, 700, 500].map(units);
        unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
        let (front, done) = (stage.front.0 as usize, AtomicBool::new(false));
        let looks: Vec<_> = std::thread::scope(|scope| {
            scope.spawn(|| unsafe {
                let shape = CreateRectRgn(0, 0, 0, 0);
                while !done.load(Ordering::SeqCst) {
                    GetWindowRgn(HWND(front as *mut _), shape);
                }
            });
            let looks = (0..100).map(|_| block_on(stage.target.reach(&[save]))).collect();
            done.store(true, Ordering::SeqCst);
            looks
        });
        for (look, there) in looks.into_iter().enumerate() {
            let there = there.unwrap().expect("a look").unwrap();
            let meets = there.element_at(save.0, save.1).map(|el| el.label.as_str());
            assert_eq!(meets, Some("Save it"), "look {look}: {there:#?}");
        }
    }
}

/// On the whole screen any app may get a step, and only Mini itself is in the way: with what stays
/// on top, and with its settings, which do not. It has the keyboard after an order was typed in it.
#[test]
#[ignore = "opens windows"]
fn on_the_whole_screen_a_step_goes_through_every_window_of_mini() {
    let stage = Stage::set().everywhere();
    let (save, words) = (stage.middle(SAVE), place_of(stage.part(LONG)));
    let gets = |(x, y)| unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    let whole = || unsafe { GetWindowRgnBox(stage.front, &mut RECT::default()) } == RGN_ERROR;
    let top = || stage.ask(LONG, windows::Win32::UI::Controls::EM_GETFIRSTVISIBLELINE);
    let [x, y, w, h] = [40, 40, 800, 500].map(units);
    for above in [HWND_NOTOPMOST, HWND_TOPMOST] {
        stage.front_comes_back();
        unsafe { SetWindowPos(stage.front, Some(above), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
        assert_eq!(gets(save), stage.front, "Mini is not over the place");
        assert!(stage.execute(click(save)).ok);
        assert_eq!(stage.noticed(), format!("[{SAVE}]"));
        until("the whole window of Mini", whole);
        // "Scroll down" comes with the place of the pointer. That is on Mini and beside the app.
        stage.front_comes_back();
        unsafe { SetCursorPos(units(777), units(333)) }.unwrap();
        let (x, y) = stage.target.pointer_position().unwrap().expect("a place");
        let scroll = |dy| assert!(stage.execute(Command::Scroll { x, y, dx: 0, dy }).ok);
        assert_eq!(top(), 0);
        scroll(120);
        until("the text to move", || top() > 0);
        // Its undo names the same place, wherever on Mini the pointer is by now.
        stage.front_comes_back();
        unsafe { SetCursorPos(units(760), units(300)) }.unwrap();
        stage.target.pointer_position().unwrap();
        scroll(-120);
        until("the text to move back", || top() == 0);
        // From one place under Mini to another one.
        stage.front_comes_back();
        let row = words.top + 8;
        assert!(stage.execute(Command::Drag { x1: words.left + 6, y1: row, x2: words.left + 60, y2: row }).ok);
        until("the text to be marked", || {
            let marked = stage.ask(LONG, windows::Win32::UI::Controls::EM_GETSEL) as u32;
            marked >> 16 > marked & 0xffff
        });
        until("the whole window of Mini", whole);
    }
}

/// "Click" comes with the place of the pointer. Who has that on Mini cannot see what lies under
/// it. Mini can also open there only afterwards, and then what is under it was meant.
#[test]
#[ignore = "opens windows"]
fn a_click_at_the_pointer_does_not_press_what_mini_hides() {
    let stage = Stage::set().everywhere();
    let save = stage.middle(SAVE);
    let mini_at = |place: [i32; 4]| {
        let [x, y, w, h] = place.map(units);
        unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
    };
    let (over, aside) = ([40, 40, 800, 500], [700, 40, 100, 500]);
    let pointer = || stage.target.pointer_position().unwrap().expect("a place");
    unsafe { SetCursorPos(save.0, save.1) }.unwrap();
    mini_at(over);
    let there = pointer();
    let refused = block_on(stage.target.reach(&[there])).expect_err("a look under Mini").to_string();
    assert_eq!(refused, automater_os_control::MINI_IN_THE_WAY);
    assert_eq!(stage.refused(click(there)), automater_os_control::MINI_IN_THE_WAY);
    mini_at(aside);
    let there = pointer();
    mini_at(over);
    assert!(stage.execute(click(there)).ok);
    // A step left the pointer there now, and not the person.
    assert!(stage.execute(click(pointer())).ok);
    assert_eq!(stage.noticed(), format!("[{SAVE}]").repeat(2));
    // The person can move it to another place on Mini while a step still waits for a busy app.
    let city = stage.middle(CITY);
    unsafe { PostMessageW(Some(stage.app), BE_BUSY, WPARAM(700), LPARAM(0)) }.unwrap();
    std::thread::sleep(Duration::from_millis(50));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            unsafe { SetCursorPos(city.0, city.1) }.unwrap();
        });
        assert!(stage.execute(click(save)).ok);
    });
    assert_eq!((pointer(), stage.noticed()), (city, format!("[{SAVE}]")));
    assert_eq!(stage.refused(click(city)), automater_os_control::MINI_IN_THE_WAY);
}

/// Lite opens websites in a window of its own. To a person that is an app like any other.
#[test]
#[ignore = "opens windows"]
fn a_window_that_counts_as_an_app_is_not_passed_by() {
    let stage = Stage::set().everywhere();
    let city = stage.middle(CITY);
    let number = stage.front.0 as usize as u64;
    let shown = || block_on(NativePlatformDriver::for_other_apps(stage.seat.clone()).capture_raw(&OTHERS)).unwrap().unwrap();
    let without = shown();
    assert_eq!(stage.read().target_app, Some(unsafe { text_of(stage.app) }));
    automater_os_control::count_as_app(number, true);
    let tree = stage.read();
    let clicked = stage.execute(click(city)).ok;
    let with = shown();
    automater_os_control::count_as_app(number, false);
    assert_eq!(tree.target_app, Some(unsafe { text_of(stage.front) }), "it is in front");
    assert_eq!((clicked, stage.noticed()), (true, String::new()), "what lies under it got nothing");
    assert!(with.rgba != without.rgba, "it is in the picture");
    assert_eq!(stage.read().target_app, Some(unsafe { text_of(stage.app) }));
}

/// An order that was typed in Mini is about the app that was in use before.
#[test]
#[ignore = "opens windows"]
fn on_the_whole_screen_mini_itself_is_in_no_list_and_no_look() {
    let stage = Stage::set().everywhere();
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front);
    let tree = stage.read();
    assert_eq!(tree.target_app, Some(unsafe { text_of(stage.app) }));
    let field = place_of(stage.front_field);
    let own = tree.elements.iter().find(|el| (el.bounds.x, el.bounds.y) == (field.left, field.top));
    assert_eq!((own, tree.elements.is_empty()), (None, false), "this field is in Mini");
    // The window of Mini lies over this field.
    let city = stage.middle(CITY);
    let there = block_on(stage.target.reach(&[city])).unwrap().expect("a look").unwrap();
    assert_eq!(there.element_at(city.0, city.1).map(|el| el.label.as_str()), Some("City"), "{there:#?}");
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front, "a look brings nothing to the front");
    let gets_a_click = unsafe { GetAncestor(WindowFromPoint(POINT { x: city.0, y: city.1 }), GA_ROOT) };
    assert_eq!(gets_a_click, stage.front, "the person can use all of Mini again");
    assert_eq!(stage.noticed(), "", "nothing was pressed");
}

const WHOLE: CaptureScope = CaptureScope::WholeDisplay { display_index: 0 };
const OTHERS: CaptureScope = CaptureScope::OtherApps { display_index: 0 };

/// The model has to see what its click will reach, and that lies under Mini.
#[test]
#[ignore = "opens windows"]
fn the_picture_of_the_whole_screen_can_leave_out_mini_itself() {
    let stage = Stage::set().everywhere();
    // Another program lies over a part of the app, and Mini over both and over the desktop.
    let [left, top, right, bottom] = [330, 100, 560, 300].map(units);
    let stranger = Stranger::over(RECT { left, top, right, bottom });
    let as_it_is = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe { SetWindowPos(stranger.1, Some(HWND_NOTOPMOST), 0, 0, 0, 0, as_it_is) }.unwrap();
    let picture = |scope: &CaptureScope| {
        std::thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let picture = block_on(NativePlatformDriver::for_other_apps(stage.seat.clone()).capture_raw(scope));
        println!("a picture of {scope:?} in {:?}", started.elapsed());
        picture.unwrap().expect("a picture")
    };
    let mini_at = |[x, y, w, h]: [i32; 4]| {
        unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
        place_of(stage.front)
    };
    mini_at([-5000, 0, 100, 100]);
    let without = picture(&WHOLE);
    let mini = mini_at([200, 80, 600, 500].map(units));
    let (whole, others) = (picture(&WHOLE), picture(&OTHERS));
    let inside = |x: i32, y: i32| (mini.left..mini.right).contains(&x) && (mini.top..mini.bottom).contains(&y);
    let far = |one: u32, other: u32| {
        one.to_be_bytes().into_iter().zip(other.to_be_bytes()).any(|(one, other)| one.abs_diff(other) > 48)
    };
    let (mut all, mut wrong, mut pink, mut hidden) = (0, 0, 0, 0);
    let (right, bottom) = (whole.width as f32 * whole.scale, whole.height as f32 * whole.scale);
    for (y, x) in (0..bottom as i32).step_by(3).flat_map(|y| (0..right as i32).step_by(3).map(move |x| (y, x))) {
        let there = colour(&others, x, y);
        pink += i32::from(there == PINK);
        hidden += i32::from(colour(&whole, x, y) == PINK);
        if inside(x, y) {
            all += 1;
            wrong += i32::from(far(there, colour(&without, x, y)));
        }
    }
    println!("{wrong} of {all} pixels under Mini are not as they are without it");
    assert_eq!(pink, 0, "Mini is in the picture");
    assert!(hidden > all / 2, "Mini is not in the other picture: {hidden} of {all}");
    assert!(wrong * 20 < all, "{wrong} of {all} pixels under Mini are wrong");
    // Beside Mini it is the screen as it is.
    let app = place_of(stage.app);
    for y in (app.top..app.bottom).step_by(3) {
        assert_eq!(colour(&others, app.left + 20, y), colour(&whole, app.left + 20, y), "beside Mini at {y}");
    }
    assert_eq!(unsafe { GetForegroundWindow() }, stage.front, "a picture brings nothing to the front");
    // What another app does not let anybody have stays black under Mini as well.
    let (x, y) = (units(445), units(200));
    assert_ne!(colour(&others, x, y), 0, "the other program is not in the picture");
    for how in [WDA_MONITOR, WDA_EXCLUDEFROMCAPTURE] {
        unsafe { SendMessageW(stranger.1, BE_SECRET, Some(WPARAM(how.0 as usize)), None) };
        assert_eq!(colour(&picture(&OTHERS), x, y), 0, "a secret window is in the picture: {how:?}");
    }
    // A list that opens in the page of Mini is a window of another program, and belongs to Mini.
    unsafe {
        SetWindowLongPtrW(stranger.1, GWL_STYLE, GetWindowLongPtrW(stranger.1, GWL_STYLE) | WS_POPUP.0 as isize);
        SetWindowLongPtrW(stranger.1, GWLP_HWNDPARENT, stage.front.0 as isize);
        assert_eq!(GetAncestor(stranger.1, GA_ROOTOWNER), stage.front);
    }
    assert_eq!(colour(&picture(&OTHERS), x, y), 0xffffff, "under it is an empty field of the app");
}

/// Such an app takes clicks like any other one, so the model has to see it.
#[test]
#[ignore = "opens windows"]
fn an_app_without_a_frame_is_in_the_picture_under_mini() {
    let stage = Stage::no_frame().everywhere();
    let place = place_of(stage.app);
    let middle = ((place.left + place.right) / 2, (place.top + place.bottom) / 2);
    let [x, y, w, h] = [40, 40, 700, 500].map(units);
    unsafe { SetWindowPos(stage.front, None, x, y, w, h, SWP_NOACTIVATE) }.unwrap();
    let (name, mut nothing) = (HSTRING::from(format!("{} nothing", unsafe { text_of(stage.app) })), HWND::default());
    until("the empty window", || {
        nothing = unsafe { FindWindowW(None, &name) }.unwrap_or_default();
        unsafe { IsWindowVisible(nothing) }.as_bool()
    });
    assert!(place_of(nothing).right >= x + w, "it covers Mini and the app: {:?}", place_of(nothing));
    let driver = NativePlatformDriver::for_other_apps(stage.seat.clone());
    let top = |window: HWND, order: HWND| {
        let as_it_is = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(window, Some(order), 0, 0, 0, 0, as_it_is) }.unwrap();
    };
    let shows = || {
        std::thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let picture = block_on(driver.capture_raw(&OTHERS)).unwrap().expect("a picture");
        println!("a picture with an empty window in {:?}", started.elapsed());
        colour(&picture, middle.0, middle.1)
    };
    for (on_top, what) in [(stage.front, "Mini"), (nothing, "the empty window")] {
        top(on_top, HWND_TOPMOST);
        assert_eq!(shows(), 0x00ff00, "on top is {what}");
    }
    let click_it = |times: usize| {
        assert!(stage.execute(click(middle)).ok);
        until("the click", || unsafe { text_of(stage.app) }.ends_with(&" [clicked]".repeat(times)));
    };
    click_it(1);
    // What the empty window shows now lies under another program, so nobody sees it.
    top(nothing, HWND_NOTOPMOST);
    let _other = Stranger::over(RECT { right: place.left + units(80), bottom: place.top + units(80), ..place });
    top(stage.front, HWND_TOPMOST);
    assert_eq!(shows(), 0x00ff00, "the sign is hidden");
    click_it(2);
    assert_eq!(shows(), 0, "the app is secret, and nobody sees what lies behind it");
}

/// An app that is busy or hangs draws nothing, and the person works in another one.
#[test]
#[ignore = "opens windows"]
fn an_app_that_hangs_under_mini_does_not_hold_up_the_picture() {
    let stage = Stage::set().everywhere();
    let [x, y, w, h] = [80, 80, 500, 400].map(units);
    unsafe { SetWindowPos(stage.front, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE) }.unwrap();
    let place = place_of(stage.app);
    let _other = Stranger::in_use(RECT { left: place.right, right: place.right + 200, ..place });
    unsafe { PostMessageW(Some(stage.app), BE_BUSY, WPARAM(4000), LPARAM(0)) }.unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    let driver = NativePlatformDriver::for_other_apps(stage.seat.clone());
    let picture = block_on(driver.capture_raw(&OTHERS)).unwrap().expect("a picture");
    let took = started.elapsed();
    println!("a picture with an app that hangs in {took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    let (x, y) = stage.middle(CITY);
    assert_eq!(colour(&picture, x, y), 0, "nobody knows what is there");
}

/// Windows lets a program take the front only when the last input came from it. The person may
/// work in another app while Mini carries out the order.
#[test]
#[ignore = "opens windows"]
fn the_picked_app_comes_to_the_front_while_the_person_uses_another_one() {
    let stage = Stage::set().picked();
    let save = stage.find("Save it").bounds.center();
    for (step, told) in [(Command::Type { text: "!".into() }, "[33]".to_string()), (click(save), format!("[{SAVE}]"))] {
        let _stranger = Stranger::in_use(place_of(stage.app));
        assert!(stage.execute(step).ok);
        assert_eq!(stage.noticed(), told);
    }
}

/// The person stops everything while the step, or the check before it, still waits for the app to
/// come forward.
#[test]
#[ignore = "opens windows"]
fn a_stop_ends_a_step_that_waits_for_the_picked_app() {
    let stage = Stage::set().picked();
    let city = stage.find("City").bounds.center();
    let target = &stage.target;
    let step = || VerifiedCommand { command: click(city), mode: stage.mode, observation_id: None, ax_only: false };
    for (checks, stays) in [(true, false), (false, false), (false, true)] {
        let stranger = Stranger::over(place_of(stage.front));
        let stopped = std::thread::scope(|scope| {
            let waits = scope.spawn(|| match checks {
                true => block_on(target.reach(&[city])).map(drop),
                false => block_on(target.execute(step())).map(drop),
            });
            std::thread::sleep(Duration::from_millis(300));
            block_on(target.stop_all()).unwrap();
            // From now on the app could be reached, unless the other one stays.
            let _over = stays.then_some(stranger);
            waits.join().unwrap().expect_err("it went on").to_string()
        });
        assert_eq!(stopped, "Control was stopped before this step was finished.");
        assert_eq!(stage.noticed(), "");
        assert_ne!(pointer(), city);
    }
}
