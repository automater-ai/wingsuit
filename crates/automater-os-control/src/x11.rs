// SPDX-License-Identifier: Apache-2.0
//! First-party, zero-dependency pure-Rust X11 wire protocol client for Linux.
//!
//! Speaks X11 core protocol + `XTEST`, `SHAPE`, and `Composite` extensions directly
//! over Unix domain (filesystem or Linux abstract) or TCP sockets, with `MIT-MAGIC-COOKIE-1`
//! `~/.Xauthority` authentication. Uses private per-connection checked errors with no
//! process-wide Xlib error handler and no fatal `XIOError` process exits.

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixStream};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Sentinel X11 resource / atom ID representing `None`.
pub const NONE: u32 = 0;
/// Sentinel timestamp representing `CurrentTime`.
pub const CURRENT_TIME: u32 = 0;
/// Sentinel visual / class value meaning `CopyFromParent`.
pub const COPY_FROM_PARENT: u32 = 0;
/// Sentinel depth value meaning `CopyFromParent`.
pub const COPY_DEPTH_FROM_PARENT: u8 = 0;

/// Predefined X11 core atoms (`Xatom.h`).
pub mod atom {
    pub const ANY: u32 = 0;
    pub const ATOM: u32 = 4;
    pub const CARDINAL: u32 = 6;
    pub const STRING: u32 = 31;
    pub const WINDOW: u32 = 33;
    pub const WM_NAME: u32 = 39;
    pub const WM_CLASS: u32 = 67;
}

/// X11 event mask bits (`X.h`).
pub mod event_mask {
    pub const KEY_PRESS: u32 = 1 << 0;
    pub const KEY_RELEASE: u32 = 1 << 1;
    pub const BUTTON_PRESS: u32 = 1 << 2;
    pub const BUTTON_RELEASE: u32 = 1 << 3;
    pub const SUBSTRUCTURE_NOTIFY: u32 = 1 << 19;
    pub const SUBSTRUCTURE_REDIRECT: u32 = 1 << 20;
}

/// X11 key and pointer button modifier mask bits (`X.h`).
pub mod key_but_mask {
    pub const SHIFT: u16 = 1 << 0;
    pub const LOCK: u16 = 1 << 1;
    pub const CONTROL: u16 = 1 << 2;
    pub const MOD1: u16 = 1 << 3;
    pub const MOD2: u16 = 1 << 4;
    pub const MOD3: u16 = 1 << 5;
    pub const MOD4: u16 = 1 << 6;
    pub const MOD5: u16 = 1 << 7;
    pub const BUTTON1: u16 = 1 << 8;
    pub const BUTTON2: u16 = 1 << 9;
    pub const BUTTON3: u16 = 1 << 10;
    pub const BUTTON4: u16 = 1 << 11;
    pub const BUTTON5: u16 = 1 << 12;
}

// Core X11 request opcodes (`Xproto.h`).
const OP_CREATE_WINDOW: u8 = 1;
const OP_CHANGE_WINDOW_ATTRIBUTES: u8 = 2;
const OP_GET_WINDOW_ATTRIBUTES: u8 = 3;
const OP_DESTROY_WINDOW: u8 = 4;
const OP_MAP_WINDOW: u8 = 8;
const OP_UNMAP_WINDOW: u8 = 10;
const OP_CONFIGURE_WINDOW: u8 = 12;
const OP_GET_GEOMETRY: u8 = 14;
const OP_QUERY_TREE: u8 = 15;
const OP_INTERN_ATOM: u8 = 16;
const OP_CHANGE_PROPERTY: u8 = 18;
const OP_DELETE_PROPERTY: u8 = 19;
const OP_GET_PROPERTY: u8 = 20;
const OP_SET_SELECTION_OWNER: u8 = 22;
const OP_GET_SELECTION_OWNER: u8 = 23;
const OP_SEND_EVENT: u8 = 25;
const OP_QUERY_POINTER: u8 = 38;
const OP_TRANSLATE_COORDS: u8 = 40;
const OP_WARP_POINTER: u8 = 41;
const OP_SET_INPUT_FOCUS: u8 = 42;
const OP_GET_INPUT_FOCUS: u8 = 43;
const OP_QUERY_KEYMAP: u8 = 44;
const OP_CLEAR_AREA: u8 = 61;
const OP_GET_IMAGE: u8 = 73;
const OP_QUERY_EXTENSION: u8 = 98;
const OP_CHANGE_KEYBOARD_MAPPING: u8 = 100;
const OP_GET_KEYBOARD_MAPPING: u8 = 101;
const OP_CHANGE_KEYBOARD_CONTROL: u8 = 102;

// Extension minor opcodes.
const XTEST_FAKE_INPUT: u8 = 2;
const SHAPE_RECTANGLES: u8 = 1;
const SHAPE_GET_RECTANGLES: u8 = 8;
const COMPOSITE_QUERY_VERSION: u8 = 0;
const COMPOSITE_REDIRECT_WINDOW: u8 = 1;
const COMPOSITE_UNREDIRECT_WINDOW: u8 = 3;
const COMPOSITE_NAME_WINDOW_PIXMAP: u8 = 6;
const COMPOSITE_GET_OVERLAY_WINDOW: u8 = 7;
const COMPOSITE_RELEASE_OVERLAY_WINDOW: u8 = 8;

// Core X11 error codes (`X.h`).
const ERR_BAD_VALUE: u8 = 2;
const ERR_BAD_WINDOW: u8 = 3;
const ERR_BAD_MATCH: u8 = 8;
const ERR_BAD_DRAWABLE: u8 = 9;
const ERR_BAD_ACCESS: u8 = 10;
const ERR_BAD_LENGTH: u8 = 16;

// CreateWindow / ChangeWindowAttributes value mask bits.
const CW_BACK_PIXEL: u32 = 1 << 1;
const CW_OVERRIDE_REDIRECT: u32 = 1 << 9;
const CW_EVENT_MASK: u32 = 1 << 11;

// ConfigureWindow value mask bits.
const CFG_X: u16 = 1 << 0;
const CFG_Y: u16 = 1 << 1;
const CFG_WIDTH: u16 = 1 << 2;
const CFG_HEIGHT: u16 = 1 << 3;
const CFG_BORDER_WIDTH: u16 = 1 << 4;
const CFG_SIBLING: u16 = 1 << 5;
const CFG_STACK_MODE: u16 = 1 << 6;

// ChangeKeyboardControl value mask bits.
const KB_AUTO_REPEAT_MODE: u32 = 1 << 7;

// Event opcodes.
const EV_KEY_PRESS: u8 = 2;
const EV_KEY_RELEASE: u8 = 3;
const EV_BUTTON_PRESS: u8 = 4;
const EV_BUTTON_RELEASE: u8 = 5;
const EV_MOTION_NOTIFY: u8 = 6;
const EV_CLIENT_MESSAGE: u8 = 33;
const EV_MAPPING_NOTIFY: u8 = 34;
const EV_GENERIC_EVENT: u8 = 35;

const Z_PIXMAP: u8 = 2;
const MAX_REPLY_BYTES: usize = 256 * 1024 * 1024;
const DEFAULT_GET_PROPERTY_LONG_LEN: u32 = 0x0010_0000;

/// Typed X11 client and protocol errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum X11Error {
    /// X11 `BadMatch` (error code 8), e.g. `GetImage` on a rootless XWayland root.
    BadMatch,
    /// X11 `BadWindow` (error code 3), e.g. window already closed.
    BadWindow,
    /// X11 `BadDrawable` (error code 9).
    BadDrawable,
    /// X11 `BadValue` (error code 2).
    BadValue,
    /// X11 `BadAccess` (error code 10).
    BadAccess,
    /// Any other X11 protocol error code.
    Protocol(u8),
    /// X11 display, extension, or setup unavailable.
    Unavailable(String),
    /// Underlying socket / framing I/O failure (including server disconnect).
    Io(String),
}

impl X11Error {
    fn from_protocol(code: u8) -> Self {
        match code {
            ERR_BAD_VALUE => Self::BadValue,
            ERR_BAD_WINDOW => Self::BadWindow,
            ERR_BAD_MATCH => Self::BadMatch,
            ERR_BAD_DRAWABLE => Self::BadDrawable,
            ERR_BAD_ACCESS => Self::BadAccess,
            other => Self::Protocol(other),
        }
    }
}

impl fmt::Display for X11Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMatch => write!(f, "X11 protocol error: BadMatch"),
            Self::BadWindow => write!(f, "X11 protocol error: BadWindow"),
            Self::BadDrawable => write!(f, "X11 protocol error: BadDrawable"),
            Self::BadValue => write!(f, "X11 protocol error: BadValue"),
            Self::BadAccess => write!(f, "X11 protocol error: BadAccess"),
            Self::Protocol(code) => write!(f, "X11 protocol error code {code}"),
            Self::Unavailable(msg) => write!(f, "X11 unavailable: {msg}"),
            Self::Io(msg) => write!(f, "X11 I/O error: {msg}"),
        }
    }
}

impl std::error::Error for X11Error {}

impl From<std::io::Error> for X11Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Byte order of server image pixel data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageOrder {
    LsbFirst = 0,
    MsbFirst = 1,
}

/// Window class (`CopyFromParent`, `InputOutput`, or `InputOnly`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowClass {
    CopyFromParent = 0,
    InputOutput = 1,
    InputOnly = 2,
}

impl WindowClass {
    fn from_wire(v: u16) -> Self {
        match v {
            1 => Self::InputOutput,
            2 => Self::InputOnly,
            _ => Self::CopyFromParent,
        }
    }
}

/// Window map state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapState {
    Unmapped = 0,
    Unviewable = 1,
    Viewable = 2,
}

impl MapState {
    fn from_wire(v: u8) -> Self {
        match v {
            1 => Self::Unviewable,
            2 => Self::Viewable,
            _ => Self::Unmapped,
        }
    }
}

/// Window stacking mode for `ConfigureWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackMode {
    Above = 0,
    Below = 1,
    TopIf = 2,
    BottomIf = 3,
    Opposite = 4,
}

/// Input focus revert policy for `SetInputFocus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFocus {
    None = 0,
    PointerRoot = 1,
    Parent = 2,
}

/// Keyboard auto-repeat mode for `ChangeKeyboardControl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoRepeatMode {
    Off = 0,
    On = 1,
    Default = 2,
}

/// Property update mode for `ChangeProperty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropMode {
    Replace = 0,
    Prepend = 1,
    Append = 2,
}

/// X11 SHAPE extension operation (`SO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeOp {
    Set = 0,
    Union = 1,
    Intersect = 2,
    Subtract = 3,
    Invert = 4,
}

/// X11 SHAPE extension region kind (`SK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeKind {
    Bounding = 0,
    Clip = 1,
    Input = 2,
}

/// Rectangle clip ordering for `ShapeRectangles`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipOrdering {
    Unsorted = 0,
    YSorted = 1,
    YXSorted = 2,
    YXBanded = 3,
}

/// X11 Composite extension redirect update mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeUpdate {
    Automatic = 0,
    Manual = 1,
}

/// X11 wire rectangle (`xRectangle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct X11Rect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// Result of `GetGeometry`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowGeometry {
    pub root: u32,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub border_width: u16,
    pub depth: u8,
}

/// Combined window attributes and geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowAttributes {
    pub map_state: MapState,
    pub class: WindowClass,
    pub override_redirect: bool,
    pub visual: u32,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub depth: u8,
}

/// Full reply from `TranslateCoordinates`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranslatedCoords {
    pub same_screen: bool,
    pub child: u32,
    pub dst_x: i16,
    pub dst_y: i16,
}

/// Full reply from `QueryPointer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointerState {
    pub same_screen: bool,
    pub root: u32,
    pub child: u32,
    pub root_x: i16,
    pub root_y: i16,
    pub win_x: i16,
    pub win_y: i16,
    pub mask: u16,
}

impl PointerState {
    /// Returns `true` if mouse button 1 (`Button1Mask`) is currently held down.
    pub fn button1_down(&self) -> bool {
        (self.mask & key_but_mask::BUTTON1) != 0
    }
}

/// Full reply from `QueryTree`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryTreeReply {
    pub root: u32,
    pub parent: u32,
    pub children: Vec<u32>,
}

/// Full reply from `GetProperty`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PropertyReply {
    pub format: u8,
    pub prop_type: u32,
    pub bytes_after: u32,
    pub value: Vec<u8>,
}

/// Raw `ZPixmap` reply from `GetImage`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawImage {
    pub depth: u8,
    pub visual: u32,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

/// Reply from `QueryExtension`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtensionInfo {
    pub present: bool,
    pub major_opcode: u8,
    pub first_event: u8,
    pub first_error: u8,
}

/// Reply from `GetKeyboardMapping`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyboardMapping {
    pub keysyms_per_keycode: u8,
    pub keysyms: Vec<u32>,
}

/// Optional attributes for `CreateWindow` and `ChangeWindowAttributes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowAttrs {
    pub background_pixel: Option<u32>,
    pub override_redirect: Option<bool>,
    pub event_mask: Option<u32>,
}

impl WindowAttrs {
    pub const fn new() -> Self {
        Self {
            background_pixel: None,
            override_redirect: None,
            event_mask: None,
        }
    }

    pub const fn background_pixel(mut self, pixel: u32) -> Self {
        self.background_pixel = Some(pixel);
        self
    }

    pub const fn override_redirect(mut self, value: bool) -> Self {
        self.override_redirect = Some(value);
        self
    }

    pub const fn event_mask(mut self, mask: u32) -> Self {
        self.event_mask = Some(mask);
        self
    }

    fn encode_into(&self, out: &mut Vec<u8>) -> u32 {
        let mut mask = 0u32;
        if let Some(bg) = self.background_pixel {
            mask |= CW_BACK_PIXEL;
            put_u32(out, bg);
        }
        if let Some(or) = self.override_redirect {
            mask |= CW_OVERRIDE_REDIRECT;
            put_u32(out, u32::from(or));
        }
        if let Some(ev) = self.event_mask {
            mask |= CW_EVENT_MASK;
            put_u32(out, ev);
        }
        mask
    }
}

/// Optional parameters for `ConfigureWindow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfigureWindow {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub border_width: Option<u32>,
    pub sibling: Option<u32>,
    pub stack_mode: Option<StackMode>,
}

impl ConfigureWindow {
    pub const fn new() -> Self {
        Self {
            x: None,
            y: None,
            width: None,
            height: None,
            border_width: None,
            sibling: None,
            stack_mode: None,
        }
    }

    pub const fn x(mut self, x: i32) -> Self {
        self.x = Some(x);
        self
    }

    pub const fn y(mut self, y: i32) -> Self {
        self.y = Some(y);
        self
    }

    pub const fn width(mut self, width: u32) -> Self {
        self.width = Some(width);
        self
    }

    pub const fn height(mut self, height: u32) -> Self {
        self.height = Some(height);
        self
    }

    pub const fn border_width(mut self, border_width: u32) -> Self {
        self.border_width = Some(border_width);
        self
    }

    pub const fn sibling(mut self, sibling: u32) -> Self {
        self.sibling = Some(sibling);
        self
    }

    pub const fn stack_mode(mut self, mode: StackMode) -> Self {
        self.stack_mode = Some(mode);
        self
    }

    fn encode_into(&self, out: &mut Vec<u8>) -> Result<u16, X11Error> {
        let mut mask = 0u16;
        if let Some(x) = self.x {
            let x16 = checked_i16(x)?;
            mask |= CFG_X;
            put_u32(out, i32::from(x16) as u32);
        }
        if let Some(y) = self.y {
            let y16 = checked_i16(y)?;
            mask |= CFG_Y;
            put_u32(out, i32::from(y16) as u32);
        }
        if let Some(w) = self.width {
            let w16 = u16::try_from(w).map_err(|_| X11Error::BadValue)?;
            mask |= CFG_WIDTH;
            put_u32(out, u32::from(w16));
        }
        if let Some(h) = self.height {
            let h16 = u16::try_from(h).map_err(|_| X11Error::BadValue)?;
            mask |= CFG_HEIGHT;
            put_u32(out, u32::from(h16));
        }
        if let Some(bw) = self.border_width {
            let bw16 = u16::try_from(bw).map_err(|_| X11Error::BadValue)?;
            mask |= CFG_BORDER_WIDTH;
            put_u32(out, u32::from(bw16));
        }
        if let Some(sib) = self.sibling {
            mask |= CFG_SIBLING;
            put_u32(out, sib);
        }
        if let Some(sm) = self.stack_mode {
            mask |= CFG_STACK_MODE;
            put_u32(out, sm as u32);
        }
        Ok(mask)
    }
}

/// Decoded X11 key or button input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub detail: u8,
    pub window: u32,
    pub root_x: i16,
    pub root_y: i16,
    pub event_x: i16,
    pub event_y: i16,
    pub state: u16,
}

/// Decoded X11 `ClientMessage` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientMessageData {
    pub format: u8,
    pub window: u32,
    pub msg_type: u32,
    pub data: [u8; 20],
}

/// Decoded X11 server event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum X11Event {
    KeyPress(InputEvent),
    KeyRelease(InputEvent),
    ButtonPress(InputEvent),
    ButtonRelease(InputEvent),
    ClientMessage(ClientMessageData),
    MappingNotify {
        request: u8,
        first_keycode: u8,
        count: u8,
    },
    Other(u8),
}

impl X11Event {
    fn decode(raw: [u8; 32]) -> Self {
        let code = raw[0] & 0x7f;
        let input = || InputEvent {
            detail: raw[1],
            window: get_u32(&raw, 12),
            root_x: get_i16(&raw, 20),
            root_y: get_i16(&raw, 22),
            event_x: get_i16(&raw, 24),
            event_y: get_i16(&raw, 26),
            state: get_u16(&raw, 28),
        };
        match code {
            EV_KEY_PRESS => Self::KeyPress(input()),
            EV_KEY_RELEASE => Self::KeyRelease(input()),
            EV_BUTTON_PRESS => Self::ButtonPress(input()),
            EV_BUTTON_RELEASE => Self::ButtonRelease(input()),
            EV_CLIENT_MESSAGE => {
                let mut data = [0u8; 20];
                data.copy_from_slice(&raw[12..32]);
                Self::ClientMessage(ClientMessageData {
                    format: raw[1],
                    window: get_u32(&raw, 4),
                    msg_type: get_u32(&raw, 8),
                    data,
                })
            }
            EV_MAPPING_NOTIFY => Self::MappingNotify {
                request: raw[4],
                first_keycode: raw[5],
                count: raw[6],
            },
            other => Self::Other(other),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PixmapFormat {
    depth: u8,
    bits_per_pixel: u8,
    scanline_pad: u8,
}

#[derive(Clone, Copy, Debug)]
struct VisualInfo {
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
}

#[derive(Clone, Copy, Debug)]
struct ScreenInfo {
    root: u32,
    width_in_pixels: u16,
    height_in_pixels: u16,
    root_visual: u32,
    root_depth: u8,
}

struct Setup {
    resource_id_base: u32,
    resource_id_mask: u32,
    max_request_length: u16,
    image_byte_order: ImageOrder,
    min_keycode: u8,
    max_keycode: u8,
    formats: Vec<PixmapFormat>,
    screens: Vec<ScreenInfo>,
    visuals: HashMap<u32, VisualInfo>,
}

enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.set_nonblocking(nonblocking),
            Self::Tcp(s) => s.set_nonblocking(nonblocking),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

enum Packet {
    Error { code: u8, seq16: u16 },
    Reply { seq16: u16, bytes: Vec<u8> },
    Event([u8; 32]),
    GenericEvent,
}

struct ConnInner {
    stream: Stream,
    read_buf: Vec<u8>,
    read_pos: usize,
    seq: u64,
    next_id_offset: u32,
    id_exhausted: bool,
    events: VecDeque<[u8; 32]>,
    atom_cache: HashMap<String, u32>,
    ext_cache: HashMap<String, ExtensionInfo>,
}

/// Thread-safe pure-Rust X11 connection (`Send + Sync`, closed automatically on `Drop`).
pub struct X11Connection {
    setup: Setup,
    screen_num: usize,
    inner: Mutex<ConnInner>,
}

impl fmt::Debug for X11Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("X11Connection")
            .field("screen_num", &self.screen_num)
            .field("root_window", &self.root_window())
            .field("screen_size", &self.screen_size())
            .finish()
    }
}

impl X11Connection {
    /// Connects to the X11 server named by the `$DISPLAY` environment variable.
    pub fn connect() -> Result<Self, X11Error> {
        Self::connect_display(None)
    }

    /// Connects to an explicit X11 display string, or `$DISPLAY` when `None`.
    pub fn connect_display(display: Option<&str>) -> Result<Self, X11Error> {
        let owned;
        let display_str = match display {
            Some(d) => d,
            None => {
                owned = std::env::var("DISPLAY")
                    .map_err(|_| X11Error::Unavailable("DISPLAY is not set".into()))?;
                &owned
            }
        };
        if display_str.trim().is_empty() {
            return Err(X11Error::Unavailable("DISPLAY is empty".into()));
        }

        let parsed = parse_display(display_str)?;
        let (mut stream, peer_ip) = connect_transport(&parsed)?;
        let (auth_name, auth_data) = load_xauthority(&parsed, peer_ip);

        let setup = handshake(&mut stream, &auth_name, &auth_data)?;
        let screen_num = select_screen(parsed.screen, setup.screens.len())?;

        let inner = ConnInner {
            stream,
            read_buf: Vec::with_capacity(4096),
            read_pos: 0,
            seq: 0,
            next_id_offset: 0,
            id_exhausted: setup.resource_id_mask == 0,
            events: VecDeque::new(),
            atom_cache: HashMap::new(),
            ext_cache: HashMap::new(),
        };

        Ok(Self {
            setup,
            screen_num,
            inner: Mutex::new(inner),
        })
    }

    /// Root window XID of the connected screen.
    pub fn root_window(&self) -> u32 {
        self.setup.screens[self.screen_num].root
    }

    /// Zero-based screen index selected during connection.
    pub fn screen_number(&self) -> usize {
        self.screen_num
    }

    /// `(width, height)` in pixels from the connection setup.
    pub fn screen_size(&self) -> (u16, u16) {
        let s = self.setup.screens[self.screen_num];
        (s.width_in_pixels, s.height_in_pixels)
    }

    /// Root depth in bits per pixel.
    pub fn root_depth(&self) -> u8 {
        self.setup.screens[self.screen_num].root_depth
    }

    /// Root visual ID.
    pub fn root_visual_id(&self) -> u32 {
        self.setup.screens[self.screen_num].root_visual
    }

    /// Minimum keycode supported by the X server.
    pub fn min_keycode(&self) -> u8 {
        self.setup.min_keycode
    }

    /// Maximum keycode supported by the X server.
    pub fn max_keycode(&self) -> u8 {
        self.setup.max_keycode
    }

    /// Image byte order reported by the X server (`LsbFirst` or `MsbFirst`).
    pub fn image_byte_order(&self) -> ImageOrder {
        self.setup.image_byte_order
    }

    /// Allocates a fresh X11 resource ID from this connection's XID range.
    pub fn generate_id(&self) -> Result<u32, X11Error> {
        let mut guard = lock_inner(&self.inner);
        let inner = &mut *guard;
        allocate_xid(
            self.setup.resource_id_base,
            self.setup.resource_id_mask,
            &mut inner.next_id_offset,
            &mut inner.id_exhausted,
        )
    }

    /// Interns an atom name (cached per connection once resolved to a non-zero atom).
    pub fn intern_atom(&self, name: &str, only_if_exists: bool) -> Result<u32, X11Error> {
        let mut inner = lock_inner(&self.inner);
        if let Some(&cached) = inner.atom_cache.get(name) {
            return Ok(cached);
        }
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| X11Error::BadValue)?;
        let padded = pad4(name_bytes.len());
        let words = 2 + padded / 4;
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_INTERN_ATOM);
        req.push(u8::from(only_if_exists));
        put_u16(&mut req, self.check_req_words(words)?);
        put_u16(&mut req, name_len);
        put_u16(&mut req, 0);
        req.extend_from_slice(name_bytes);
        req.resize(words * 4, 0);

        let reply = inner.send_with_reply(&req)?;
        let atom = get_u32(&reply, 8);
        if atom != 0 {
            inner.atom_cache.insert(name.to_string(), atom);
        }
        Ok(atom)
    }

    /// Full `GetProperty` call returning format, type, remaining bytes, and raw payload bytes.
    pub fn get_property(
        &self,
        delete: bool,
        window: u32,
        property: u32,
        req_type: u32,
        long_offset: u32,
        long_length: u32,
    ) -> Result<PropertyReply, X11Error> {
        let mut req = Vec::with_capacity(24);
        req.push(OP_GET_PROPERTY);
        req.push(u8::from(delete));
        put_u16(&mut req, 6);
        put_u32(&mut req, window);
        put_u32(&mut req, property);
        put_u32(&mut req, req_type);
        put_u32(&mut req, long_offset);
        put_u32(&mut req, long_length);

        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        let format = reply[1];
        let prop_type = get_u32(&reply, 8);
        let bytes_after = get_u32(&reply, 12);
        let n_items = get_u32(&reply, 16) as usize;
        let unit_bytes = match format {
            8 => 1,
            16 => 2,
            32 => 4,
            _ => 0,
        };
        let byte_len = n_items.saturating_mul(unit_bytes).min(reply.len().saturating_sub(32));
        let value = reply[32..32 + byte_len].to_vec();
        Ok(PropertyReply {
            format,
            prop_type,
            bytes_after,
            value,
        })
    }

    /// Reads a 32-bit X11 property (`CARDINAL`, `WINDOW`, `ATOM`, etc.).
    /// Returns an empty `Vec` if the property is absent or not 32-bit formatted.
    pub fn get_property_u32(
        &self,
        window: u32,
        property: u32,
        req_type: u32,
    ) -> Result<Vec<u32>, X11Error> {
        let reply = self.get_property(
            false,
            window,
            property,
            req_type,
            0,
            DEFAULT_GET_PROPERTY_LONG_LEN,
        )?;
        if reply.format != 32 {
            return Ok(Vec::new());
        }
        Ok(reply
            .value
            .chunks_exact(4)
            .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
            .collect())
    }

    /// Reads raw property bytes (e.g. `UTF8_STRING`, `STRING`, `WM_NAME`).
    pub fn get_property_bytes(
        &self,
        window: u32,
        property: u32,
        req_type: u32,
    ) -> Result<Vec<u8>, X11Error> {
        let reply = self.get_property(
            false,
            window,
            property,
            req_type,
            0,
            DEFAULT_GET_PROPERTY_LONG_LEN,
        )?;
        Ok(reply.value)
    }

    /// Replaces a 32-bit property on `window` and verifies the server accepted it.
    pub fn change_property_u32(
        &self,
        window: u32,
        property: u32,
        prop_type: u32,
        data: &[u32],
    ) -> Result<(), X11Error> {
        let mut bytes = Vec::with_capacity(data.len() * 4);
        for &v in data {
            put_u32(&mut bytes, v);
        }
        self.change_property_bytes(window, property, prop_type, 32, &bytes)
    }

    /// Replaces a property of `format` (8, 16, or 32 bits per item) on `window` (checked).
    pub fn change_property_bytes(
        &self,
        window: u32,
        property: u32,
        prop_type: u32,
        format: u8,
        data: &[u8],
    ) -> Result<(), X11Error> {
        self.change_property_with_mode(PropMode::Replace, window, property, prop_type, format, data)
    }

    /// Updates a property with an explicit `PropMode` (checked).
    pub fn change_property_with_mode(
        &self,
        mode: PropMode,
        window: u32,
        property: u32,
        prop_type: u32,
        format: u8,
        data: &[u8],
    ) -> Result<(), X11Error> {
        let unit_bytes: usize = match format {
            8 => 1,
            16 => 2,
            32 => 4,
            _ => return Err(X11Error::BadValue),
        };
        if !data.len().is_multiple_of(unit_bytes) {
            return Err(X11Error::BadValue);
        }
        let n_units = u32::try_from(data.len() / unit_bytes)
            .map_err(|_| X11Error::Protocol(ERR_BAD_LENGTH))?;
        let padded = pad4(data.len());
        let words = 6 + padded / 4;
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_CHANGE_PROPERTY);
        req.push(mode as u8);
        put_u16(&mut req, self.check_req_words(words)?);
        put_u32(&mut req, window);
        put_u32(&mut req, property);
        put_u32(&mut req, prop_type);
        req.push(format);
        req.extend_from_slice(&[0, 0, 0]);
        put_u32(&mut req, n_units);
        req.extend_from_slice(data);
        req.resize(words * 4, 0);

        lock_inner(&self.inner).send_checked(&req)
    }

    /// Deletes a property from `window` (checked).
    pub fn delete_property(&self, window: u32, property: u32) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(12);
        req.push(OP_DELETE_PROPERTY);
        req.push(0);
        put_u16(&mut req, 3);
        put_u32(&mut req, window);
        put_u32(&mut req, property);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Queries the geometry (`x, y, width, height, depth, root, border_width`) of a drawable.
    pub fn get_geometry(&self, drawable: u32) -> Result<WindowGeometry, X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_GET_GEOMETRY);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, drawable);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        Ok(WindowGeometry {
            depth: reply[1],
            root: get_u32(&reply, 8),
            x: get_i16(&reply, 12),
            y: get_i16(&reply, 14),
            width: get_u16(&reply, 16),
            height: get_u16(&reply, 18),
            border_width: get_u16(&reply, 20),
        })
    }

    /// Translates `(src_x, src_y)` from `src_w` into `dst_w` coordinates.
    pub fn translate_coordinates(
        &self,
        src_w: u32,
        dst_w: u32,
        src_x: i32,
        src_y: i32,
    ) -> Result<(i32, i32), X11Error> {
        let src_x16 = checked_i16(src_x)?;
        let src_y16 = checked_i16(src_y)?;
        let full = self.translate_coordinates_full(src_w, dst_w, src_x16, src_y16)?;
        Ok((i32::from(full.dst_x), i32::from(full.dst_y)))
    }

    /// Full `TranslateCoordinates` reply including `child` and `same_screen`.
    pub fn translate_coordinates_full(
        &self,
        src_w: u32,
        dst_w: u32,
        src_x: i16,
        src_y: i16,
    ) -> Result<TranslatedCoords, X11Error> {
        let mut req = Vec::with_capacity(16);
        req.push(OP_TRANSLATE_COORDS);
        req.push(0);
        put_u16(&mut req, 4);
        put_u32(&mut req, src_w);
        put_u32(&mut req, dst_w);
        put_i16(&mut req, src_x);
        put_i16(&mut req, src_y);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        Ok(TranslatedCoords {
            same_screen: reply[1] != 0,
            child: get_u32(&reply, 8),
            dst_x: get_i16(&reply, 12),
            dst_y: get_i16(&reply, 14),
        })
    }

    /// Returns child windows of `window` in bottom-to-top stacking order.
    pub fn query_tree(&self, window: u32) -> Result<Vec<u32>, X11Error> {
        Ok(self.query_tree_full(window)?.children)
    }

    /// Full `QueryTree` reply including `root`, `parent`, and stacking-ordered `children`.
    pub fn query_tree_full(&self, window: u32) -> Result<QueryTreeReply, X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_QUERY_TREE);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        let root = get_u32(&reply, 8);
        let parent = get_u32(&reply, 12);
        let n_children = usize::from(get_u16(&reply, 16));
        let mut children = Vec::with_capacity(n_children);
        for i in 0..n_children {
            let off = 32 + i * 4;
            if off + 4 <= reply.len() {
                children.push(get_u32(&reply, off));
            }
        }
        Ok(QueryTreeReply {
            root,
            parent,
            children,
        })
    }

    /// Queries core window attributes (`map_state`, `class`, `override_redirect`, `visual`)
    /// in a single round-trip.
    pub fn get_window_state(
        &self,
        window: u32,
    ) -> Result<(MapState, WindowClass, bool, u32), X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_GET_WINDOW_ATTRIBUTES);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        let visual = get_u32(&reply, 8);
        let class = WindowClass::from_wire(get_u16(&reply, 12));
        let map_state = MapState::from_wire(reply[26]);
        let override_redirect = reply[27] != 0;
        Ok((map_state, class, override_redirect, visual))
    }

    /// Queries combined window attributes and geometry (`map_state`, `class`,
    /// `override_redirect`, `visual`, `x`, `y`, `width`, `height`, `depth`).
    pub fn get_window_attributes(&self, window: u32) -> Result<WindowAttributes, X11Error> {
        let (map_state, class, override_redirect, visual) = self.get_window_state(window)?;
        let geom = self.get_geometry(window)?;
        Ok(WindowAttributes {
            map_state,
            class,
            override_redirect,
            visual,
            x: geom.x,
            y: geom.y,
            width: geom.width,
            height: geom.height,
            depth: geom.depth,
        })
    }

    /// Captures raw `ZPixmap` pixel data from `drawable`.
    /// Traps protocol errors (such as `X11Error::BadMatch` on rootless XWayland).
    pub fn get_image_raw(
        &self,
        drawable: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
    ) -> Result<RawImage, X11Error> {
        let mut req = Vec::with_capacity(20);
        req.push(OP_GET_IMAGE);
        req.push(Z_PIXMAP);
        put_u16(&mut req, 5);
        put_u32(&mut req, drawable);
        put_i16(&mut req, x);
        put_i16(&mut req, y);
        put_u16(&mut req, width);
        put_u16(&mut req, height);
        put_u32(&mut req, !0u32);

        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        let depth = reply[1];
        let visual = get_u32(&reply, 8);
        let data = reply[32..].to_vec();
        Ok(RawImage {
            depth,
            visual,
            width,
            height,
            data,
        })
    }

    /// Captures a rectangle from `drawable` and converts it to tightly packed BGRA8
    /// (`[B, G, R, A]`, `width * height * 4` bytes).
    pub fn get_image_bgra(
        &self,
        drawable: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, X11Error> {
        let x16 = i16::try_from(x).map_err(|_| X11Error::BadValue)?;
        let y16 = i16::try_from(y).map_err(|_| X11Error::BadValue)?;
        let w16 = u16::try_from(width).map_err(|_| X11Error::BadValue)?;
        let h16 = u16::try_from(height).map_err(|_| X11Error::BadValue)?;
        let raw = self.get_image_raw(drawable, x16, y16, w16, h16)?;
        convert_zpixmap_to_bgra(
            &raw,
            self.setup.image_byte_order,
            &self.setup.formats,
            &self.setup.visuals,
        )
    }

    /// Queries pointer root coordinates `(root_x, root_y)` relative to `window`.
    pub fn query_pointer(&self, window: u32) -> Result<(i32, i32), X11Error> {
        let state = self.query_pointer_state(window)?;
        Ok((i32::from(state.root_x), i32::from(state.root_y)))
    }

    /// Full `QueryPointer` reply including `same_screen`, `child`, coordinates, and button `mask`.
    pub fn query_pointer_state(&self, window: u32) -> Result<PointerState, X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_QUERY_POINTER);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        Ok(PointerState {
            same_screen: reply[1] != 0,
            root: get_u32(&reply, 8),
            child: get_u32(&reply, 12),
            root_x: get_i16(&reply, 16),
            root_y: get_i16(&reply, 18),
            win_x: get_i16(&reply, 20),
            win_y: get_i16(&reply, 22),
            mask: get_u16(&reply, 24),
        })
    }

    /// Warps the pointer to `(x, y)` inside `dest_w` (checked).
    pub fn warp_pointer(&self, dest_w: u32, x: i32, y: i32) -> Result<(), X11Error> {
        let x16 = checked_i16(x)?;
        let y16 = checked_i16(y)?;
        let mut req = Vec::with_capacity(24);
        req.push(OP_WARP_POINTER);
        req.push(0);
        put_u16(&mut req, 6);
        put_u32(&mut req, NONE); // src_window
        put_u32(&mut req, dest_w);
        put_i16(&mut req, 0); // src_x
        put_i16(&mut req, 0); // src_y
        put_u16(&mut req, 0); // src_width
        put_u16(&mut req, 0); // src_height
        put_i16(&mut req, x16);
        put_i16(&mut req, y16);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Creates a window under `parent`, returning its newly allocated XID (checked).
    #[allow(clippy::too_many_arguments)]
    pub fn create_window(
        &self,
        parent: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        class: WindowClass,
        attrs: &WindowAttrs,
    ) -> Result<u32, X11Error> {
        let wid = self.generate_id()?;
        let mut values = Vec::new();
        let mask = attrs.encode_into(&mut values);
        let words = 8 + values.len() / 4;
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_CREATE_WINDOW);
        req.push(COPY_DEPTH_FROM_PARENT);
        put_u16(&mut req, self.check_req_words(words)?);
        put_u32(&mut req, wid);
        put_u32(&mut req, parent);
        put_i16(&mut req, x);
        put_i16(&mut req, y);
        put_u16(&mut req, width);
        put_u16(&mut req, height);
        put_u16(&mut req, 0); // border_width
        put_u16(&mut req, class as u16);
        put_u32(&mut req, COPY_FROM_PARENT); // visual
        put_u32(&mut req, mask);
        req.extend_from_slice(&values);

        lock_inner(&self.inner).send_checked(&req)?;
        Ok(wid)
    }

    /// Destroys `window` (checked).
    pub fn destroy_window(&self, window: u32) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_DESTROY_WINDOW);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Maps `window` (checked).
    pub fn map_window(&self, window: u32) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_MAP_WINDOW);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Unmaps `window` (checked).
    pub fn unmap_window(&self, window: u32) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_UNMAP_WINDOW);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Configures geometry or stacking order of `window` (checked).
    pub fn configure_window(
        &self,
        window: u32,
        config: &ConfigureWindow,
    ) -> Result<(), X11Error> {
        let mut values = Vec::new();
        let mask = config.encode_into(&mut values)?;
        let words = 3 + values.len() / 4;
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_CONFIGURE_WINDOW);
        req.push(0);
        put_u16(&mut req, self.check_req_words(words)?);
        put_u32(&mut req, window);
        put_u16(&mut req, mask);
        put_u16(&mut req, 0);
        req.extend_from_slice(&values);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Updates attributes on an existing `window` (checked).
    pub fn change_window_attributes(
        &self,
        window: u32,
        attrs: &WindowAttrs,
    ) -> Result<(), X11Error> {
        let mut values = Vec::new();
        let mask = attrs.encode_into(&mut values);
        let words = 3 + values.len() / 4;
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_CHANGE_WINDOW_ATTRIBUTES);
        req.push(0);
        put_u16(&mut req, self.check_req_words(words)?);
        put_u32(&mut req, window);
        put_u32(&mut req, mask);
        req.extend_from_slice(&values);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Clears a rectangular area of `window` (checked).
    pub fn clear_area(
        &self,
        exposures: bool,
        window: u32,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
    ) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(16);
        req.push(OP_CLEAR_AREA);
        req.push(u8::from(exposures));
        put_u16(&mut req, 4);
        put_u32(&mut req, window);
        put_i16(&mut req, x);
        put_i16(&mut req, y);
        put_u16(&mut req, width);
        put_u16(&mut req, height);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Sends a 32-bit `ClientMessage` event to `target` with `event_mask` (checked).
    pub fn send_client_message_u32(
        &self,
        target: u32,
        window: u32,
        msg_type: u32,
        data: [u32; 5],
        event_mask: u32,
    ) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(44);
        req.push(OP_SEND_EVENT);
        req.push(0); // propagate = false
        put_u16(&mut req, 11);
        put_u32(&mut req, target);
        put_u32(&mut req, event_mask);
        // 32-byte ClientMessage event
        req.push(EV_CLIENT_MESSAGE);
        req.push(32); // format = 32
        put_u16(&mut req, 0); // sequence
        put_u32(&mut req, window);
        put_u32(&mut req, msg_type);
        for word in data {
            put_u32(&mut req, word);
        }
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Sets X11 input focus (checked).
    pub fn set_input_focus(
        &self,
        revert_to: InputFocus,
        focus: u32,
        time: u32,
    ) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(12);
        req.push(OP_SET_INPUT_FOCUS);
        req.push(revert_to as u8);
        put_u16(&mut req, 3);
        put_u32(&mut req, focus);
        put_u32(&mut req, time);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Returns the XID of the window currently holding input focus.
    pub fn get_input_focus(&self) -> Result<u32, X11Error> {
        let req = [OP_GET_INPUT_FOCUS, 0, 1, 0];
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        Ok(get_u32(&reply, 8))
    }

    /// Sets the owner of `selection` atom (checked).
    pub fn set_selection_owner(
        &self,
        owner: u32,
        selection: u32,
        time: u32,
    ) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(16);
        req.push(OP_SET_SELECTION_OWNER);
        req.push(0);
        put_u16(&mut req, 4);
        put_u32(&mut req, owner);
        put_u32(&mut req, selection);
        put_u32(&mut req, time);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Returns the current owner window XID of `selection` (`0` if unowned).
    pub fn get_selection_owner(&self, selection: u32) -> Result<u32, X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_GET_SELECTION_OWNER);
        req.push(0);
        put_u16(&mut req, 2);
        put_u32(&mut req, selection);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        Ok(get_u32(&reply, 8))
    }

    /// Queries the 256-bit keymap bitmap of currently depressed physical keycodes.
    pub fn query_keymap(&self) -> Result<[u8; 32], X11Error> {
        let req = [OP_QUERY_KEYMAP, 0, 1, 0];
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        if reply.len() < 40 {
            return Err(X11Error::Io("short QueryKeymap reply".into()));
        }
        let mut keys = [0u8; 32];
        keys.copy_from_slice(&reply[8..40]);
        Ok(keys)
    }

    /// Queries the server keyboard mapping for `count` keycodes starting at `first_keycode`.
    pub fn get_keyboard_mapping(
        &self,
        first_keycode: u8,
        count: u8,
    ) -> Result<KeyboardMapping, X11Error> {
        let mut req = Vec::with_capacity(8);
        req.push(OP_GET_KEYBOARD_MAPPING);
        req.push(0);
        put_u16(&mut req, 2);
        req.push(first_keycode);
        req.push(count);
        put_u16(&mut req, 0);
        let reply = lock_inner(&self.inner).send_with_reply(&req)?;
        let keysyms_per_keycode = reply[1];
        let keysyms = reply[32..]
            .chunks_exact(4)
            .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        Ok(KeyboardMapping {
            keysyms_per_keycode,
            keysyms,
        })
    }

    /// Updates keyboard keysym mappings starting at `first_keycode` (checked).
    pub fn change_keyboard_mapping(
        &self,
        keycode_count: u8,
        first_keycode: u8,
        keysyms_per_keycode: u8,
        keysyms: &[u32],
    ) -> Result<(), X11Error> {
        let words = 2 + keysyms.len();
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_CHANGE_KEYBOARD_MAPPING);
        req.push(keycode_count);
        put_u16(&mut req, self.check_req_words(words)?);
        req.push(first_keycode);
        req.push(keysyms_per_keycode);
        put_u16(&mut req, 0);
        for &ks in keysyms {
            put_u32(&mut req, ks);
        }
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Configures global keyboard auto-repeat mode (checked).
    pub fn change_keyboard_auto_repeat(&self, mode: AutoRepeatMode) -> Result<(), X11Error> {
        let mut req = Vec::with_capacity(12);
        req.push(OP_CHANGE_KEYBOARD_CONTROL);
        req.push(0);
        put_u16(&mut req, 3);
        put_u32(&mut req, KB_AUTO_REPEAT_MODE);
        put_u32(&mut req, mode as u32);
        lock_inner(&self.inner).send_checked(&req)
    }

    /// Returns every keycode whose unshifted keysym (column 0) equals `keysym`.
    pub fn keycodes_for_keysym(&self, keysym: u32) -> Result<Vec<u8>, X11Error> {
        let Some((first, last, count)) =
            keycode_range(self.setup.min_keycode, self.setup.max_keycode)
        else {
            return Ok(Vec::new());
        };
        let mapping = self.get_keyboard_mapping(first, count)?;
        let per = usize::from(mapping.keysyms_per_keycode);
        if per == 0 {
            return Ok(Vec::new());
        }
        Ok((first..=last)
            .zip(mapping.keysyms.chunks(per))
            .filter(|(_, syms)| syms.first() == Some(&keysym))
            .map(|(kc, _)| kc)
            .collect())
    }

    /// Maps an X11 keysym to a keycode (`0` if unmapped or on error).
    pub fn keysym_to_keycode(&self, keysym: u64) -> u8 {
        let Ok(ks) = u32::try_from(keysym) else {
            return 0;
        };
        let Some((first, last, count)) =
            keycode_range(self.setup.min_keycode, self.setup.max_keycode)
        else {
            return 0;
        };
        let Ok(mapping) = self.get_keyboard_mapping(first, count) else {
            return 0;
        };
        let per = usize::from(mapping.keysyms_per_keycode);
        if per == 0 {
            return 0;
        }
        for col in 0..per {
            for (kc, syms) in (first..=last).zip(mapping.keysyms.chunks(per)) {
                if syms.get(col) == Some(&ks) {
                    return kc;
                }
            }
        }
        0
    }

    /// Returns the keysym at column `index` for `keycode` (`0` if out of range).
    pub fn keycode_to_keysym(&self, keycode: u8, index: usize) -> Result<u32, X11Error> {
        let first = self.setup.min_keycode.max(8);
        if keycode < first || keycode > self.setup.max_keycode {
            return Ok(0);
        }
        let mapping = self.get_keyboard_mapping(keycode, 1)?;
        Ok(mapping.keysyms.get(index).copied().unwrap_or(0))
    }

    /// Queries whether an X11 extension is present on the server (cached per connection).
    pub fn query_extension(&self, name: &str) -> Result<ExtensionInfo, X11Error> {
        let mut inner = lock_inner(&self.inner);
        inner.query_extension_locked(name, self.setup.max_request_length)
    }

    /// Synthesizes an XTEST key press or release event for `keycode`.
    pub fn xtest_fake_key_event(&self, keycode: u32, is_press: bool) -> Result<(), X11Error> {
        let detail = u8::try_from(keycode).map_err(|_| X11Error::BadValue)?;
        let ev_type = if is_press {
            EV_KEY_PRESS
        } else {
            EV_KEY_RELEASE
        };
        self.xtest_fake_input(ev_type, detail, NONE, 0, 0)
    }

    /// Synthesizes an XTEST mouse button press or release event (1=left, 2=middle, 3=right, 4/5=wheel).
    pub fn xtest_fake_button_event(&self, button: u32, is_press: bool) -> Result<(), X11Error> {
        let detail = u8::try_from(button).map_err(|_| X11Error::BadValue)?;
        let ev_type = if is_press {
            EV_BUTTON_PRESS
        } else {
            EV_BUTTON_RELEASE
        };
        self.xtest_fake_input(ev_type, detail, self.root_window(), 0, 0)
    }

    /// Synthesizes an XTEST absolute pointer motion event to `(x, y)` on the root window.
    pub fn xtest_fake_motion_event(&self, x: i32, y: i32) -> Result<(), X11Error> {
        let x16 = checked_i16(x)?;
        let y16 = checked_i16(y)?;
        self.xtest_fake_input(EV_MOTION_NOTIFY, 0, self.root_window(), x16, y16)
    }

    fn xtest_fake_input(
        &self,
        event_type: u8,
        detail: u8,
        root: u32,
        root_x: i16,
        root_y: i16,
    ) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("XTEST", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable("XTEST extension not available".into()));
        }
        let mut req = [0u8; 36];
        req[0] = ext.major_opcode;
        req[1] = XTEST_FAKE_INPUT;
        req[2..4].copy_from_slice(&9u16.to_ne_bytes());
        req[4] = event_type;
        req[5] = detail;
        // req[6..8] pad, req[8..12] time = 0
        req[12..16].copy_from_slice(&root.to_ne_bytes());
        // req[16..24] pad
        req[24..26].copy_from_slice(&root_x.to_ne_bytes());
        req[26..28].copy_from_slice(&root_y.to_ne_bytes());
        // req[28..35] pad, req[35] deviceid = 0
        inner.send_unchecked(&req)
    }

    /// Sets/combines SHAPE extension rectangles for `window` (checked).
    #[allow(clippy::too_many_arguments)]
    pub fn shape_combine_rectangles(
        &self,
        op: ShapeOp,
        kind: ShapeKind,
        ordering: ClipOrdering,
        window: u32,
        x_off: i16,
        y_off: i16,
        rects: &[X11Rect],
    ) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("SHAPE", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable("SHAPE extension not available".into()));
        }
        let words = 4 + rects.len() * 2;
        let mut req = Vec::with_capacity(words * 4);
        req.push(ext.major_opcode);
        req.push(SHAPE_RECTANGLES);
        put_u16(&mut req, self.check_req_words(words)?);
        req.push(op as u8);
        req.push(kind as u8);
        req.push(ordering as u8);
        req.push(0);
        put_u32(&mut req, window);
        put_i16(&mut req, x_off);
        put_i16(&mut req, y_off);
        for r in rects {
            put_i16(&mut req, r.x);
            put_i16(&mut req, r.y);
            put_u16(&mut req, r.width);
            put_u16(&mut req, r.height);
        }
        inner.send_checked(&req)
    }

    /// Queries SHAPE extension rectangles for `window` and `kind`.
    pub fn shape_get_rectangles(
        &self,
        window: u32,
        kind: ShapeKind,
    ) -> Result<Vec<X11Rect>, X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("SHAPE", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable("SHAPE extension not available".into()));
        }
        let mut req = Vec::with_capacity(12);
        req.push(ext.major_opcode);
        req.push(SHAPE_GET_RECTANGLES);
        put_u16(&mut req, 3);
        put_u32(&mut req, window);
        req.push(kind as u8);
        req.extend_from_slice(&[0, 0, 0]);
        let reply = inner.send_with_reply(&req)?;
        let n_rects = get_u32(&reply, 8) as usize;
        let mut rects = Vec::with_capacity(n_rects.min(reply.len().saturating_sub(32) / 8));
        for i in 0..n_rects {
            let off = 32 + i * 8;
            if off + 8 > reply.len() {
                break;
            }
            rects.push(X11Rect {
                x: get_i16(&reply, off),
                y: get_i16(&reply, off + 2),
                width: get_u16(&reply, off + 4),
                height: get_u16(&reply, off + 6),
            });
        }
        Ok(rects)
    }

    /// Negotiates X11 Composite extension version.
    pub fn composite_query_version(
        &self,
        client_major: u32,
        client_minor: u32,
    ) -> Result<(u32, u32), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(12);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_QUERY_VERSION);
        put_u16(&mut req, 3);
        put_u32(&mut req, client_major);
        put_u32(&mut req, client_minor);
        let reply = inner.send_with_reply(&req)?;
        Ok((get_u32(&reply, 8), get_u32(&reply, 12)))
    }

    /// Redirects `window` to off-screen storage via the Composite extension (checked).
    pub fn composite_redirect_window(
        &self,
        window: u32,
        update: CompositeUpdate,
    ) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(12);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_REDIRECT_WINDOW);
        put_u16(&mut req, 3);
        put_u32(&mut req, window);
        req.push(update as u8);
        req.extend_from_slice(&[0, 0, 0]);
        inner.send_checked(&req)
    }

    /// Unredirects `window` via the Composite extension (checked).
    pub fn composite_unredirect_window(
        &self,
        window: u32,
        update: CompositeUpdate,
    ) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(12);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_UNREDIRECT_WINDOW);
        put_u16(&mut req, 3);
        put_u32(&mut req, window);
        req.push(update as u8);
        req.extend_from_slice(&[0, 0, 0]);
        inner.send_checked(&req)
    }

    /// Binds a redirected window's backing storage to a newly allocated pixmap XID (checked).
    pub fn composite_name_window_pixmap(&self, window: u32) -> Result<u32, X11Error> {
        let pixmap = self.generate_id()?;
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(12);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_NAME_WINDOW_PIXMAP);
        put_u16(&mut req, 3);
        put_u32(&mut req, window);
        put_u32(&mut req, pixmap);
        inner.send_checked(&req)?;
        Ok(pixmap)
    }

    /// Returns the Composite overlay window XID for `window` (usually root).
    pub fn composite_get_overlay_window(&self, window: u32) -> Result<u32, X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(8);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_GET_OVERLAY_WINDOW);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        let reply = inner.send_with_reply(&req)?;
        Ok(get_u32(&reply, 8))
    }

    /// Releases the Composite overlay window for `window` (checked).
    pub fn composite_release_overlay_window(&self, window: u32) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        let ext = inner.query_extension_locked("Composite", self.setup.max_request_length)?;
        if !ext.present {
            return Err(X11Error::Unavailable(
                "Composite extension not available".into(),
            ));
        }
        let mut req = Vec::with_capacity(8);
        req.push(ext.major_opcode);
        req.push(COMPOSITE_RELEASE_OVERLAY_WINDOW);
        put_u16(&mut req, 2);
        put_u32(&mut req, window);
        inner.send_checked(&req)
    }

    /// Returns the next pending X11 event without blocking (`Ok(None)` if none queued).
    pub fn poll_for_event(&self) -> Result<Option<X11Event>, X11Error> {
        lock_inner(&self.inner).poll_for_event()
    }

    /// Blocks until the next X11 event arrives from the server.
    pub fn wait_for_event(&self) -> Result<X11Event, X11Error> {
        lock_inner(&self.inner).wait_for_event()
    }

    /// Flushes any buffered outgoing data on the X11 socket.
    pub fn flush(&self) -> Result<(), X11Error> {
        let mut inner = lock_inner(&self.inner);
        loop {
            match inner.stream.flush() {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Performs a synchronous round-trip (`GetInputFocus`) so all prior requests have been
    /// processed by the X server.
    pub fn sync(&self) -> Result<(), X11Error> {
        let _ = self.get_input_focus()?;
        Ok(())
    }

    fn check_req_words(&self, words: usize) -> Result<u16, X11Error> {
        let max = usize::from(self.setup.max_request_length).max(4096);
        if words > max {
            return Err(X11Error::Protocol(ERR_BAD_LENGTH));
        }
        u16::try_from(words).map_err(|_| X11Error::Protocol(ERR_BAD_LENGTH))
    }
}

impl ConnInner {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn write_all_retry(&mut self, mut bytes: &[u8]) -> Result<(), X11Error> {
        while !bytes.is_empty() {
            match self.stream.write(bytes) {
                Ok(0) => {
                    return Err(X11Error::Io(
                        "X11 socket closed while writing request".into(),
                    ))
                }
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn send_unchecked(&mut self, req: &[u8]) -> Result<(), X11Error> {
        let _ = self.next_seq();
        self.write_all_retry(req)
    }

    fn send_checked(&mut self, req: &[u8]) -> Result<(), X11Error> {
        let req_seq = self.next_seq();
        let sync_seq = self.next_seq();
        let mut combined = Vec::with_capacity(req.len() + 4);
        combined.extend_from_slice(req);
        combined.extend_from_slice(&[OP_GET_INPUT_FOCUS, 0, 1, 0]);
        self.write_all_retry(&combined)?;

        let req_seq16 = (req_seq & 0xffff) as u16;
        let sync_seq16 = (sync_seq & 0xffff) as u16;
        let mut req_error: Option<X11Error> = None;

        loop {
            match self.read_packet_blocking()? {
                Packet::Error { code, seq16 } => {
                    if seq16 == req_seq16 && req_error.is_none() {
                        req_error = Some(X11Error::from_protocol(code));
                    } else if seq16 == sync_seq16 {
                        return Err(req_error.unwrap_or_else(|| X11Error::from_protocol(code)));
                    }
                }
                Packet::Reply { seq16, .. } => {
                    if seq16 == sync_seq16 {
                        return match req_error {
                            Some(err) => Err(err),
                            None => Ok(()),
                        };
                    }
                }
                Packet::Event(ev) => self.events.push_back(ev),
                Packet::GenericEvent => {}
            }
        }
    }

    fn send_with_reply(&mut self, req: &[u8]) -> Result<Vec<u8>, X11Error> {
        let target_seq = self.next_seq();
        let target_seq16 = (target_seq & 0xffff) as u16;
        self.write_all_retry(req)?;

        loop {
            match self.read_packet_blocking()? {
                Packet::Error { code, seq16 } => {
                    if seq16 == target_seq16 {
                        return Err(X11Error::from_protocol(code));
                    }
                }
                Packet::Reply { seq16, bytes } => {
                    if seq16 == target_seq16 {
                        return Ok(bytes);
                    }
                }
                Packet::Event(ev) => self.events.push_back(ev),
                Packet::GenericEvent => {}
            }
        }
    }

    fn query_extension_locked(
        &mut self,
        name: &str,
        max_req_len: u16,
    ) -> Result<ExtensionInfo, X11Error> {
        if let Some(&cached) = self.ext_cache.get(name) {
            return Ok(cached);
        }
        let name_bytes = name.as_bytes();
        let n_bytes = u16::try_from(name_bytes.len()).map_err(|_| X11Error::BadValue)?;
        let padded = pad4(name_bytes.len());
        let words = 2 + padded / 4;
        if words > usize::from(max_req_len).max(4096) {
            return Err(X11Error::Protocol(ERR_BAD_LENGTH));
        }
        let mut req = Vec::with_capacity(words * 4);
        req.push(OP_QUERY_EXTENSION);
        req.push(0);
        put_u16(&mut req, words as u16);
        put_u16(&mut req, n_bytes);
        put_u16(&mut req, 0);
        req.extend_from_slice(name_bytes);
        req.resize(words * 4, 0);

        let reply = self.send_with_reply(&req)?;
        let info = ExtensionInfo {
            present: reply[8] != 0,
            major_opcode: reply[9],
            first_event: reply[10],
            first_error: reply[11],
        };
        self.ext_cache.insert(name.to_string(), info);
        Ok(info)
    }

    fn poll_for_event(&mut self) -> Result<Option<X11Event>, X11Error> {
        if let Some(ev) = self.events.pop_front() {
            return Ok(Some(X11Event::decode(ev)));
        }
        self.drain_nonblocking()?;
        while let Some(pkt) = self.try_take_buffered_packet()? {
            if let Packet::Event(ev) = pkt {
                self.events.push_back(ev);
            }
        }
        Ok(self.events.pop_front().map(X11Event::decode))
    }

    fn wait_for_event(&mut self) -> Result<X11Event, X11Error> {
        if let Some(ev) = self.events.pop_front() {
            return Ok(X11Event::decode(ev));
        }
        loop {
            match self.read_packet_blocking()? {
                Packet::Event(ev) => return Ok(X11Event::decode(ev)),
                Packet::Error { .. } | Packet::Reply { .. } | Packet::GenericEvent => {}
            }
        }
    }

    fn drain_nonblocking(&mut self) -> Result<(), X11Error> {
        self.stream.set_nonblocking(true)?;
        let mut tmp = [0u8; 4096];
        let res = loop {
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    break Err(X11Error::Io(
                        "X11 server closed the connection".into(),
                    ))
                }
                Ok(n) => self.read_buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break Ok(()),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => break Err(e.into()),
            }
        };
        let _ = self.stream.set_nonblocking(false);
        res
    }

    fn ensure_buffered(&mut self, needed: usize) -> Result<(), X11Error> {
        while self.read_buf.len() - self.read_pos < needed {
            let missing = needed - (self.read_buf.len() - self.read_pos);
            let old_len = self.read_buf.len();
            let chunk = missing.clamp(4096, 1024 * 1024);
            self.read_buf.resize(old_len + chunk, 0);
            match self.stream.read(&mut self.read_buf[old_len..]) {
                Ok(0) => {
                    self.read_buf.truncate(old_len);
                    return Err(X11Error::Io(
                        "X11 server closed the connection".into(),
                    ));
                }
                Ok(n) => {
                    self.read_buf.truncate(old_len + n);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {
                    self.read_buf.truncate(old_len);
                    continue;
                }
                Err(e) => {
                    self.read_buf.truncate(old_len);
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }

    fn maybe_compact_buf(&mut self) {
        if self.read_pos == self.read_buf.len() {
            self.read_buf.clear();
            self.read_pos = 0;
        } else if self.read_pos >= 65_536 {
            self.read_buf.drain(..self.read_pos);
            self.read_pos = 0;
        }
    }

    fn try_take_buffered_packet(&mut self) -> Result<Option<Packet>, X11Error> {
        let avail = self.read_buf.len() - self.read_pos;
        if avail < 32 {
            return Ok(None);
        }
        let header = &self.read_buf[self.read_pos..self.read_pos + 32];
        let kind = header[0];
        let extra_bytes = if kind == 1 || (kind & 0x7f) == EV_GENERIC_EVENT {
            let extra_words = get_u32(header, 4) as usize;
            let bytes = extra_words
                .checked_mul(4)
                .ok_or_else(|| X11Error::Io("X11 reply length overflow".into()))?;
            if bytes > MAX_REPLY_BYTES {
                return Err(X11Error::Io(format!(
                    "X11 reply exceeds maximum size ({bytes} bytes)"
                )));
            }
            bytes
        } else {
            0
        };
        let total = 32 + extra_bytes;
        if avail < total {
            return Ok(None);
        }
        let pkt = self.consume_packet(kind, total);
        self.maybe_compact_buf();
        Ok(Some(pkt))
    }

    fn read_packet_blocking(&mut self) -> Result<Packet, X11Error> {
        self.ensure_buffered(32)?;
        let kind = self.read_buf[self.read_pos];
        let extra_bytes = if kind == 1 || (kind & 0x7f) == EV_GENERIC_EVENT {
            let extra_words = get_u32(&self.read_buf[self.read_pos..], 4) as usize;
            let bytes = extra_words
                .checked_mul(4)
                .ok_or_else(|| X11Error::Io("X11 reply length overflow".into()))?;
            if bytes > MAX_REPLY_BYTES {
                return Err(X11Error::Io(format!(
                    "X11 reply exceeds maximum size ({bytes} bytes)"
                )));
            }
            bytes
        } else {
            0
        };
        let total = 32 + extra_bytes;
        self.ensure_buffered(total)?;
        let pkt = self.consume_packet(kind, total);
        self.maybe_compact_buf();
        Ok(pkt)
    }

    fn consume_packet(&mut self, kind: u8, total: usize) -> Packet {
        let start = self.read_pos;
        let end = start + total;
        self.read_pos = end;
        let slice = &self.read_buf[start..end];
        if kind == 0 {
            Packet::Error {
                code: slice[1],
                seq16: get_u16(slice, 2),
            }
        } else if kind == 1 {
            Packet::Reply {
                seq16: get_u16(slice, 2),
                bytes: slice.to_vec(),
            }
        } else if (kind & 0x7f) == EV_GENERIC_EVENT {
            Packet::GenericEvent
        } else {
            let mut ev = [0u8; 32];
            ev.copy_from_slice(&slice[..32]);
            Packet::Event(ev)
        }
    }
}

fn lock_inner(mutex: &Mutex<ConnInner>) -> std::sync::MutexGuard<'_, ConnInner> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ============================================================================
// Display Parsing, Transport, Xauthority, and Connection Setup Handshake
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum DisplayTarget {
    UnixPath(String),
    LocalDisplay(u16),
    Tcp { host: String, display: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedDisplay {
    target: DisplayTarget,
    display_str: String,
    screen: usize,
}

fn parse_display(raw: &str) -> Result<ParsedDisplay, X11Error> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(X11Error::Unavailable("empty DISPLAY".into()));
    }
    if raw.starts_with('/') {
        return Ok(ParsedDisplay {
            target: DisplayTarget::UnixPath(raw.to_string()),
            display_str: String::new(),
            screen: 0,
        });
    }
    let Some((left, right)) = raw.rsplit_once(':') else {
        return Err(X11Error::Unavailable(format!(
            "invalid DISPLAY string: {raw}"
        )));
    };
    let (dpy_part, screen) = match right.split_once('.') {
        Some((d, s)) => {
            let scr = s.parse::<usize>().map_err(|_| {
                X11Error::Unavailable(format!("invalid screen number in DISPLAY: {raw}"))
            })?;
            (d, scr)
        }
        None => (right, 0),
    };
    let display_num = dpy_part.parse::<u16>().map_err(|_| {
        X11Error::Unavailable(format!("invalid display number in DISPLAY: {raw}"))
    })?;
    if u32::from(display_num) + 6000 > u32::from(u16::MAX) {
        return Err(X11Error::Unavailable(format!(
            "display number out of range in DISPLAY: {raw}"
        )));
    }

    let (protocol, host) = match left.split_once('/') {
        Some((proto, h)) => (Some(proto), h),
        None => (None, left),
    };
    let host_unbracketed = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);

    if host_unbracketed.contains(':') && !host.starts_with('[') {
        return Err(X11Error::Unavailable(format!(
            "invalid host in DISPLAY: {raw}"
        )));
    }

    let is_local = match protocol {
        Some("unix") => true,
        Some("tcp" | "inet" | "inet6") => false,
        Some(_) => {
            return Err(X11Error::Unavailable(format!(
                "unsupported protocol in DISPLAY: {raw}"
            )))
        }
        None => host_unbracketed.is_empty() || host_unbracketed == "unix",
    };

    let target = if is_local {
        DisplayTarget::LocalDisplay(display_num)
    } else {
        let h = if host_unbracketed.is_empty() {
            "127.0.0.1".to_string()
        } else {
            host_unbracketed.to_string()
        };
        DisplayTarget::Tcp {
            host: h,
            display: display_num,
        }
    };

    Ok(ParsedDisplay {
        target,
        display_str: display_num.to_string(),
        screen,
    })
}

fn connect_transport(parsed: &ParsedDisplay) -> Result<(Stream, Option<IpAddr>), X11Error> {
    match &parsed.target {
        DisplayTarget::UnixPath(path) => {
            let stream = UnixStream::connect(path).map_err(|e| {
                X11Error::Unavailable(format!("cannot connect to X11 socket {path}: {e}"))
            })?;
            Ok((Stream::Unix(stream), None))
        }
        DisplayTarget::LocalDisplay(num) => {
            let fs_path = format!("/tmp/.X11-unix/X{num}");
            if let Ok(stream) = UnixStream::connect(&fs_path) {
                return Ok((Stream::Unix(stream), None));
            }
            if let Ok(addr) = UnixSocketAddr::from_abstract_name(fs_path.as_bytes()) {
                if let Ok(stream) = UnixStream::connect_addr(&addr) {
                    return Ok((Stream::Unix(stream), None));
                }
            }
            Err(X11Error::Unavailable(format!(
                "cannot connect to local X11 display :{num}"
            )))
        }
        DisplayTarget::Tcp { host, display } => {
            let port = 6000 + *display;
            let addrs: Vec<SocketAddr> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|e| {
                    X11Error::Unavailable(format!("cannot resolve X11 host {host}:{port}: {e}"))
                })?
                .collect();
            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                    Ok(stream) => {
                        let _ = stream.set_nodelay(true);
                        return Ok((Stream::Tcp(stream), Some(addr.ip())));
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            Err(X11Error::Unavailable(format!(
                "cannot connect to X11 server {host}:{port}: {}",
                last_err.map_or_else(|| "no addresses".into(), |e| e.to_string())
            )))
        }
    }
}

const XAUTH_FAMILY_INTERNET: u16 = 0;
const XAUTH_FAMILY_INTERNET6: u16 = 6;
const XAUTH_FAMILY_LOCAL_HOST: u16 = 252;
const XAUTH_FAMILY_LOCAL: u16 = 256;
const XAUTH_FAMILY_WILD: u16 = 65535;
const MIT_MAGIC_COOKIE_1: &[u8] = b"MIT-MAGIC-COOKIE-1";

fn load_xauthority(parsed: &ParsedDisplay, peer_ip: Option<IpAddr>) -> (Vec<u8>, Vec<u8>) {
    let path = std::env::var_os("XAUTHORITY")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".Xauthority")));
    let Some(path) = path else {
        return (Vec::new(), Vec::new());
    };
    let Ok(bytes) = std::fs::read(path) else {
        return (Vec::new(), Vec::new());
    };
    let hostname = read_hostname();
    match_xauthority_cookie(&bytes, parsed, peer_ip, hostname.as_deref())
        .unwrap_or_else(|| (Vec::new(), Vec::new()))
}

fn read_hostname() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn match_xauthority_cookie(
    bytes: &[u8],
    parsed: &ParsedDisplay,
    peer_ip: Option<IpAddr>,
    hostname: Option<&str>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut pos = 0usize;
    let mut fallback: Option<(Vec<u8>, Vec<u8>)> = None;

    while pos + 2 <= bytes.len() {
        let family = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]);
        pos += 2;
        let addr = read_xauth_field(bytes, &mut pos)?;
        let number = read_xauth_field(bytes, &mut pos)?;
        let name = read_xauth_field(bytes, &mut pos)?;
        let data = read_xauth_field(bytes, &mut pos)?;

        if name != MIT_MAGIC_COOKIE_1 {
            continue;
        }
        if !number.is_empty() && number != parsed.display_str.as_bytes() {
            continue;
        }

        let exact_match = match (&parsed.target, family) {
            (_, XAUTH_FAMILY_WILD) => true,
            (DisplayTarget::LocalDisplay(_) | DisplayTarget::UnixPath(_), XAUTH_FAMILY_LOCAL) => {
                hostname.is_some_and(|h| addr == h.as_bytes()) || addr == b"localhost"
            }
            (
                DisplayTarget::LocalDisplay(_) | DisplayTarget::UnixPath(_),
                XAUTH_FAMILY_LOCAL_HOST,
            ) => true,
            (DisplayTarget::Tcp { .. }, XAUTH_FAMILY_INTERNET) => match peer_ip {
                Some(IpAddr::V4(v4)) => addr == v4.octets(),
                _ => false,
            },
            (DisplayTarget::Tcp { .. }, XAUTH_FAMILY_INTERNET6) => match peer_ip {
                Some(IpAddr::V6(v6)) => addr == v6.octets(),
                _ => false,
            },
            (DisplayTarget::Tcp { .. }, XAUTH_FAMILY_LOCAL) => {
                peer_ip.is_some_and(|ip| ip.is_loopback())
                    && (hostname.is_some_and(|h| addr == h.as_bytes()) || addr == b"localhost")
            }
            _ => false,
        };

        if exact_match {
            return Some((name.to_vec(), data.to_vec()));
        }
        if fallback.is_none()
            && matches!(
                parsed.target,
                DisplayTarget::LocalDisplay(_) | DisplayTarget::UnixPath(_)
            )
            && family == XAUTH_FAMILY_LOCAL
        {
            fallback = Some((name.to_vec(), data.to_vec()));
        }
    }

    fallback
}

fn read_xauth_field<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    if *pos + 2 > bytes.len() {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([bytes[*pos], bytes[*pos + 1]]));
    *pos += 2;
    if *pos + len > bytes.len() {
        return None;
    }
    let slice = &bytes[*pos..*pos + len];
    *pos += len;
    Some(slice)
}

fn handshake(
    stream: &mut Stream,
    auth_name: &[u8],
    auth_data: &[u8],
) -> Result<Setup, X11Error> {
    #[cfg(target_endian = "little")]
    const BYTE_ORDER: u8 = b'l';
    #[cfg(target_endian = "big")]
    const BYTE_ORDER: u8 = b'B';

    let name_len = u16::try_from(auth_name.len()).map_err(|_| X11Error::BadValue)?;
    let data_len = u16::try_from(auth_data.len()).map_err(|_| X11Error::BadValue)?;
    let name_padded = pad4(auth_name.len());
    let data_padded = pad4(auth_data.len());
    let mut hello = Vec::with_capacity(12 + name_padded + data_padded);
    hello.push(BYTE_ORDER);
    hello.push(0);
    put_u16(&mut hello, 11); // protocol major
    put_u16(&mut hello, 0); // protocol minor
    put_u16(&mut hello, name_len);
    put_u16(&mut hello, data_len);
    put_u16(&mut hello, 0);
    hello.extend_from_slice(auth_name);
    hello.resize(12 + name_padded, 0);
    hello.extend_from_slice(auth_data);
    hello.resize(12 + name_padded + data_padded, 0);

    stream.write_all(&hello)?;
    stream.flush()?;

    let mut prefix = [0u8; 8];
    stream.read_exact(&mut prefix)?;
    let status = prefix[0];
    let reason_len = usize::from(prefix[1]);
    let extra_words = usize::from(get_u16(&prefix, 6));
    let mut body = vec![0u8; extra_words * 4];
    stream.read_exact(&mut body)?;

    if status != 1 {
        let reason = String::from_utf8_lossy(&body[..reason_len.min(body.len())]);
        return Err(X11Error::Unavailable(format!(
            "X11 connection setup rejected (status {status}): {reason}"
        )));
    }
    parse_setup(&body)
}

fn parse_setup(body: &[u8]) -> Result<Setup, X11Error> {
    if body.len() < 32 {
        return Err(X11Error::Io("truncated X11 setup reply".into()));
    }
    let resource_id_base = get_u32(body, 4);
    let resource_id_mask = get_u32(body, 8);
    let vendor_len = usize::from(get_u16(body, 16));
    let max_request_length = get_u16(body, 18);
    let num_screens = usize::from(body[20]);
    let num_formats = usize::from(body[21]);
    let image_byte_order = if body[22] == 0 {
        ImageOrder::LsbFirst
    } else {
        ImageOrder::MsbFirst
    };
    let min_keycode = body[26];
    let max_keycode = body[27];

    let mut off = 32 + pad4(vendor_len);
    let mut formats = Vec::with_capacity(num_formats);
    for _ in 0..num_formats {
        if off + 8 > body.len() {
            return Err(X11Error::Io("truncated X11 pixmap format list".into()));
        }
        formats.push(PixmapFormat {
            depth: body[off],
            bits_per_pixel: body[off + 1],
            scanline_pad: body[off + 2],
        });
        off += 8;
    }

    let mut screens = Vec::with_capacity(num_screens);
    let mut visuals = HashMap::new();
    for _ in 0..num_screens {
        if off + 40 > body.len() {
            return Err(X11Error::Io("truncated X11 screen entry".into()));
        }
        let root = get_u32(body, off);
        let width_in_pixels = get_u16(body, off + 20);
        let height_in_pixels = get_u16(body, off + 22);
        let root_visual = get_u32(body, off + 32);
        let root_depth = body[off + 38];
        let n_depths = usize::from(body[off + 39]);
        screens.push(ScreenInfo {
            root,
            width_in_pixels,
            height_in_pixels,
            root_visual,
            root_depth,
        });
        off += 40;

        for _ in 0..n_depths {
            if off + 8 > body.len() {
                return Err(X11Error::Io("truncated X11 depth entry".into()));
            }
            let n_visuals = usize::from(get_u16(body, off + 2));
            off += 8;
            for _ in 0..n_visuals {
                if off + 24 > body.len() {
                    return Err(X11Error::Io("truncated X11 visual entry".into()));
                }
                let visual_id = get_u32(body, off);
                let red_mask = get_u32(body, off + 8);
                let green_mask = get_u32(body, off + 12);
                let blue_mask = get_u32(body, off + 16);
                visuals.insert(
                    visual_id,
                    VisualInfo {
                        red_mask,
                        green_mask,
                        blue_mask,
                    },
                );
                off += 24;
            }
        }
    }

    Ok(Setup {
        resource_id_base,
        resource_id_mask,
        max_request_length,
        image_byte_order,
        min_keycode,
        max_keycode,
        formats,
        screens,
        visuals,
    })
}

fn allocate_xid(
    base: u32,
    mask: u32,
    next_offset: &mut u32,
    exhausted: &mut bool,
) -> Result<u32, X11Error> {
    if *exhausted || mask == 0 {
        return Err(X11Error::Unavailable("X11 resource IDs exhausted".into()));
    }
    let id = base | *next_offset;
    let next = (*next_offset | !mask).wrapping_add(1) & mask;
    if next == 0 {
        *exhausted = true;
    } else {
        *next_offset = next;
    }
    Ok(id)
}

// ============================================================================
// ZPixmap Pixel Conversion (arbitrary depth / bpp / visual masks / endianness)
// ============================================================================

fn convert_zpixmap_to_bgra(
    raw: &RawImage,
    byte_order: ImageOrder,
    formats: &[PixmapFormat],
    visuals: &HashMap<u32, VisualInfo>,
) -> Result<Vec<u8>, X11Error> {
    let w = usize::from(raw.width);
    let h = usize::from(raw.height);
    if w == 0 || h == 0 {
        return Ok(Vec::new());
    }

    let (bpp, scanline_pad) = formats
        .iter()
        .find(|f| f.depth == raw.depth)
        .map(|f| (usize::from(f.bits_per_pixel), usize::from(f.scanline_pad)))
        .unwrap_or_else(|| {
            let inferred_bpp = if raw.data.len() >= w * h * 4 {
                32
            } else if raw.data.len() >= w * h * 3 {
                24
            } else if raw.data.len() >= w * h * 2 {
                16
            } else {
                32
            };
            (inferred_bpp, 32)
        });

    let pad_bits = scanline_pad.max(8);
    let row_bits = w.saturating_mul(bpp);
    let bytes_per_line = row_bits.div_ceil(pad_bits) * (pad_bits / 8);
    let needed = bytes_per_line.saturating_mul(h);
    if raw.data.len() < needed {
        return Err(X11Error::Io(format!(
            "unexpected X11 image size: {} bytes for {}x{} (depth {}, {} bpp, stride {})",
            raw.data.len(),
            w,
            h,
            raw.depth,
            bpp,
            bytes_per_line
        )));
    }

    let visual = visuals.get(&raw.visual).copied().unwrap_or(VisualInfo {
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
    });

    // Fast path: little-endian 32bpp tightly packed standard BGRX/BGRA.
    if byte_order == ImageOrder::LsbFirst
        && bpp == 32
        && bytes_per_line == w * 4
        && visual.red_mask == 0x00ff_0000
        && visual.green_mask == 0x0000_ff00
        && visual.blue_mask == 0x0000_00ff
    {
        let mut out = raw.data[..w * h * 4].to_vec();
        if raw.depth != 32 {
            for px in out.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        return Ok(out);
    }

    let alpha_mask = if raw.depth == 32 && bpp == 32 {
        !(visual.red_mask | visual.green_mask | visual.blue_mask)
    } else {
        0
    };
    let bytes_per_pixel = bpp / 8;
    if !matches!(bytes_per_pixel, 1..=4) {
        return Err(X11Error::Io(format!(
            "unsupported X11 image bits_per_pixel: {bpp}"
        )));
    }

    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_row = &raw.data[y * bytes_per_line..y * bytes_per_line + bytes_per_line];
        let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let off = x * bytes_per_pixel;
            let px = match (bytes_per_pixel, byte_order) {
                (1, _) => u32::from(src_row[off]),
                (2, ImageOrder::LsbFirst) => {
                    u32::from(u16::from_le_bytes([src_row[off], src_row[off + 1]]))
                }
                (2, ImageOrder::MsbFirst) => {
                    u32::from(u16::from_be_bytes([src_row[off], src_row[off + 1]]))
                }
                (3, ImageOrder::LsbFirst) => {
                    u32::from(src_row[off])
                        | (u32::from(src_row[off + 1]) << 8)
                        | (u32::from(src_row[off + 2]) << 16)
                }
                (3, ImageOrder::MsbFirst) => {
                    (u32::from(src_row[off]) << 16)
                        | (u32::from(src_row[off + 1]) << 8)
                        | u32::from(src_row[off + 2])
                }
                (4, ImageOrder::LsbFirst) => u32::from_le_bytes([
                    src_row[off],
                    src_row[off + 1],
                    src_row[off + 2],
                    src_row[off + 3],
                ]),
                (4, ImageOrder::MsbFirst) => u32::from_be_bytes([
                    src_row[off],
                    src_row[off + 1],
                    src_row[off + 2],
                    src_row[off + 3],
                ]),
                _ => unreachable!(),
            };
            let dst = &mut dst_row[x * 4..x * 4 + 4];
            dst[0] = extract_channel(px, visual.blue_mask);
            dst[1] = extract_channel(px, visual.green_mask);
            dst[2] = extract_channel(px, visual.red_mask);
            dst[3] = if alpha_mask != 0 {
                extract_channel(px, alpha_mask)
            } else {
                255
            };
        }
    }
    Ok(out)
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = u64::from(mask >> shift);
    let val = u64::from((pixel & mask) >> shift);
    if max_val == 255 {
        val as u8
    } else {
        ((val * 255 + max_val / 2) / max_val) as u8
    }
}

// ============================================================================
// Wire Endian Helpers
// ============================================================================

#[inline]
fn checked_i16(v: i32) -> Result<i16, X11Error> {
    i16::try_from(v).map_err(|_| X11Error::BadValue)
}

fn select_screen(requested: usize, screen_count: usize) -> Result<usize, X11Error> {
    if screen_count == 0 {
        return Err(X11Error::Unavailable(
            "X11 server reported zero screens".into(),
        ));
    }
    if requested >= screen_count {
        return Err(X11Error::Unavailable(format!(
            "X11 screen {requested} does not exist (server reported {screen_count} screen(s))"
        )));
    }
    Ok(requested)
}

fn keycode_range(min_keycode: u8, max_keycode: u8) -> Option<(u8, u8, u8)> {
    let first = min_keycode.max(8);
    let last = max_keycode;
    if last < first {
        return None;
    }
    // `first >= 8` and `last <= 255` implies `last - first <= 247`, so `+ 1` cannot overflow `u8`.
    let count = (last - first) + 1;
    Some((first, last, count))
}

#[inline]
fn pad4(len: usize) -> usize {
    (len + 3) & !3
}

#[inline]
fn put_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

#[inline]
fn put_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

#[inline]
fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

#[inline]
fn get_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn get_i16(buf: &[u8], off: usize) -> i16 {
    i16::from_ne_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn get_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_display_strings() {
        assert_eq!(
            parse_display(":0").unwrap(),
            ParsedDisplay {
                target: DisplayTarget::LocalDisplay(0),
                display_str: "0".into(),
                screen: 0,
            }
        );
        assert_eq!(
            parse_display(":12.1").unwrap(),
            ParsedDisplay {
                target: DisplayTarget::LocalDisplay(12),
                display_str: "12".into(),
                screen: 1,
            }
        );
        assert_eq!(
            parse_display("unix/:42").unwrap().target,
            DisplayTarget::LocalDisplay(42)
        );
        assert_eq!(
            parse_display("127.0.0.1:5.0").unwrap().target,
            DisplayTarget::Tcp {
                host: "127.0.0.1".into(),
                display: 5,
            }
        );
        assert_eq!(
            parse_display("[::1]:3").unwrap().target,
            DisplayTarget::Tcp {
                host: "::1".into(),
                display: 3,
            }
        );
        assert_eq!(
            parse_display("/tmp/x11-custom-sock").unwrap().target,
            DisplayTarget::UnixPath("/tmp/x11-custom-sock".into())
        );

        assert!(parse_display("").is_err());
        assert!(parse_display("invalid::display").is_err());
        assert!(parse_display(":abc").is_err());
        assert!(parse_display(":60000").is_err());
    }

    #[test]
    fn connect_display_fails_immediately_on_invalid_display_without_hanging() {
        let err = X11Connection::connect_display(Some("invalid::display")).unwrap_err();
        assert!(matches!(err, X11Error::Unavailable(_)), "{err:?}");
        let empty = X11Connection::connect_display(Some("")).unwrap_err();
        assert!(matches!(empty, X11Error::Unavailable(_)), "{empty:?}");
    }

    #[test]
    fn allocates_xids_across_contiguous_and_non_contiguous_masks() {
        let (mut off, mut exhausted) = (0u32, false);
        let mask = 0x0000_0005; // bits 0 and 2 => offsets 0, 1, 4, 5
        let base = 0x0400_0000;
        let ids: Vec<u32> = (0..4)
            .map(|_| allocate_xid(base, mask, &mut off, &mut exhausted).unwrap())
            .collect();
        assert_eq!(ids, vec![0x0400_0000, 0x0400_0001, 0x0400_0004, 0x0400_0005]);
        assert!(exhausted);
        assert!(allocate_xid(base, mask, &mut off, &mut exhausted).is_err());
    }

    #[test]
    fn matches_xauthority_mit_magic_cookie() {
        let mut raw = Vec::new();
        let push_field = |buf: &mut Vec<u8>, s: &[u8]| {
            buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
            buf.extend_from_slice(s);
        };
        // Non-matching display :1
        raw.extend_from_slice(&XAUTH_FAMILY_LOCAL.to_be_bytes());
        push_field(&mut raw, b"testhost");
        push_field(&mut raw, b"1");
        push_field(&mut raw, MIT_MAGIC_COOKIE_1);
        push_field(&mut raw, b"wrong-cookie");
        // Matching display :0
        raw.extend_from_slice(&XAUTH_FAMILY_LOCAL.to_be_bytes());
        push_field(&mut raw, b"testhost");
        push_field(&mut raw, b"0");
        push_field(&mut raw, MIT_MAGIC_COOKIE_1);
        push_field(&mut raw, b"0123456789abcdef");

        let parsed = parse_display(":0").unwrap();
        let (name, data) =
            match_xauthority_cookie(&raw, &parsed, None, Some("testhost")).unwrap();
        assert_eq!(name, MIT_MAGIC_COOKIE_1);
        assert_eq!(data, b"0123456789abcdef");
    }

    #[test]
    fn matches_family_local_cookie_when_hostname_differs() {
        let mut raw = Vec::new();
        let push_field = |buf: &mut Vec<u8>, s: &[u8]| {
            buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
            buf.extend_from_slice(s);
        };
        // Non-matching display :2 for old hostname must be ignored.
        raw.extend_from_slice(&XAUTH_FAMILY_LOCAL.to_be_bytes());
        push_field(&mut raw, b"old-laptop-hostname");
        push_field(&mut raw, b"2");
        push_field(&mut raw, MIT_MAGIC_COOKIE_1);
        push_field(&mut raw, b"wrong-display-cookie");
        // Matching display :0 recorded before a VPN/DHCP hostname change.
        raw.extend_from_slice(&XAUTH_FAMILY_LOCAL.to_be_bytes());
        push_field(&mut raw, b"old-laptop-hostname");
        push_field(&mut raw, b"0");
        push_field(&mut raw, MIT_MAGIC_COOKIE_1);
        push_field(&mut raw, b"stale-host-cookie");

        let parsed = parse_display(":0").unwrap();
        let (name, data) =
            match_xauthority_cookie(&raw, &parsed, None, Some("new-vpn-hostname")).unwrap();
        assert_eq!(name, MIT_MAGIC_COOKIE_1);
        assert_eq!(data, b"stale-host-cookie");

        // Exact hostname match still takes priority over the mismatched-hostname fallback.
        raw.extend_from_slice(&XAUTH_FAMILY_LOCAL.to_be_bytes());
        push_field(&mut raw, b"new-vpn-hostname");
        push_field(&mut raw, b"0");
        push_field(&mut raw, MIT_MAGIC_COOKIE_1);
        push_field(&mut raw, b"exact-host-cookie");
        let (_, exact_data) =
            match_xauthority_cookie(&raw, &parsed, None, Some("new-vpn-hostname")).unwrap();
        assert_eq!(exact_data, b"exact-host-cookie");
    }

    #[test]
    fn rejects_nonexistent_screen_numbers() {
        assert_eq!(select_screen(0, 1).unwrap(), 0);
        assert_eq!(select_screen(1, 2).unwrap(), 1);
        assert!(matches!(select_screen(0, 0), Err(X11Error::Unavailable(_))));
        assert!(matches!(select_screen(1, 1), Err(X11Error::Unavailable(_))));
        assert!(matches!(select_screen(7, 2), Err(X11Error::Unavailable(_))));
    }

    #[test]
    fn rejects_out_of_range_i16_coordinates_and_clamps_keycode_range_without_overflow() {
        // Pure range checks: min_keycode=0, max_keycode=255 must clamp first to 8 and never overflow u8.
        assert_eq!(keycode_range(0, 255), Some((8, 255, 248)));
        assert_eq!(keycode_range(8, 255), Some((8, 255, 248)));
        assert_eq!(keycode_range(0, 7), None);
        assert_eq!(keycode_range(20, 10), None);

        // Build an in-process mock X11Connection backed by a UnixStream pair to test real methods.
        let (client_sock, mut server_sock) = UnixStream::pair().unwrap();
        let conn = X11Connection {
            setup: Setup {
                resource_id_base: 0x0400_0000,
                resource_id_mask: 0x00ff_ffff,
                max_request_length: 4096,
                image_byte_order: ImageOrder::LsbFirst,
                min_keycode: 0,
                max_keycode: 255,
                formats: Vec::new(),
                screens: vec![ScreenInfo {
                    root: 1,
                    width_in_pixels: 1920,
                    height_in_pixels: 1080,
                    root_visual: 1,
                    root_depth: 24,
                }],
                visuals: HashMap::new(),
            },
            screen_num: 0,
            inner: Mutex::new(ConnInner {
                stream: Stream::Unix(client_sock),
                read_buf: Vec::new(),
                read_pos: 0,
                seq: 0,
                next_id_offset: 0,
                id_exhausted: false,
                events: VecDeque::new(),
                atom_cache: HashMap::new(),
                ext_cache: HashMap::new(),
            }),
        };

        // Out-of-range i16 coordinates must fail cleanly with BadValue before touching the socket.
        assert_eq!(
            conn.warp_pointer(1, i32::from(i16::MAX) + 1, 0),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.warp_pointer(1, 0, i32::from(i16::MIN) - 1),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.xtest_fake_motion_event(i32::from(i16::MAX) + 10, 0),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.xtest_fake_motion_event(0, i32::from(i16::MIN) - 10),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.translate_coordinates(1, 1, 40_000, 0),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.configure_window(1, &ConfigureWindow::new().x(40_000)),
            Err(X11Error::BadValue)
        );
        assert_eq!(
            conn.configure_window(1, &ConfigureWindow::new().y(-40_000)),
            Err(X11Error::BadValue)
        );

        // Verify keycodes_for_keysym / keysym_to_keycode with min_keycode=0, max_keycode=255
        // send clamped first_keycode=8, count=248 without overflowing u8.
        let server_thread = std::thread::spawn(move || {
            for seq in 1u16..=2u16 {
                let mut req = [0u8; 8];
                server_sock.read_exact(&mut req).unwrap();
                assert_eq!(req[0], OP_GET_KEYBOARD_MAPPING);
                assert_eq!(req[4], 8, "first_keycode must be clamped to 8");
                assert_eq!(req[5], 248, "count must be 255 - 8 + 1 = 248");

                let count = usize::from(req[5]);
                let mut reply = vec![0u8; 32 + count * 4];
                reply[0] = 1; // Reply
                reply[1] = 1; // keysyms_per_keycode = 1
                reply[2..4].copy_from_slice(&seq.to_ne_bytes());
                reply[4..8].copy_from_slice(&(count as u32).to_ne_bytes());
                // Put Escape keysym (0xff1b) at keycode 9 (index 1 relative to first=8).
                let off = 32 + 4;
                reply[off..off + 4].copy_from_slice(&0xff1bu32.to_ne_bytes());
                server_sock.write_all(&reply).unwrap();
            }
        });

        assert_eq!(conn.keycodes_for_keysym(0xff1b).unwrap(), vec![9]);
        assert_eq!(conn.keysym_to_keycode(0xff1b), 9);
        server_thread.join().unwrap();
    }

    #[test]
    fn converts_zpixmap_formats_and_visual_masks_to_bgra() {
        let mut visuals = HashMap::new();
        // 32-bit standard BGRX
        visuals.insert(
            1,
            VisualInfo {
                red_mask: 0x00ff_0000,
                green_mask: 0x0000_ff00,
                blue_mask: 0x0000_00ff,
            },
        );
        // 16-bit RGB565
        visuals.insert(
            2,
            VisualInfo {
                red_mask: 0xf800,
                green_mask: 0x07e0,
                blue_mask: 0x001f,
            },
        );
        let formats = vec![
            PixmapFormat {
                depth: 24,
                bits_per_pixel: 32,
                scanline_pad: 32,
            },
            PixmapFormat {
                depth: 16,
                bits_per_pixel: 16,
                scanline_pad: 32,
            },
        ];

        // 24-bit depth in 32-bit pixels sets alpha to 255.
        let raw24 = RawImage {
            depth: 24,
            visual: 1,
            width: 2,
            height: 1,
            data: vec![10, 20, 30, 0, 40, 50, 60, 0],
        };
        let bgra24 =
            convert_zpixmap_to_bgra(&raw24, ImageOrder::LsbFirst, &formats, &visuals).unwrap();
        assert_eq!(bgra24, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        // 16-bit RGB565 with 32-bit scanline padding (1 pixel = 2 bytes + 2 pad bytes).
        let red_565 = 0xf800u16.to_le_bytes();
        let raw16 = RawImage {
            depth: 16,
            visual: 2,
            width: 1,
            height: 1,
            data: vec![red_565[0], red_565[1], 0, 0],
        };
        let bgra16 =
            convert_zpixmap_to_bgra(&raw16, ImageOrder::LsbFirst, &formats, &visuals).unwrap();
        assert_eq!(bgra16, vec![0, 0, 255, 255]);
    }

    #[test]
    fn decodes_wire_events_with_send_event_bit_cleared() {
        let mut raw = [0u8; 32];
        raw[0] = EV_CLIENT_MESSAGE | 0x80;
        raw[1] = 32;
        raw[4..8].copy_from_slice(&42u32.to_ne_bytes());
        raw[8..12].copy_from_slice(&99u32.to_ne_bytes());
        raw[12..16].copy_from_slice(&7u32.to_ne_bytes());

        match X11Event::decode(raw) {
            X11Event::ClientMessage(msg) => {
                assert_eq!(msg.format, 32);
                assert_eq!(msg.window, 42);
                assert_eq!(msg.msg_type, 99);
                assert_eq!(u32::from_ne_bytes([msg.data[0], msg.data[1], msg.data[2], msg.data[3]]), 7);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn roundtrips_window_properties_client_messages_composite_and_error_trapping() {
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};

        struct XvfbGuard(Child);
        impl Drop for XvfbGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let display = format!(":{}", 2_000 + (std::process::id() * 7) % 45_000);
        let Ok(mut server) = Command::new("Xvfb")
            .args([
                &display,
                "-displayfd",
                "1",
                "-screen",
                "0",
                "640x480x24",
                "-nolisten",
                "tcp",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let mut ready = String::new();
        let read_ok = server
            .stdout
            .take()
            .and_then(|out| BufReader::new(out).read_line(&mut ready).ok());
        let _guard = XvfbGuard(server);
        if read_ok.is_none() || format!(":{}", ready.trim()) != display {
            return;
        }

        let conn = X11Connection::connect_display(Some(&display)).unwrap();
        let nonexistent_screen = format!("{display}.1");
        assert!(matches!(
            X11Connection::connect_display(Some(&nonexistent_screen)),
            Err(X11Error::Unavailable(_))
        ));
        let root = conn.root_window();
        assert_eq!(conn.screen_size(), (640, 480));
        assert!(conn.root_depth() >= 24);
        assert_ne!(conn.root_visual_id(), 0);

        // Window lifecycle + attributes + geometry + configure + translate.
        let win = conn
            .create_window(
                root,
                10,
                20,
                200,
                100,
                WindowClass::InputOutput,
                &WindowAttrs::new()
                    .background_pixel(0x0011_2233)
                    .override_redirect(true),
            )
            .unwrap();
        conn.map_window(win).unwrap();
        let attrs = conn.get_window_attributes(win).unwrap();
        assert_eq!(attrs.map_state, MapState::Viewable);
        assert_eq!(attrs.class, WindowClass::InputOutput);
        assert!(attrs.override_redirect);
        assert_eq!((attrs.x, attrs.y, attrs.width, attrs.height), (10, 20, 200, 100));

        conn.configure_window(win, &ConfigureWindow::new().x(40).y(50))
            .unwrap();
        assert_eq!(conn.translate_coordinates(win, root, 0, 0).unwrap(), (40, 50));

        // Properties + delete_property.
        let prop = conn.intern_atom("_AUTOMATER_X11_TEST_PROP", false).unwrap();
        conn.change_property_u32(win, prop, atom::CARDINAL, &[1, 2, 3, 4])
            .unwrap();
        assert_eq!(
            conn.get_property_u32(win, prop, atom::CARDINAL).unwrap(),
            vec![1, 2, 3, 4]
        );
        conn.delete_property(win, prop).unwrap();
        assert!(conn
            .get_property_u32(win, prop, atom::CARDINAL)
            .unwrap()
            .is_empty());

        // ClientMessage delivery via send_client_message_u32.
        let msg_atom = conn.intern_atom("_AUTOMATER_X11_TEST_MSG", false).unwrap();
        conn.change_window_attributes(
            root,
            &WindowAttrs::new().event_mask(event_mask::SUBSTRUCTURE_NOTIFY),
        )
        .unwrap();
        conn.send_client_message_u32(
            root,
            win,
            msg_atom,
            [11, 22, 33, 44, 55],
            event_mask::SUBSTRUCTURE_NOTIFY,
        )
        .unwrap();
        conn.sync().unwrap();
        let mut saw_msg = false;
        while let Some(ev) = conn.poll_for_event().unwrap() {
            if let X11Event::ClientMessage(cm) = ev {
                if cm.msg_type == msg_atom && cm.window == win {
                    let words: Vec<u32> = cm
                        .data
                        .chunks_exact(4)
                        .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    assert_eq!(words, vec![11, 22, 33, 44, 55]);
                    saw_msg = true;
                }
            }
        }
        assert!(saw_msg, "expected ClientMessage event to arrive");

        // Keysym <-> keycode lookup.
        let esc_kc = conn.keysym_to_keycode(0xff1b);
        assert_ne!(esc_kc, 0);
        assert_eq!(conn.keycode_to_keysym(esc_kc, 0).unwrap(), 0xff1b);

        // Composite redirect + name_window_pixmap + unredirect.
        let _ = conn.composite_query_version(0, 4).unwrap();
        conn.composite_redirect_window(win, CompositeUpdate::Automatic)
            .unwrap();
        let pixmap = conn.composite_name_window_pixmap(win).unwrap();
        assert_ne!(pixmap, 0);
        conn.composite_unredirect_window(win, CompositeUpdate::Automatic)
            .unwrap();

        // Error trapping: BadMatch on InputOnly GetImage, BadWindow after destroy.
        let input_only = conn
            .create_window(root, 0, 0, 10, 10, WindowClass::InputOnly, &WindowAttrs::new())
            .unwrap();
        assert_eq!(
            conn.get_image_bgra(input_only, 0, 0, 10, 10).unwrap_err(),
            X11Error::BadMatch
        );
        conn.destroy_window(input_only).unwrap();
        conn.destroy_window(win).unwrap();
        assert_eq!(
            conn.change_property_u32(win, prop, atom::CARDINAL, &[9]).unwrap_err(),
            X11Error::BadWindow
        );
        assert_eq!(
            conn.delete_property(win, prop).unwrap_err(),
            X11Error::BadWindow
        );
        assert_eq!(conn.get_geometry(win).unwrap_err(), X11Error::BadDrawable);
        // Connection remains healthy after trapped protocol errors.
        assert_eq!(conn.get_geometry(root).unwrap().width, 640);
    }
}
