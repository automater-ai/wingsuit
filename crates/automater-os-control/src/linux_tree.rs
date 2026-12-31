// SPDX-License-Identifier: Apache-2.0
//! The buttons and fields of an app on Linux, read through its accessibility service (AT-SPI).
//!
//! What is worth naming and where it lies is decided here without asking anybody, so its tests
//! run on every system. Only `native` talks to the apps and to the X server.

use automater_wingsuit_core::{Rect, SemanticElement};

#[cfg(target_os = "linux")]
pub(crate) use native::{look, picture, read, WaylandView};

/// An app may have thousands of elements. Reading more of them would only slow the order down.
const MOST_VISITED: usize = 1000;
/// The same when a password field may not be missed. With more there is no picture.
const MOST_SEARCHED: usize = 5_000;
const MOST_NAMED: usize = 60;
/// So many elements of the list are told to a model.
const MOST_TOLD: usize = 55;

/// The kinds of elements that count here, with the numbers of AT-SPI.
mod kind {
    pub const ALERT: u32 = 2;
    pub const CHECK_BOX: u32 = 7;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const COMBO_BOX: u32 = 11;
    pub const DIALOG: u32 = 16;
    pub const ICON: u32 = 26;
    pub const LABEL: u32 = 29;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;
    pub const MENU: u32 = 33;
    pub const MENU_BAR: u32 = 34;
    pub const MENU_ITEM: u32 = 35;
    pub const PAGE_TAB: u32 = 37;
    pub const PASSWORD: u32 = 40;
    pub const PANEL: u32 = 39;
    pub const POPUP_MENU: u32 = 41;
    pub const BUTTON: u32 = 43;
    pub const RADIO_BUTTON: u32 = 44;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const ROOT_PANE: u32 = 46;
    pub const SCROLL_PANE: u32 = 49;
    pub const SPIN_BUTTON: u32 = 52;
    pub const TABLE: u32 = 55;
    pub const TABLE_CELL: u32 = 56;
    pub const TEXT: u32 = 61;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const TREE: u32 = 65;
    pub const TREE_TABLE: u32 = 66;
    pub const VIEWPORT: u32 = 68;
    pub const ENTRY: u32 = 79;
    pub const DOCUMENT_FRAME: u32 = 82;
    pub const LINK: u32 = 88;
    pub const TREE_ITEM: u32 = 91;
    pub const DOCUMENT_WEB: u32 = 95;
    pub const LIST_BOX: u32 = 98;
    pub const STATIC: u32 = 116;
    pub const MENU_BUTTON: u32 = 129;
    pub const SWITCH: u32 = 130;
}

/// What an element is right now: one bit each, as AT-SPI counts them.
mod state {
    pub const ACTIVE: u64 = 1 << 1;
    pub const EDITABLE: u64 = 1 << 7;
    pub const BUSY: u64 = 1 << 3;
    pub const FOCUSED: u64 = 1 << 12;
    pub const MULTI_LINE: u64 = 1 << 17;
    pub const SELECTABLE: u64 = 1 << 22;
    pub const SELECTED: u64 = 1 << 23;
    pub const SENSITIVE: u64 = 1 << 24;
    pub const SHOWING: u64 = 1 << 25;
    pub const IS_DEFAULT: u64 = 1 << 39;
}

/// Left, top, width and height as the app counts them.
type Frame = [i32; 4];

/// Left, top, right and bottom in pixels of the screen.
type Sight = [f64; 4];
const EVERYWHERE: Sight = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];

/// How the numbers of an app become pixels of the screen. On a scaled screen one of its steps
/// is more than a pixel, and some count from the corner of their window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fit {
    from: [f64; 2],
    to: [f64; 2],
    scale: f64,
}

impl Fit {
    /// The app tells where its window is, and the X server knows that too. With or without a
    /// frame and a shadow: it is the one of `windows` that has the same shape. `None`: none has,
    /// so nobody can tell where the things in this window are.
    fn new(frame: Frame, windows: &[Rect]) -> Option<Self> {
        let [left, top, width, height] = frame.map(f64::from);
        let fits = windows.iter().filter_map(|window| {
            let (wide, high) = (f64::from(window.width), f64::from(window.height));
            let scale = (wide + high) / (width + height);
            let off = (width * scale - wide).abs() + (height * scale - high).abs();
            let fit = Self { from: [left, top], to: [window.x.into(), window.y.into()], scale };
            (width > 0.0 && height > 0.0 && (0.5..5.0).contains(&scale) && off <= 2.0 * scale).then_some((off, fit))
        });
        // The first one counts where several have the same shape.
        fits.min_by(|one, other| one.0.total_cmp(&other.0)).map(|(_, fit)| fit)
    }

    fn pixels(&self, [left, top, width, height]: Frame) -> Sight {
        let [left, top, width, height] = [left, top, width, height].map(f64::from);
        let (x, y) = (self.to[0] + (left - self.from[0]) * self.scale, self.to[1] + (top - self.from[1]) * self.scale);
        [x, y, x + width * self.scale, y + height * self.scale]
    }

    /// The other way round, for the middle of a pixel.
    fn place(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let one = |at: i32, i: usize| (self.from[i] + (f64::from(at) + 0.5 - self.to[i]) / self.scale).floor() as i32;
        (one(x, 0), one(y, 1))
    }
}

/// The space between the edge of a box and what is in it, to the right and down. GTK 4 leaves it
/// out, so everything in the box lies that much further on than it tells.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Space {
    likely: [f64; 2],
    /// How much less and how much more it may be.
    doubt: [[f64; 2]; 2],
}

impl Space {
    /// Nobody tells how much it is, but the sizes are right: what is left between the box and all
    /// that is in it lies on both sides. Unless that is only room that nothing has filled.
    fn of(outer: Frame, inside: &[Frame]) -> Self {
        /// More than that is hardly a space, and so much if it is not the same above and beside.
        const MOST: f64 = 48.0;
        const ONE_SIDE: f64 = 24.0;
        const USUAL: f64 = 12.0;
        if let [one] = inside {
            if one[2..] == outer[2..] && outer[2] > 0 {
                return Self { likely: [0, 1].map(|i| f64::from(outer[i] - one[i])), ..Self::default() };
            }
        }
        let fits = |one: &&Frame| {
            (0..2).all(|i| one[i + 2] > 0 && one[i] >= outer[i] && one[i] + one[i + 2] <= outer[i] + outer[i + 2])
        };
        let inside: Vec<_> = inside.iter().filter(fits).collect();
        // On each side, and the same if what is free before the first child belongs to no child.
        let left = [0, 1].map(|i| {
            let first = inside.iter().map(|one| one[i] - outer[i]).min()?;
            let last = inside.iter().map(|one| one[i] + one[i + 2] - outer[i]).max()?;
            // What a child keeps free around itself is told, and it is the same on both sides.
            let least = f64::from((outer[i + 2] - first - last).max(0)) / 2.0;
            Some([least, f64::from(outer[i + 2] - last) / 2.0])
        });
        let [Some(beside), Some(above)] = left else { return Self::default() };
        // Buttons at the end of a row have room before them. Then the other way round tells more.
        let near = |one: f64, other: f64| (one - other).abs() <= 1.0;
        let pick = |own: [f64; 2], other: [f64; 2]| {
            if !other.iter().any(|it| near(own[0], *it)) && other.iter().any(|it| near(own[1], *it)) { own[1] } else { own[0] }
        };
        let (beside, above) = (pick(beside, above), pick(above, beside));
        let one = |own: f64, other: f64| {
            let less = own.min(other);
            match () {
                _ if (own - other).abs() <= 1.0 && own <= MOST => (own, [0.0, 0.0]),
                _ if less > ONE_SIDE => (0.0, [0.0, USUAL]),
                _ if own <= other => (own, [0.0, 0.0]),
                _ if own <= USUAL => (own, [other - own, 0.0]),
                _ => (other, [0.0, (own - other).min(USUAL)]),
            }
        };
        let [(right, beside), (down, above)] = [one(beside, above), one(above, beside)];
        Self { likely: [right, down], doubt: [beside, above] }
    }

    /// For each of these elements the space that the box around it has.
    fn around<E>(level: &[Spot<E>], nodes: &[Node<E>]) -> Vec<Self> {
        let mut families: Vec<(Frame, Vec<Frame>)> = Vec::new();
        for (spot, node) in level.iter().zip(nodes) {
            families.resize_with(families.len().max(spot.family + 1), Default::default);
            families[spot.family].0 = spot.outer_frame;
            if node.states & state::SHOWING != 0 {
                families[spot.family].1.push(node.frame);
            }
        }
        let spaces: Vec<_> = families.iter().map(|(outer, inside)| Self::of(*outer, inside)).collect();
        level.iter().map(|spot| spaces[spot.family]).collect()
    }
}

/// What surrounds an element. A text in a list is an entry to click.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Around {
    Window,
    List,
    MenuBar,
    /// Something that the app opened over its window.
    Menu,
    /// A field, a link or a button. Inside is what the field contains, or once more the words
    /// of the link. Only a menu or a list that it opened is worth naming there.
    Control,
}

/// An element that is still to be asked.
#[derive(Clone)]
struct Spot<E> {
    id: E,
    parent: E,
    /// The window or the open menu that it is in.
    surface: E,
    around: Around,
    /// On a web page every link and button has a name, and a page can call its own list of
    /// links a menu.
    web: bool,
    /// LibreOffice draws this part of its window itself.
    drawn: bool,
    /// It lies on a small window that the app opened over this one.
    over: bool,
    fit: Fit,
    /// The place of what it is in, and how much of it can be seen.
    outer: Sight,
    sight: Sight,
    /// The same as the app tells it, and a number that all have who are in it.
    outer_frame: Frame,
    family: usize,
    /// How much further left, right, up and down it may be.
    doubt: [[f64; 2]; 2],
}

impl<E: Clone> Spot<E> {
    /// Where the walk begins.
    fn top(id: &E, fit: Fit, sight: Sight) -> Self {
        let [id, parent, surface] = [id, id, id].map(E::clone);
        let (around, outer) = (Around::Window, EVERYWHERE);
        let (outer_frame, family, doubt) = ([0; 4], 0, Default::default());
        Self { id, parent, surface, around, web: false, drawn: false, over: false, fit, outer, sight, outer_frame, family, doubt }
    }
}

/// What an element tells about itself. The name is empty if it has none, or if nobody needs it.
#[derive(Clone, Default)]
struct Node<E> {
    kind: u32,
    states: u64,
    name: String,
    frame: Frame,
    /// The place counts from the window, also in GTK 4: another program shows this there.
    is_in_window: bool,
    inside: Vec<E>,
}

struct Found<E> {
    spot: Spot<E>,
    states: u64,
    element: SemanticElement,
    /// In the list. A button between the entries of an open menu is only known.
    told: bool,
}

impl<E> Found<E> {
    fn is_at(&self, (x, y): (i32, i32)) -> bool {
        self.element.bounds.contains(x, y)
    }

    fn is_in_doubt(&self) -> bool {
        self.spot.doubt != [[0.0; 2]; 2]
    }

    /// Whether a click there may reach it.
    fn may_be_at(&self, place: (i32, i32)) -> bool {
        let ([left, top, right, bottom], [beside, above]) = (sight(&self.element.bounds), self.spot.doubt);
        within([left + beside[0], top + above[0], right + beside[1], bottom + above[1]], place)
    }
}

/// A part of a window that counts in another way than the window, and how much of it can be seen.
struct Part<E> {
    id: E,
    fit: Fit,
    sight: Sight,
}

/// What the safety rules call an element. They know the words of Windows and the Mac.
fn role(kind: u32, states: u64, around: Around, web: bool) -> Option<&'static str> {
    Some(match kind {
        kind::PASSWORD | kind::ENTRY | kind::SPIN_BUTTON => "field",
        kind::TEXT if states & state::EDITABLE != 0 => "field",
        kind::BUTTON | kind::TOGGLE_BUTTON | kind::MENU_BUTTON => "button",
        kind::LINK => "link",
        kind::CHECK_BOX | kind::SWITCH => "checkbox",
        kind::RADIO_BUTTON => "radio",
        kind::COMBO_BOX => "combobox",
        kind::PAGE_TAB => "tab",
        kind::MENU_ITEM | kind::CHECK_MENU_ITEM | kind::RADIO_MENU_ITEM => "menuitem",
        kind::MENU if matches!(around, Around::MenuBar | Around::Menu) => "menuitem",
        // Those of a text on a web page cannot be chosen.
        kind::LIST_ITEM | kind::TREE_ITEM if !web || states & state::SELECTABLE != 0 => "listitem",
        kind::ICON if !web => "listitem",
        kind::TABLE_CELL | kind::LABEL | kind::STATIC if around == Around::List && !web => "listitem",
        _ => return None,
    })
}

/// The element as Control names it. Nothing when it cannot be clicked or has no name.
fn named<E>(node: &Node<E>, around: Around, web: bool, place: Sight) -> Option<SemanticElement> {
    let role = role(node.kind, node.states, around, web)?;
    let sensitive = node.kind == kind::PASSWORD;
    // One line with plain spaces, as a person says it.
    let name = node.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() && role != "field" {
        return None;
    }
    let marked = if role == "menuitem" && !web { state::FOCUSED | state::SELECTED } else { state::FOCUSED };
    Some(SemanticElement {
        ref_id: 0,
        role: role.into(),
        label: if sensitive { "Password field".into() } else { name.chars().take(80).collect() },
        bounds: rect(place),
        enabled: node.states & state::SENSITIVE != 0,
        focused: node.states & marked != 0,
        sensitive,
        value_preview: None,
    })
}

fn rect(place: Sight) -> Rect {
    let [left, top, right, bottom] = place.map(|edge| edge.round() as i32);
    Rect { x: left, y: top, width: (right - left).max(0) as u32, height: (bottom - top).max(0) as u32 }
}

fn sight(place: &Rect) -> Sight {
    let (right, bottom) = (place.x + place.width as i32, place.y + place.height as i32);
    [place.x, place.y, right, bottom].map(f64::from)
}

fn within([left, top, right, bottom]: Sight, (x, y): (i32, i32)) -> bool {
    (left..right).contains(&f64::from(x)) && (top..bottom).contains(&f64::from(y))
}

fn holds(place: &Rect, [left, top, right, bottom]: Sight) -> bool {
    place.contains(((left + right) / 2.0) as i32, ((top + bottom) / 2.0) as i32)
}

impl<E> Node<E> {
    fn is_menu(&self, web: bool) -> bool {
        !web && matches!(self.kind, kind::MENU | kind::POPUP_MENU)
    }

    /// What surrounds it. In GTK 3 the entries of a menu can be right in the button that opens it.
    fn stands(&self, around: Around, web: bool) -> Around {
        let is_entry = matches!(self.kind, kind::MENU_ITEM | kind::CHECK_MENU_ITEM | kind::RADIO_MENU_ITEM);
        if around == Around::Control && is_entry && !web { Around::Menu } else { around }
    }

    /// What surrounds the things in it, and whether they are on a web page.
    fn surrounds(&self, around: Around, web: bool, has_a_name: bool) -> (Around, bool) {
        let inner = match self.kind {
            _ if self.is_menu(web) => Around::Menu,
            kind::MENU_BAR if !web => Around::MenuBar,
            // What a box to choose from has opened. Closed, it tells its entries as well.
            kind::LIST | kind::LIST_BOX | kind::TREE | kind::TREE_TABLE if around == Around::Control => Around::Menu,
            kind::LIST | kind::LIST_BOX | kind::TREE | kind::TREE_TABLE | kind::TABLE => Around::List,
            _ if around == Around::Control => Around::Control,
            // What a page of a window shows is inside its tab in some apps.
            kind::PAGE_TAB => Around::Window,
            // Beside its name an entry may have a button.
            kind::LIST_ITEM | kind::TREE_ITEM | kind::TABLE_CELL if has_a_name => Around::Window,
            kind::LIST_ITEM | kind::TREE_ITEM | kind::TABLE_CELL => around,
            _ if role(self.kind, self.states, around, web).is_some() => Around::Control,
            _ => around,
        };
        let web = match self.kind {
            kind::DOCUMENT_WEB | kind::DOCUMENT_FRAME => true,
            // What it opens is a window of its own.
            kind::COMBO_BOX => false,
            _ => web,
        };
        (inner, web)
    }
}

/// A step that may press either of two things. A question has to name both.
fn add(to: &mut SemanticElement, other: SemanticElement) {
    if other.sensitive {
        *to = other;
    } else if !to.sensitive && !to.label.contains(&other.label) {
        to.label = format!("{} ({})", to.label, other.label);
    }
}

/// What a step meets that goes to the last one of these, each of which is in the one before it:
/// the picture and the words in a button are pressed with it. Its place is not known here.
fn reached<E>(way: &[Node<E>], mut around: Around) -> Option<(usize, SemanticElement)> {
    let (mut web, mut met): (bool, Option<(usize, SemanticElement)>) = (false, None);
    for (i, node) in way.iter().enumerate() {
        around = node.stands(around, web);
        let element = named(node, around, web, [0.0; 4]);
        let has_a_name = element.is_some();
        match (&mut met, element) {
            // Something else in it may do something else.
            (Some((_, outer)), Some(inner)) if around == Around::Control => add(outer, inner),
            (met, Some(element)) => *met = Some((i, element)),
            _ => {}
        }
        (around, web) = node.surrounds(around, web, has_a_name);
    }
    met
}

/// What `walk` found.
struct Walked<E> {
    found: Vec<Found<E>>,
    /// Then nothing else is told but password fields.
    menu_open: bool,
    /// The parts that count in a way of their own, the inner ones last.
    parts: Vec<Part<E>>,
    /// There was too much to read all of it.
    is_cut: bool,
    /// Where passwords can be seen, whatever they are in.
    secrets: Vec<Rect>,
}

/// What can be seen of these places when `cover` lies over them.
pub(crate) fn uncovered(places: Vec<Rect>, cover: &Rect) -> Vec<Rect> {
    let edges = |place: &Rect| [place.x, place.y, place.x + place.width as i32, place.y + place.height as i32];
    let [left, top, right, bottom] = edges(cover);
    places.into_iter().flat_map(|place| {
        let [x, y, end, floor] = edges(&place);
        let (upper, lower) = (top.clamp(y, floor), bottom.clamp(y, floor));
        // Above it, below it, and beside it on both sides.
        let parts = match right <= x.max(left) || left >= end || lower <= upper {
            true => [[x, y, end, floor], [0; 4], [0; 4], [0; 4]],
            false => [[x, y, end, upper], [x, lower, end, floor], [x, upper, left, lower], [right, upper, end, lower]],
        };
        let is_left = |[x, y, end, floor]: &[i32; 4]| end > x && floor > y;
        parts.into_iter().filter(is_left).map(|[x, y, end, floor]| Rect { x, y, width: (end - x) as u32, height: (floor - y) as u32 })
    }).collect()
}

/// Goes down from the roots level by level. `ask` is told what is around an element. `popups`
/// are the places of the menus and other small windows that the app has on the screen;
/// `anchored` is GTK 4: only they tell where a menu is, and it leaves out the space in its boxes.
/// In a `browser`, its own buttons do not count for the end of the list: the page comes after them.
/// It ends once it has named enough, or with `whole` only when it has seen everything.
fn walk<E: Clone + PartialEq>(
    roots: Vec<Spot<E>>,
    popups: &[Rect],
    anchored: bool,
    browser: bool,
    whole: bool,
    mut ask: impl FnMut(&[Spot<E>]) -> Vec<Node<E>>,
) -> Walked<E> {
    let (mut found, mut parts, mut secrets): (Vec<Found<E>>, _, _) = (Vec::new(), Vec::new(), Vec::new());
    let window = roots.first().map(|root| root.fit);
    let (mut level, mut visited, mut menu_open, mut is_cut) = (roots, 0, false, false);
    // An open menu is deep down in some apps, and it may not be missed. In GTK 4 the boxes have to
    // be known to tell where anything is.
    let (most_visited, most_named) = match popups.is_empty() && !anchored {
        _ if whole => (MOST_SEARCHED, usize::MAX),
        true => (MOST_VISITED, MOST_NAMED),
        false => (MOST_VISITED, MOST_VISITED),
    };
    while !level.is_empty() && found.iter().filter(|one| one.spot.web || !browser).count() < most_named {
        // What lies on a small window comes first, if it is too much.
        level.sort_by_key(|spot| !spot.over);
        is_cut |= level.len() > most_visited - visited;
        level.truncate(most_visited - visited);
        visited += level.len();
        let nodes = ask(&level);
        let spaces = if anchored { Space::around(&level, &nodes) } else { vec![Space::default(); level.len()] };
        let mut next = Vec::new();
        // The entries of a table that tells its cells one by one.
        let mut row = None;
        for (family, ((spot, node), space)) in level.into_iter().zip(nodes).zip(spaces).enumerate() {
            // The boxes around a page of WebKit say so, but it shows. What is in them says it for itself.
            if node.states & state::SHOWING == 0 && (!whole || node.kind == kind::PASSWORD) {
                continue;
            }
            let Spot { web, mut over, mut fit, mut doubt, .. } = spot;
            let mut around = node.stands(spot.around, web);
            for (i, doubt_axis) in doubt.iter_mut().enumerate() {
                fit.to[i] += space.likely[i] * fit.scale;
                for (side, slot) in doubt_axis.iter_mut().enumerate() {
                    *slot += space.doubt[i][side] * fit.scale;
                }
            }
            if let Some(window) = window.filter(|_| node.is_in_window) {
                (fit, doubt) = (window, Default::default());
            }
            let mut surface = spot.surface.clone();
            let mut place = fit.pixels(node.frame);
            let mut seen = spot.sight;
            let is_menu = node.is_menu(web);
            let (wide, high) = (place[2] - place[0], place[3] - place[1]);
            // A closed one has entries, but no size. On a web page that means nothing.
            let opens = is_menu || !web && matches!(node.kind, kind::MENU_BAR | kind::LIST | kind::LIST_BOX | kind::TREE);
            if opens && (wide < 1.0 || high < 1.0) {
                continue;
            }
            let slack = 2.0 * fit.scale;
            let near = |one: f64, other: f64| (one - other).abs() <= slack;
            // A tooltip may be as large as a button.
            if is_menu && anchored || !web && role(node.kind, node.states, around, web).is_none() {
                let same = |popup: &&Rect| {
                    let [left, top, right, bottom] = sight(popup);
                    // The one of GTK 4 is a little higher than what is in it.
                    let more = (bottom - top - high) / fit.scale;
                    let near = |one: f64, other: f64| (one - other).abs() <= if anchored { 12.0 * slack } else { slack };
                    let is_there = near(left, place[0]) && near(top, place[1]) && (right - left - wide).abs() <= slack;
                    let fits = (right - left - wide).abs() <= fit.scale && more.abs() <= 1.0;
                    anchored && fits || is_there && (-2.0..=12.0).contains(&more)
                };
                if let Some(popup) = popups.iter().find(same) {
                    (over, seen) = (true, sight(popup));
                    if anchored {
                        let [left, top, ..] = node.frame.map(f64::from);
                        fit = Fit { from: [left, top], to: [popup.x.into(), popup.y.into()], scale: fit.scale };
                        place = seen;
                        surface = spot.id.clone();
                        doubt = Default::default();
                    }
                    // A button has opened it. What is in it is not pressed with the button.
                    if around == Around::Control && !opens {
                        around = Around::Window;
                    }
                } else if is_menu && anchored {
                    continue;
                }
            }
            // LibreOffice forgets the menu above such a part. In it, GTK draws again and is right.
            let drawn = spot.drawn || node.kind == kind::ROOT_PANE;
            let fills = |outer: Sight| near(outer[2] - outer[0], wide) && near(outer[3] - outer[1], high);
            // Further away it is really somewhere else, for example scrolled.
            let is_close = near(place[0], spot.outer[0]) && (place[1] - spot.outer[1]).abs() < 100.0 * fit.scale;
            if drawn && !web && fills(spot.outer) && is_close {
                let [left, top, ..] = node.frame.map(f64::from);
                fit = Fit { from: [left, top], to: [spot.outer[0], spot.outer[1]], scale: fit.scale };
                place = spot.outer;
            } else if let Some(window) = window.filter(|_| drawn && !web && high > spot.outer[3] - spot.outer[1]) {
                // It needs more room than there is, and begins where that begins.
                let right = window.pixels(node.frame);
                if near(right[0], spot.outer[0]) && near(right[1], spot.outer[1]) {
                    (fit, place) = (window, right);
                }
            }
            // On a scaled screen Chromium tells its own buttons in larger steps, but a page in pixels.
            let [left, top, across, down] = node.frame.map(f64::from);
            let in_pixels = near(spot.outer[2] - spot.outer[0], across) && near(spot.outer[3] - spot.outer[1], down);
            let is_page = matches!(node.kind, kind::DOCUMENT_WEB | kind::DOCUMENT_FRAME) && !web;
            let own_steps = is_page && in_pixels && !fills(spot.outer);
            if own_steps {
                fit = Fit { from: [left, top], to: [spot.outer[0], spot.outer[1]], scale: 1.0 };
                place = spot.outer;
            }
            if node.kind == kind::PASSWORD {
                let [[left, right], [up, down]] = doubt;
                let place = [place[0] + left, place[1] + up, place[2] + right, place[3] + down];
                let place = [place[0].max(seen[0]), place[1].max(seen[1]), place[2].min(seen[2]), place[3].min(seen[3])];
                if place[2] > place[0] && place[3] > place[1] {
                    // Firefox tells a place that is up to a pixel off, and others count in larger steps.
                    let step = fit.scale.max(1.0);
                    secrets.push(rect([place[0] - step, place[1] - step, place[2] + step, place[3] + step]));
                }
            }
            // The entries of an open menu lie on a window of their own.
            let mut on_a_menu = false;
            if around == Around::Menu && role(node.kind, node.states, around, web).is_some() {
                let Some(menu) = popups.iter().find(|popup| holds(popup, place)) else { continue };
                seen = sight(menu);
                (on_a_menu, over) = (true, true);
            }
            // A click goes to the middle, so only the part that can be seen counts.
            let clipped = [place[0].max(seen[0]), place[1].max(seen[1]), place[2].min(seen[2]), place[3].min(seen[3])];
            if fit != spot.fit && !over {
                parts.push(Part { id: spot.id.clone(), fit, sight: clipped });
            }
            let mut element = named(&node, around, web, clipped).filter(|_| around != Around::Control);
            let has_a_name = element.is_some();
            element = element.filter(|el| el.bounds.width >= 6 && el.bounds.height >= 6);
            if node.kind == kind::TABLE_CELL && element.is_some() {
                // The first cell has the name of the entry, the others a date or a size.
                let line = Some((spot.parent.clone(), node.frame[1]));
                element = element.filter(|_| row != line);
                row = line;
            }
            if let Some(element) = element.filter(|_| found.iter().all(|one| one.spot.id != spot.id)) {
                menu_open |= on_a_menu && element.role == "menuitem";
                let spot = Spot { fit, surface: surface.clone(), over, doubt, ..spot.clone() };
                found.push(Found { spot, states: node.states, element, told: true });
            }
            let (around, web) = node.surrounds(around, web, has_a_name);
            let sight = match node.kind {
                // It reaches over the edge of the window.
                _ if is_menu || kind::COMBO_BOX == node.kind => EVERYWHERE,
                // WebKit tells a wrong place for the one around a page in a page.
                kind::SCROLL_PANE | kind::VIEWPORT if whole && web => seen,
                kind::SCROLL_PANE | kind::VIEWPORT | kind::DOCUMENT_WEB if wide >= 1.0 && high >= 1.0 => clipped,
                _ => seen,
            };
            // A window has no space of its own.
            let outer_frame = if spot.outer == EVERYWHERE { [0; 4] } else { node.frame };
            let parent = spot.id;
            next.extend(node.inside.into_iter().map(|id| {
                let (parent, surface, outer) = (parent.clone(), surface.clone(), place);
                Spot { id, parent, surface, around, web, drawn, over, fit, outer, sight, outer_frame, family, doubt }
            }));
        }
        level = next;
    }
    // A click beside an open menu closes it. A password field is told all the same: the keys
    // may go there.
    if menu_open {
        for one in &mut found {
            one.told = one.element.sensitive || one.element.role == "menuitem" && !one.spot.web;
        }
        found.retain(|one| one.told || one.spot.around == Around::Menu || one.spot.over);
        // The entry of the menu bar stays marked while the keys go to its menu.
        let is_marked = |one: &Found<E>| one.element.focused && one.spot.around == Around::Menu;
        let marked = found.iter().any(is_marked);
        found.iter_mut().filter(|one| one.spot.around == Around::MenuBar).for_each(|one| one.element.focused &= !marked);
        if !marked {
            found.iter_mut().filter(|one| one.element.role == "menuitem").for_each(|one| one.element.focused = false);
        }
    }
    // In Qt the open tab says so as well, whatever has the keyboard.
    if found.iter().any(|one| one.element.focused && one.element.role != "tab") {
        found.iter_mut().filter(|one| one.element.role == "tab").for_each(|one| one.element.focused = false);
    }
    Walked { found, menu_open, parts, is_cut, secrets }
}

/// Leaves out what is covered in a window of GTK 4, which tells no order. `hit` is told a window
/// and places in it, and gives what lies there, each followed by what it is in, or `None` when the
/// app does not answer.
fn uncover<E: Clone + PartialEq>(
    found: &mut Vec<Found<E>>,
    window: &E,
    mut hit: impl FnMut(&[(E, (i32, i32))]) -> Vec<Option<Vec<E>>>,
) {
    let middle = |one: &Found<E>| (window.clone(), one.spot.fit.place(one.element.bounds.center()));
    // The keys reach a covered field as well.
    let may_miss = |one: &Found<E>| one.spot.surface == *window && !one.element.sensitive && !one.element.focused;
    let mut there = hit(&found.iter().filter(|one| may_miss(one)).map(middle).collect::<Vec<_>>()).into_iter();
    found.retain(|one| !may_miss(one) || there.next().flatten().is_none_or(|there| there.contains(&one.spot.id)));
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use crate::{driver::RawFrame, native_driver::linux_windows, picked_app::{Layer, Screen}, xwayland::Source};
    use automater_std::{
        dbus::{encode_method_call, Connection, DbusError, Value},
        err::{bail, Context as _, Result},
    };
    use automater_wingsuit_core::{
        safety::{SilentApp, DEFAULT_BUTTON},
        SemanticTree,
    };
    use std::{
        collections::{HashMap, HashSet},
        time::{Duration, Instant},
    };

    /// Who an element belongs to on the bus, and which one it is there.
    type Id = (String, String);

    /// An app that hangs must not hold up the order. This is for each answer.
    const PATIENCE: Duration = Duration::from_millis(250);
    /// To find what has the keyboard, Chromium goes through the whole page.
    const LONG_PATIENCE: Duration = Duration::from_millis(400);
    /// The same for the password fields of the app in front. Without them there is no picture.
    const IN_FRONT: Duration = Duration::from_millis(1_000);
    /// A slow app is read only in part, so that the order goes on.
    const READING: Duration = Duration::from_millis(500);
    /// How long a browser may take when it is asked for the first time. Only then does Chromium
    /// read its windows, and Firefox the names on a page.
    const WAKING: Duration = Duration::from_millis(600);

    const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
    const COMPONENT: &str = "org.a11y.atspi.Component";
    const COLLECTION: &str = "org.a11y.atspi.Collection";
    const NOTHING: &str = "/org/a11y/atspi/null";
    const NUMBERED: &str = "/org/a11y/atspi/accessible/";
    const NOT_IN_TIME: &str = "the app does not tell in time what is there";

    /// Who is asked, about what, for what and with what.
    type Question<'a> = (&'a Id, &'static str, &'static str, Vec<Value>);

    /// The way to the apps. It is given up when one does not answer in time: what it says later
    /// would be taken for the answer to the next question.
    struct Bus {
        conn: Option<Connection>,
        address: String,
        until: Instant,
        patience: Duration,
        /// Somebody did not answer in time. What they would have said is not known.
        late: bool,
    }

    impl Bus {
        fn open() -> Option<Self> {
            // The first one who asks starts the service.
            const START: Duration = Duration::from_millis(500);
            let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
            let mut session = Connection::connect_within(&session, START).ok()?;
            let told = session.call_method("org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress", &[]).ok()?;
            let address = text(told.first()?)?;
            let conn = Connection::connect_within(&address, PATIENCE).ok();
            let until = Instant::now() + READING;
            conn.is_some().then_some(Self { conn, address, until, patience: PATIENCE, late: false })
        }

        /// The first value of each answer. `None`: an error, or no answer in time.
        fn ask(&mut self, questions: &[Question]) -> Vec<Option<Value>> {
            const AT_ONCE: usize = 200;
            let mut answers = vec![None; questions.len()];
            for (answers, questions) in answers.chunks_mut(AT_ONCE).zip(questions.chunks(AT_ONCE)) {
                let Some(conn) = &mut self.conn else {
                    self.late = true;
                    break;
                };
                if put(conn, questions, answers, self.until, self.patience).is_err() {
                    (self.conn, self.late) = (None, true);
                }
            }
            answers
        }

        /// The same question to each of them.
        fn all<'a>(&mut self, who: impl IntoIterator<Item = &'a Id>, what: &'static str) -> Vec<Option<Value>> {
            self.ask(&who.into_iter().map(|id| (id, ACCESSIBLE, what, vec![])).collect::<Vec<_>>())
        }

        /// The same property of each of them.
        fn get<'a>(&mut self, who: impl IntoIterator<Item = &'a Id>, name: &str) -> Vec<Option<Value>> {
            self.ask(&who.into_iter().map(|id| get(id, name)).collect::<Vec<_>>())
        }

        fn one(&mut self, question: Question) -> Option<Value> {
            self.ask(&[question]).pop()?
        }

        /// For the next few questions there is time again.
        fn go_on(&mut self) {
            (self.until, self.late) = (Instant::now() + READING, false);
            self.again();
        }

        /// After an app did not answer, the others still can.
        fn again(&mut self) {
            if self.conn.is_none() && Instant::now() < self.until {
                self.conn = Connection::connect_within(&self.address, PATIENCE).ok();
            }
        }
    }

    /// Asks everything in one go: one by one, each question would cost the way there and back.
    fn put(
        conn: &mut Connection,
        questions: &[Question],
        answers: &mut [Option<Value>],
        until: Instant,
        patience: Duration,
    ) -> Result<(), DbusError> {
        let mut bytes = Vec::new();
        let mut serials = Vec::with_capacity(questions.len());
        for ((bus, path), about, what, with) in questions {
            serials.push(conn.next_serial());
            bytes.extend(encode_method_call(serials[serials.len() - 1], bus, path, about, what, with));
        }
        let left = || until.saturating_duration_since(Instant::now()).min(patience);
        conn.set_write_timeout(Some(left()))?;
        conn.send_bytes(&bytes)?;
        let mut missing = questions.len();
        while missing > 0 {
            conn.set_read_timeout(Some(left()))?;
            let answer = conn.read_next()?;
            let Some(i) = answer.reply_serial.and_then(|to| serials.binary_search(&to).ok()) else { continue };
            // An error is an answer as well.
            answers[i] = answer.body.into_iter().next().filter(|_| answer.msg_type == 2);
            missing -= 1;
        }
        Ok(())
    }

    fn text(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Variant(inner) => text(inner),
            _ => None,
        }
    }

    fn number(value: &Value) -> Option<i32> {
        match value {
            Value::Int32(number) => Some(*number),
            Value::Uint32(number) => Some(*number as i32),
            Value::Variant(inner) => number(inner),
            _ => None,
        }
    }

    fn id(value: &Value) -> Option<Id> {
        match value {
            Value::Struct(parts) => match &parts[..] {
                [Value::String(bus), Value::ObjectPath(path)] if !bus.is_empty() && path != NOTHING => {
                    Some((bus.clone(), path.clone()))
                }
                _ => None,
            },
            Value::Variant(inner) => id(inner),
            _ => None,
        }
    }

    fn list(value: &Value) -> &[Value] {
        match value {
            Value::Array(_, items) | Value::Struct(items) => items,
            _ => &[],
        }
    }

    fn ids(value: Option<Value>) -> Vec<Id> {
        value.iter().flat_map(list).filter_map(id).collect()
    }

    fn get<'a>(who: &'a Id, name: &str) -> Question<'a> {
        property(who, ACCESSIBLE, name)
    }

    fn property<'a>(who: &'a Id, about: &str, name: &str) -> Question<'a> {
        (who, "org.freedesktop.DBus.Properties", "Get", vec![Value::String(about.into()), Value::String(name.into())])
    }

    /// A window of an app, and what the app tells about it.
    /// How much of its page a browser has read. Until then nobody knows what is there.
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Page {
        Unread,
        Empty,
        Read,
    }

    impl Page {
        /// Firefox knows what is in it before it knows where, and Chromium says that it is not done.
        fn of(node: &Node<Id>, is_empty: bool) -> Self {
            let has_a_place = node.frame[2] > 0 && node.frame[3] > 0;
            match is_empty {
                _ if !has_a_place => Self::Unread,
                false => Self::Read,
                true if node.states & state::BUSY != 0 => Self::Unread,
                true => Self::Empty,
            }
        }
    }

    struct Reader {
        bus: Bus,
        window: u32,
        /// The keys go there.
        active: bool,
        /// It does not look into what it opened over its window, and tells what is under it.
        gtk3: bool,
        /// GTK 4 knows no places on the screen, only in its window.
        gtk4: bool,
        /// Browsers want to be asked for a pixel of the screen, however they tell their places.
        browser: bool,
        kit: String,
        /// Another window of the app looks just like this one.
        is_twin: bool,
        top: Id,
        fit: Fit,
        found: Vec<Found<Id>>,
        menu_open: bool,
        parts: Vec<Part<Id>>,
        /// How much on a web page had no name, or nothing in it.
        blank: usize,
        page: Page,
        /// The small windows of the app that it did not tell, or not in time. Nobody knows what is there.
        blind: Vec<Rect>,
        /// Those with nothing in them but words. GTK 4 says that its tooltips are menus.
        tips: Vec<Rect>,
        /// What is on such windows, whatever it is, and where.
        small: Vec<(u32, Sight)>,
        /// The highest number of an element so far. Only Qt has those.
        last: usize,
    }

    impl Reader {
        /// `None`: the app tells nothing about itself. An error: it did not answer in time.
        fn open(screen: &Screen, window: u32) -> Result<Option<Self>> {
            let Some((mut reader, mut roots, place, popups)) = Self::find(screen, window, false)? else { return Ok(None) };
            reader.bus.go_on();
            reader.fill(&roots, &place, &popups);
            if reader.kit == "Qt" && !reader.blind.is_empty() && !reader.bus.late {
                let menus = reader.by_number();
                if !menus.is_empty() {
                    roots.extend(menus);
                    reader.bus.go_on();
                    reader.fill(&roots, &place, &popups);
                }
            }
            let (started, mut before) = (Instant::now(), usize::MAX);
            // A page may really have a button without a name. Then to ask again changes nothing.
            while (reader.page != Page::Read || (1..before).contains(&reader.blank)) && started.elapsed() < WAKING {
                before = if reader.page == Page::Read { reader.blank } else { usize::MAX };
                std::thread::sleep(Duration::from_millis(100));
                reader.bus.go_on();
                reader.fill(&roots, &place, &popups);
            }
            Ok(Some(reader))
        }

        /// The app that a window belongs to, before anything in it is read. With it come its
        /// windows on the bus, the place of this one, and the small ones over it.
        #[allow(clippy::type_complexity)]
        fn find(screen: &Screen, window: u32, require_owner: bool) -> Result<Option<(Self, Vec<Id>, Rect, Vec<Rect>)>> {
            let [pid] = screen.told(window, "_NET_WM_PID")[..] else { return Ok(None) };
            // An app that asks itself waits for its own answer.
            if pid == std::process::id() {
                return Ok(None);
            }
            // A question to answer with yes or no often has none.
            let title = screen.title(window);
            let Some(mut bus) = Bus::open() else { return Ok(None) };
            let everybody = ("org.a11y.atspi.Registry".into(), "/org/a11y/atspi/accessible/root".into());
            let apps = ids(bus.one((&everybody, ACCESSIBLE, "GetChildren", vec![])));
            let post = ("org.freedesktop.DBus".into(), "/org/freedesktop/DBus".into());
            let process = |app: &Id| {
                (&post, "org.freedesktop.DBus", "GetConnectionUnixProcessID", vec![Value::String(app.0.clone())])
            };
            let pids = bus.ask(&apps.iter().map(process).collect::<Vec<_>>());
            if bus.late {
                bail!(NOT_IN_TIME);
            }
            let its_own = apps.iter().zip(pids).filter(|(_, told)| told.as_ref().and_then(number) == Some(pid as i32));
            let mut own: Vec<_> = its_own.map(|(app, _)| app.clone()).collect();
            // In a sandbox a program has another number than outside. Then its window has to do.
            let boxed = own.is_empty();
            // Mutter exposes another process with the same title and geometry for the
            // window frame. It cannot vouch for password fields inside the XWayland client.
            if boxed && require_owner {
                return Ok(None);
            }
            if boxed {
                own = apps;
            }
            let inside = bus.all(&own, "GetChildren");
            bus.again();
            let tops: Vec<_> = inside.into_iter().flat_map(ids).collect();
            let active = screen.told(screen.root, "_NET_ACTIVE_WINDOW").first() == Some(&window);
            let shapes = screen.shapes(window);
            let names = bus.get(&tops, "Name");
            if boxed {
                // The one that did not answer may be another app.
                bus.again();
            }
            let states = bus.all(&tops, "GetState");
            bus.again();
            #[allow(clippy::type_complexity)]
            let mut best: Option<((bool, bool, bool), Id, Fit, String)> = None;
            let mut is_twin = false;
            for ((top, name), states) in tops.iter().zip(names).zip(states) {
                let name = name.as_ref().and_then(text);
                let named = title.as_deref().is_some_and(|title| name.is_some_and(|name| name.trim() == title));
                let states = bits(states);
                let in_front = active && states & state::ACTIVE != 0;
                if states & state::SHOWING == 0 || boxed && !(named && (in_front || !active)) {
                    continue;
                }
                // Chromium reads its windows only once somebody asks for this.
                let app = (top.0.clone(), "/org/a11y/atspi/accessible/root".to_string());
                let kit = property(&app, "org.a11y.atspi.Application", "ToolkitName");
                let told = bus.ask(&[kit, (top, ACCESSIBLE, "GetAttributes", vec![])]);
                let kit = told[0].as_ref().and_then(text).unwrap_or_default();
                let frame = bus.one((top, COMPONENT, "GetExtents", vec![Value::Uint32((kit == "GTK").into())]));
                if boxed {
                    bus.again();
                }
                // Without that nobody knows where its things are.
                let frame = frame_of(frame);
                let Some(fit) = Fit::new(frame, &shapes) else { continue };
                // Two new documents have the same title and the same size.
                let near = |told: i32, there: i32| (f64::from(told) * fit.scale - f64::from(there)).abs() <= 2.0 * fit.scale;
                let is_here = shapes.iter().any(|shape| near(frame[0], shape.x) && near(frame[1], shape.y));
                let fits = (named, in_front, is_here);
                let known = best.as_ref().map(|(known, ..)| *known);
                is_twin = known == Some(fits) || is_twin && known > Some(fits);
                if known.is_none_or(|known| fits > known) {
                    best = Some((fits, top.clone(), fit, kit));
                }
            }
            // In a sandbox it may as well be another app that hangs.
            if bus.late && !boxed {
                bail!(NOT_IN_TIME);
            }
            let Some((_, top, fit, kit)) = best else { return Ok(None) };
            let [gtk3, gtk4] = ["gtk", "GTK"].map(|name| kit == name);
            let browser = matches!(&kit[..], "Chromium" | "Gecko");
            let popups = screen.popups(pid);
            let reader = Self {
                bus, window, active, gtk3, gtk4, browser, kit, is_twin, top, fit,
                found: vec![], menu_open: false, parts: vec![], blank: 0, page: Page::Unread,
                blind: vec![], tips: vec![], small: vec![], last: 0,
            };
            // A menu can be a window of its own, beside the one that it belongs to.
            let top = &reader.top;
            let others = tops.into_iter().filter(|other| !popups.is_empty() && other.0 == top.0 && other != top);
            let roots: Vec<_> = std::iter::once(top.clone()).chain(others).collect();
            Ok(Some((reader, roots, shapes[0], popups)))
        }

        /// Where the walk begins: the window, and the others of the app.
        fn spots(&self, roots: &[Id], window: &Rect) -> Vec<Spot<Id>> {
            // Of the other windows of the app only the small ones count that lie over it.
            let spot = |(i, id): (usize, &Id)| Spot::top(id, self.fit, if i == 0 { sight(window) } else { [0.0; 4] });
            roots.iter().enumerate().map(spot).collect()
        }

        /// Where the window shows passwords, and the small ones over it of which nobody knows what
        /// they show. An error: the app does not tell, or not with so much `patience`.
        fn secrets(&mut self, roots: &[Id], window: &Rect, popups: &[Rect], patience: Duration) -> Result<(Vec<Rect>, Vec<Rect>)> {
            let started = Instant::now();
            self.bus.patience = patience;
            loop {
                self.bus.go_on();
                self.bus.until = self.bus.until.max(Instant::now() + patience);
                let told = self.search_secrets(roots, window, popups)?;
                if self.bus.late {
                    bail!(NOT_IN_TIME);
                }
                if self.page != Page::Unread {
                    return Ok(told);
                }
                if started.elapsed() > WAKING {
                    bail!("the browser has not read its page");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn search_secrets(&mut self, roots: &[Id], window: &Rect, popups: &[Rect]) -> Result<(Vec<Rect>, Vec<Rect>)> {
            self.page = if self.browser { Page::Unread } else { Page::Read };
            self.small.clear();
            // An app that tells only that it has a window does not tell what it shows.
            let count = self.bus.one(get(&self.top, "ChildCount")).as_ref().and_then(number);
            if count.is_none_or(|count| count < 1) {
                bail!("the app does not tell what is in its window");
            }
            // Two windows that look the same cannot be told apart.
            if self.is_twin {
                bail!("nobody knows which window of the app this is");
            }
            let ways = self.ways(roots)?;
            let (mut least_read, mut is_all) = (None, true);
            let (spots, anchored) = (self.spots(roots, window), self.gtk4);
            let Walked { secrets, is_cut, .. } = walk(spots, popups, anchored, self.browser, true, |spots| {
                let mut nodes = self.basics(&spots.iter().map(|spot| &spot.id).collect::<Vec<_>>());
                match &ways {
                    Some(ways) => {
                        for (node, spot) in nodes.iter_mut().zip(spots) {
                            node.inside = ways.get(&spot.id).cloned().unwrap_or_default();
                            // What Chromium opens over its window is another one beside it.
                            if roots[1..].contains(&spot.id) {
                                self.small.push((node.kind, spot.fit.pixels(node.frame)));
                            }
                        }
                    }
                    None => {
                        let gtk = self.gtk3 || self.gtk4;
                        let may_show = |node: &Node<Id>| {
                            node.states & state::SHOWING != 0 || gtk && node.frame[2] > 1 && node.frame[3] > 1
                        };
                        let shown: Vec<_> = (0..nodes.len()).filter(|i| may_show(&nodes[*i])).collect();
                        // Nobody types a password into a long table.
                        let (tables, others): (Vec<_>, Vec<_>) = shown.into_iter().partition(|i| is_table(nodes[*i].kind));
                        let ask = |of: &[usize]| of.iter().map(|i| (&spots[*i].id, nodes[*i].kind)).collect::<Vec<_>>();
                        let mut inside = self.inside(&ask(&tables)).0;
                        let (more, is_whole) = self.inside(&ask(&others));
                        inside.extend(more);
                        is_all &= is_whole;
                        let shown: Vec<_> = tables.into_iter().chain(others).collect();
                        for (i, inside) in shown.into_iter().zip(inside) {
                            nodes[i].inside = inside;
                            if spots[i].over {
                                self.small.push((nodes[i].kind, spots[i].fit.pixels(nodes[i].frame)));
                            }
                        }
                    }
                }
                least_read = least_read.into_iter().chain(self.see_pages(&nodes, spots)).min();
                nodes
            });
            self.page = self.page.max(least_read.unwrap_or(Page::Unread));
            if is_cut || !is_all {
                bail!("the app shows too much to look for its password fields");
            }
            let slack = 2.0 * self.fit.scale;
            let is_it = |popup: &Rect, place: Sight| sight(popup).iter().zip(place).all(|(one, other)| (one - other).abs() <= slack);
            let is_known = |popup: &Rect| {
                // Firefox has everything in one window, and it was searched as a whole.
                let is_in = |place| if ways.is_some() { is_it(popup, place) } else { holds(popup, place) };
                self.kit == "Gecko" || self.small.iter().any(|(_, place)| is_in(*place))
            };
            Ok((secrets, popups.iter().filter(|popup| !is_known(popup)).copied().collect()))
        }

        /// The ways down to the pages and the password fields: what counts in each element on
        /// them. However much there is, that is one question. `None`: the app cannot be asked for it,
        /// or it does not know all of them. A window of GTK 3 may show a page of WebKit, which is
        /// another program.
        fn ways(&mut self, roots: &[Id]) -> Result<Option<HashMap<Id, Vec<Id>>>> {
            if self.gtk3 || self.gtk4 {
                return Ok(None);
            }
            let with = [kind::PASSWORD, kind::DOCUMENT_WEB].map(|kind| (kind as usize / 32, 1u32 << (kind % 32)));
            let mut roles = [0u32; 5];
            with.into_iter().for_each(|(word, bit)| roles[word] |= bit);
            let with = matches([0; 2], &roles.map(|word| word as i32), 0);
            let ask = |root| (root, COLLECTION, "GetMatches", with.clone());
            let told = self.bus.ask(&roots.iter().map(ask).collect::<Vec<_>>());
            if self.bus.late {
                bail!(NOT_IN_TIME);
            }
            if told.iter().any(Option::is_none) {
                return Ok(None);
            }
            let mut ways = HashMap::<Id, Vec<Id>>::new();
            let mut seen: HashSet<Id> = roots.iter().cloned().collect();
            let mut last: Vec<Id> = told.into_iter().flat_map(ids).filter(|id| seen.insert(id.clone())).collect();
            for _ in 0..200 {
                let parents = self.bus.get(&last, "Parent");
                let mut next = Vec::new();
                for (id, parent) in last.into_iter().zip(parents) {
                    let parent = parent.as_ref().and_then(self::id).context("nobody knows what a password field is in")?;
                    if seen.insert(parent.clone()) {
                        next.push(parent.clone());
                    }
                    ways.entry(parent).or_default().push(id);
                }
                last = next;
                if last.is_empty() {
                    return Ok(Some(ways));
                }
            }
            bail!("nobody knows what a password field is in")
        }

        /// How much the browser has read of the page that it knows least about.
        fn see_pages(&mut self, nodes: &[Node<Id>], spots: &[Spot<Id>]) -> Option<Page> {
            // A question of the browser itself has no page to wait for.
            if nodes.iter().zip(spots).any(|(node, spot)| self.asks(node, spot)) {
                self.page = Page::Read;
            }
            let is_page = |(node, spot): &(&Node<Id>, &Spot<Id>)| is_page(node) && !spot.web;
            let pages: Vec<_> = nodes.iter().zip(spots).filter(is_page).collect();
            let counts = self.bus.get(pages.iter().map(|(_, spot)| &spot.id), "ChildCount");
            let count = |count: Option<Value>| count.as_ref().and_then(number).unwrap_or(0);
            pages.into_iter().zip(counts).map(|((page, _), told)| Page::of(page, count(told) < 1)).min()
        }

        fn asks(&self, node: &Node<Id>, spot: &Spot<Id>) -> bool {
            spot.id == self.top && matches!(node.kind, kind::ALERT | kind::DIALOG)
        }

        fn fill(&mut self, roots: &[Id], window: &Rect, popups: &[Rect]) {
            (self.blank, self.page) = (0, Page::Unread);
            self.small.clear();
            let roots = self.spots(roots, window);
            let (anchored, browser) = (self.gtk4, self.browser);
            let Walked { is_cut, found, menu_open, parts, .. } =
                walk(roots, popups, anchored, browser, false, |spots| self.tell(spots));
            (self.found, self.menu_open, self.parts) = (found, menu_open, parts);
            let is_tip = |popup: &&Rect| {
                let on_it = || self.small.iter().filter(|(_, place)| holds(popup, *place)).map(|(kind, _)| *kind);
                on_it().any(|kind| kind == kind::LABEL) && on_it().all(|kind| matches!(kind, kind::LABEL | kind::PANEL))
            };
            self.tips = popups.iter().filter(is_tip).copied().collect();
            let is_known = |popup: &Rect| {
                let is_on_it = |one: &Found<Id>| one.spot.over && holds(popup, sight(&one.element.bounds));
                self.tips.contains(popup) || self.found.iter().any(is_on_it)
            };
            self.blind = popups.iter().filter(|popup| self.bus.late || is_cut || !is_known(popup)).copied().collect();
            if self.browser {
                // The order is about the page, and a model is not told the end of a long list.
                self.found.sort_by_key(|one| !one.spot.web);
            } else {
                self.page = Page::Read;
            }
            if self.gtk4 {
                let mut found = std::mem::take(&mut self.found);
                let window = self.top.clone();
                uncover(&mut found, &window, |places| self.hits(places));
                self.found = found;
            }
            if !self.active {
                self.found.iter_mut().for_each(|one| one.element.focused = false);
            }
        }

        /// Qt has menus and other small windows that are in no window of the app. But it numbers
        /// all that it ever told or showed, and answers to that.
        fn by_number(&mut self) -> Vec<Id> {
            const FIRST: usize = 1 << 31;
            const FEW: usize = 50;
            let app = self.top.0.clone();
            let id = |number: usize| (app.clone(), format!("{NUMBERED}{number}"));
            let (mut found, last) = (Vec::new(), self.last.max(FIRST));
            self.bus.go_on();
            // Mostly it is new. What comes after the last one ends where nobody answers any more.
            let (mut next, mut before) = (Some(last + 1), last + 1);
            while found.len() < self.blind.len() && !self.bus.late && (next.is_some() || before > FIRST) {
                let some: Vec<Id> = match next {
                    Some(from) => (from..from + FEW).map(id).collect(),
                    None => (before.saturating_sub(4 * FEW).max(FIRST)..before).map(id).collect(),
                };
                let places = self.bus.ask(&some.iter().map(|id| (id, COMPONENT, "GetExtents", vec![Value::Uint32(0)])).collect::<Vec<_>>());
                match next {
                    Some(from) => next = places.iter().any(Option::is_some).then_some(from + FEW),
                    None => before -= some.len(),
                }
                let slack = 2.0 * self.fit.scale;
                let is_one = |place: Option<Value>| {
                    let place = self.fit.pixels(frame_of(place));
                    self.blind.iter().any(|popup| sight(popup).iter().zip(place).all(|(one, other)| (one - other).abs() <= slack))
                };
                let there: Vec<Id> = some.into_iter().zip(places).filter(|(_, place)| is_one(place.clone())).map(|(id, _)| id).collect();
                // What fills it has the same place, and is in it.
                let parents = self.bus.get(&there, "Parent");
                let is_top = |parent: Option<Value>| parent.as_ref().and_then(self::id).is_none_or(|(_, path)| path.ends_with("/root"));
                found.extend(there.into_iter().zip(parents).filter(|(_, parent)| is_top(parent.clone())).map(|(id, _)| id));
            }
            found
        }

        fn coordinates(&self) -> Value {
            Value::Uint32(self.gtk4.into())
        }

        /// WebKit draws a page in another program. GTK 4 has no place on the screen, and there the
        /// page tells the one in the window instead.
        fn is_in_window(&self, id: &Id) -> bool {
            self.gtk4 && id.0 != self.top.0
        }

        /// What kind they are, what they are right now and where.
        fn basics(&mut self, ids: &[&Id]) -> Vec<Node<Id>> {
            let questions: Vec<_> = ids.iter().flat_map(|id| {
                let coordinates = if self.is_in_window(id) { Value::Uint32(0) } else { self.coordinates() };
                [
                    (*id, ACCESSIBLE, "GetRole", vec![]),
                    (*id, ACCESSIBLE, "GetState", vec![]),
                    (*id, COMPONENT, "GetExtents", vec![coordinates]),
                ]
            }).collect();
            let mut told = self.bus.ask(&questions).into_iter();
            let mut nodes: Vec<_> = ids.iter().map(|id| {
                let mut next = || told.next().flatten();
                let kind = next().as_ref().and_then(number).unwrap_or(0) as u32;
                Node { kind, states: bits(next()), frame: frame_of(next()), is_in_window: self.is_in_window(id), ..Node::default() }
            }).collect();
            if self.gtk4 {
                self.find_hidden(ids, &mut nodes);
            }
            nodes
        }

        /// In GTK 4 only one kind of password field says that it is one. The others are a text that
        /// shows dots. This question is about what is shown, and `GetText` would tell the password.
        fn find_hidden(&mut self, ids: &[&Id], nodes: &mut [Node<Id>]) {
            const SHOWN: u64 = state::EDITABLE | state::SHOWING;
            let one_at = |at: i32| vec![Value::Int32(at), Value::Uint32(0)];
            let is_text = |node: &Node<Id>| {
                matches!(node.kind, kind::TEXT | kind::ENTRY) && node.states & (SHOWN | state::MULTI_LINE) == SHOWN
            };
            let texts: Vec<_> = (0..nodes.len()).filter(|i| is_text(&nodes[*i])).collect();
            let ask = |i: &usize| [0, 1].map(|at| (ids[*i], "org.a11y.atspi.Text", "GetStringAtOffset", one_at(at)));
            let told = self.bus.ask(&texts.iter().flat_map(ask).collect::<Vec<_>>());
            for (i, told) in texts.into_iter().zip(told.chunks(2)) {
                let shown: String = told.iter().filter_map(|told| text(told.as_ref()?)).collect();
                // One star can as well be the beginning of "*.pdf".
                if shown.starts_with(['●', '•', '✱', '✺']) || shown == "**" {
                    nodes[i].kind = kind::PASSWORD;
                }
            }
        }

        /// What these elements tell about themselves. Only what is on the screen is asked for more.
        fn tell(&mut self, spots: &[Spot<Id>]) -> Vec<Node<Id>> {
            let numbers = spots.iter().filter_map(|spot| spot.id.1.strip_prefix(NUMBERED)?.parse().ok());
            self.last = numbers.fold(self.last, usize::max);
            let mut nodes = self.basics(&spots.iter().map(|spot| &spot.id).collect::<Vec<_>>());
            let shown: Vec<_> = (0..nodes.len()).filter(|i| nodes[*i].states & state::SHOWING != 0).collect();
            let (inside, _) = self.inside(&shown.iter().map(|i| (&spots[*i].id, nodes[*i].kind)).collect::<Vec<_>>());
            for (i, inside) in shown.iter().zip(inside) {
                nodes[*i].inside = inside;
                if spots[*i].over {
                    self.small.push((nodes[*i].kind, spots[*i].fit.pixels(nodes[*i].frame)));
                }
            }
            let worth = |i: &usize| {
                let (node, spot) = (&nodes[*i], &spots[*i]);
                let around = node.stands(spot.around, spot.web);
                around != Around::Control && node.kind != kind::PASSWORD && role(node.kind, node.states, around, spot.web).is_some()
            };
            let worth: Vec<_> = shown.into_iter().filter(worth).collect();
            let names = self.names(&worth.iter().map(|i| (&spots[*i].id, nodes[*i].kind)).collect::<Vec<_>>());
            for (i, name) in worth.into_iter().zip(names) {
                nodes[i].name = name;
                self.blank += usize::from(spots[i].web && nodes[i].name.is_empty());
            }
            // A question of the browser itself has no page to wait for.
            if nodes.iter().zip(spots).any(|(node, spot)| self.asks(node, spot)) {
                self.page = Page::Read;
            }
            for (page, spot) in nodes.iter().zip(spots).filter(|(node, _)| is_page(node)) {
                let read = Page::of(page, page.inside.is_empty());
                self.blank += usize::from(read != Page::Read);
                // One in another only gets that time while there is more to come.
                if !spot.web {
                    self.page = self.page.max(read);
                }
            }
            nodes
        }

        /// What is in these elements. A long table counts as empty: it may make all its cells when
        /// it is asked for them. So does a box with very many, for which Chromium needs a second.
        /// To count them is quick. The second answer: whether there was no such one.
        fn inside(&mut self, of: &[(&Id, u32)]) -> (Vec<Vec<Id>>, bool) {
            const LONG_TABLE: i32 = 300;
            const LONG: i32 = 1_500;
            let counts = self.bus.get(of.iter().map(|(id, _)| *id), "ChildCount");
            let mut is_all = true;
            let short = of.iter().zip(counts).map(|((_, kind), count)| {
                let (most, count) = (if is_table(*kind) { LONG_TABLE } else { LONG }, count.as_ref().and_then(number).unwrap_or(0));
                is_all &= (0..=most).contains(&count);
                (1..=most).contains(&count)
            });
            let short: Vec<_> = short.collect();
            let asked = of.iter().zip(&short).filter(|(_, short)| **short);
            let mut told = self.bus.all(asked.map(|((id, _), _)| *id), "GetChildren").into_iter();
            let inside = short.into_iter().map(|short| if short { ids(told.next().flatten()) } else { Vec::new() });
            (inside.collect(), is_all)
        }

        /// Its name, or the text beside it, or what it says when the mouse rests on it. A field
        /// never tells what is in it.
        fn names(&mut self, asked: &[(&Id, u32)]) -> Vec<String> {
            let mut names = vec![String::new(); asked.len()];
            let missing = |names: &[String]| (0..names.len()).filter(|i| names[*i].trim().is_empty()).collect::<Vec<_>>();
            let told = self.bus.get(asked.iter().map(|(id, _)| *id), "Name");
            for (name, told) in names.iter_mut().zip(told) {
                *name = told.as_ref().and_then(text).unwrap_or_default();
            }
            let without = missing(&names);
            let told = self.bus.all(without.iter().map(|i| asked[*i].0), "GetRelationSet");
            let labels: Vec<_> = without.into_iter().zip(told).filter_map(|(i, told)| Some((i, label_of(&told?)?))).collect();
            let told = self.bus.ask(&labels.iter().flat_map(|(_, label)| {
                // GTK 4 gives the labels in its menus no name.
                [get(label, "Name"), (label, "org.a11y.atspi.Text", "GetText", vec![Value::Int32(0), Value::Int32(-1)])]
            }).collect::<Vec<_>>());
            for ((i, _), told) in labels.iter().zip(told.chunks(2)) {
                let mut told = told.iter().filter_map(|told| text(told.as_ref()?)).filter(|text| !text.trim().is_empty());
                names[*i] = told.next().unwrap_or_default();
            }
            let without = missing(&names);
            let told = self.bus.get(without.iter().map(|i| asked[*i].0), "Description");
            for (i, told) in without.into_iter().zip(told) {
                names[i] = told.as_ref().and_then(text).unwrap_or_default();
            }
            let mut without = missing(&names);
            without.retain(|i| matches!(asked[*i].1, kind::ENTRY | kind::TEXT));
            let told = self.bus.all(without.iter().map(|i| asked[*i].0), "GetAttributes");
            for (i, told) in without.into_iter().zip(told) {
                let Some(Value::Dict(_, _, known)) = told else { continue };
                let hint = known.iter().find(|(key, _)| text(key).as_deref() == Some("placeholder-text"));
                names[i] = hint.and_then(|(_, hint)| text(hint)).unwrap_or_default();
            }
            names
        }

        /// What lies at places in windows, each followed by what it is in.
        fn hits(&mut self, places: &[(Id, (i32, i32))]) -> Vec<Option<Vec<Id>>> {
            let mut around = HashMap::<Id, Option<Id>>::new();
            let mut asked: Vec<Question> = Vec::with_capacity(places.len());
            for (window, (x, y)) in places {
                let with = vec![Value::Int32(*x), Value::Int32(*y), self.coordinates()];
                asked.push((window, COMPONENT, "GetAccessibleAtPoint", with));
            }
            let told = self.bus.ask(&asked);
            let mut there: Vec<Vec<Id>> = told.iter().map(|told| told.as_ref().and_then(id).into_iter().collect()).collect();
            // The text of a button is in the button. And GTK 4 finds the entries of a closed menu,
            // deep in the one that opens it.
            for _ in 0..20 {
                let last = there.iter().filter_map(|chain| chain.last());
                let mut new: Vec<_> = last.filter(|last| !around.contains_key(*last)).cloned().collect();
                new.sort();
                new.dedup();
                let parents = self.bus.get(&new, "Parent");
                around.extend(new.into_iter().zip(parents.iter().map(|told| told.as_ref().and_then(id))));
                for chain in &mut there {
                    let next = chain.last().and_then(|last| around.get(last)?.clone());
                    chain.extend(next);
                }
            }
            // Without its answer to all of that, nobody knows what they are in.
            let is_late = self.bus.late;
            told.into_iter().zip(there).map(|(told, there)| told.filter(|_| !is_late).map(|_| there)).collect()
        }

        /// What is at this place of the window. The list may end before it gets there, or have
        /// something that is covered. With it comes what it is right now.
        fn at(&mut self, place: (i32, i32)) -> Result<Option<(SemanticElement, u64)>> {
            self.bus.go_on();
            let part = self.parts.iter().rev().find(|part| within(part.sight, place)).filter(|_| !self.browser);
            let fit = part.map_or(self.fit, |part| part.fit);
            // GTK 4 subtracts the place of the one that is asked twice. That of the window is 0.
            let start = part.filter(|_| !self.gtk4).map_or(&self.top, |part| &part.id);
            let (mut there, (x, y)) = (start.clone(), if self.browser { place } else { fit.place(place) });
            // Some tell only the next one on the way.
            for _ in 0..if self.gtk4 { 1 } else { 40 } {
                let with = vec![Value::Int32(x), Value::Int32(y), self.coordinates()];
                match self.bus.one((&there, COMPONENT, "GetAccessibleAtPoint", with)).as_ref().and_then(id) {
                    Some(next) if next != there => there = next,
                    _ => break,
                }
            }
            let met = self.met(there, true);
            if self.bus.late || met.is_none() && self.page == Page::Unread {
                bail!(NOT_IN_TIME);
            }
            let (met, way) = met.map_or((None, vec![]), |(element, states, way)| (Some((element, states)), way));
            let is_other = |one: &&Found<Id>| {
                let may_be = self.gtk3 && one.is_at(place) || one.is_in_doubt() && one.may_be_at(place);
                may_be && one.told && !one.spot.over && !way.contains(&one.spot.id)
            };
            let others = self.found.iter().filter(is_other).map(|one| (one.element.clone(), one.states));
            let both = |mut one: (SemanticElement, u64), other: (SemanticElement, u64)| {
                add(&mut one.0, other.0);
                one
            };
            let Some((mut element, states)) = met.into_iter().chain(others).reduce(both) else { return Ok(None) };
            if !element.bounds.contains(place.0, place.1) {
                element.bounds = Rect { x: place.0, y: place.1, width: 1, height: 1 };
            }
            element.focused &= self.active;
            Ok(Some((element, states)))
        }

        /// What a step meets that goes to this element, what it is right now, and the way there.
        fn met(&mut self, id: Id, by_the_mouse: bool) -> Option<(SemanticElement, u64, Vec<Id>)> {
            let mut way = vec![id];
            while way.last() != Some(&self.top) && way.len() < 100 {
                let Some(next) = self.parent(&way[way.len() - 1]).filter(|next| !way.contains(next)) else { break };
                way.push(next);
            }
            way.reverse();
            let is_whole = way[0] == self.top;
            let mut nodes = self.basics(&way.iter().collect::<Vec<_>>());
            if by_the_mouse {
                // GTK finds the entries of a closed menu and what is on the hidden page of a tab.
                let shown = nodes.iter().take_while(|node| node.states & state::SHOWING != 0).count();
                nodes.truncate(shown);
            }
            let may_count = |node: &Node<Id>| {
                [Around::Menu, Around::List].iter().any(|around| role(node.kind, node.states, *around, false).is_some())
            };
            let asked: Vec<_> = (0..nodes.len()).filter(|i| may_count(&nodes[*i])).collect();
            let names = self.names(&asked.iter().map(|i| (&way[*i], nodes[*i].kind)).collect::<Vec<_>>());
            asked.into_iter().zip(names).for_each(|(i, name)| nodes[i].name = name);
            // Any entry of a menu counts if nobody knows what it is in.
            let (i, element) = reached(&nodes, if is_whole { Around::Window } else { Around::Menu })?;
            // The list knows best where it is and whether it has the keyboard.
            if let Some(known) = self.found.iter().find(|one| one.spot.id == way[i]) {
                let SemanticElement { bounds, focused, .. } = known.element;
                return Some((SemanticElement { bounds, focused, ..element }, nodes[i].states, way));
            }
            let part = self.parts.iter().rev().find(|part| way[..=i].contains(&part.id));
            let place = part.map_or(self.fit, |part| part.fit).pixels(nodes[i].frame);
            Some((SemanticElement { bounds: rect(place), ..element }, nodes[i].states, way))
        }

        fn parent(&mut self, of: &Id) -> Option<Id> {
            self.bus.one(get(of, "Parent")).as_ref().and_then(id)
        }

        /// What has the keyboard. The list may end before it gets there.
        fn focused(&mut self) -> Result<Vec<(SemanticElement, u64)>> {
            const FOCUSED_BIT: i32 = state::FOCUSED as i32;
            // One that has this state, whatever else it is.
            let with = matches([FOCUSED_BIT, 0], &[0; 4], 5);
            let top = self.top.clone();
            self.bus.patience = LONG_PATIENCE;
            self.bus.go_on();
            let mut focused = ids(self.bus.one((&top, COLLECTION, "GetMatches", with)));
            let mut is_whole = true;
            if focused.is_empty() {
                self.bus.go_on();
                (focused, is_whole) = self.search();
                is_whole &= !self.bus.late;
            }
            self.bus.patience = PATIENCE;
            self.bus.go_on();
            // It may be tiny or out of sight: the keyboard reaches that as well.
            let met = focused.into_iter().filter_map(|there| self.met(there, false));
            let met: Vec<_> = met.map(|(element, states, _)| (SemanticElement { focused: true, ..element }, states)).collect();
            if self.bus.late || met.is_empty() && !(is_whole && self.page != Page::Unread) {
                bail!(NOT_IN_TIME);
            }
            Ok(met)
        }

        /// What Enter presses while this has the keyboard, if that is not the same. In a text of
        /// several lines it only begins the next one. `None`: something without a name has it.
        fn on_enter(&self, on: Option<&(SemanticElement, u64)>) -> Option<SemanticElement> {
            let is_its_own = |(on, states): &(SemanticElement, u64)| {
                matches!(&on.role[..], "button" | "link" | "menuitem") || states & state::MULTI_LINE != 0
            };
            if on.is_some_and(is_its_own) {
                return None;
            }
            let is_default = |one: &&Found<Id>| one.told && one.element.role == "button" && one.states & state::IS_DEFAULT != 0;
            let button = self.found.iter().find(is_default)?;
            let (role, bounds) = (DEFAULT_BUTTON.into(), Rect::default());
            Some(SemanticElement { role, bounds, focused: false, ..button.element.clone() })
        }

        /// The same for an app that cannot be asked for it, and whether all of it was searched.
        fn search(&mut self) -> (Vec<Id>, bool) {
            const MOST: usize = 5_000;
            let (mut level, mut visited, mut focused) = (vec![self.top.clone()], 0, Vec::new());
            let (mut is_whole, mut was_found) = (true, false);
            while !level.is_empty() {
                is_whole &= level.len() <= MOST - visited;
                level.truncate(MOST - visited);
                visited += level.len();
                let states = self.bus.all(&level, "GetState");
                let kinds = self.bus.all(&level, "GetRole");
                // In Qt a list has the keyboard, and so has the entry in it where the keys go.
                let (mut shown, mut deeper) = (Vec::new(), Vec::new());
                for ((id, states), kind) in level.iter().zip(states.into_iter().map(bits)).zip(kinds) {
                    let kind = kind.as_ref().and_then(number).unwrap_or(0) as u32;
                    if states & state::FOCUSED != 0 {
                        focused.push(id.clone());
                        // The open tab says so as well.
                        if kind != kind::PAGE_TAB {
                            deeper.push((id, kind));
                        }
                    }
                    if states & state::SHOWING != 0 {
                        shown.push((id, kind));
                    }
                }
                if was_found || !deeper.is_empty() {
                    (shown, was_found) = (deeper, true);
                }
                let (inside, is_all) = self.inside(&shown);
                is_whole &= is_all;
                level = inside.into_iter().flatten().collect();
            }
            (focused, is_whole)
        }

        /// What a click meets on this small window that the app opened over its own.
        fn over(&self, window: Rect, place: (i32, i32)) -> Option<SemanticElement> {
            // Also a button between the entries of a menu, which is not in the list.
            let there = self.found.iter().filter(|one| one.spot.over && one.may_be_at(place));
            let mut there: Vec<_> = there.collect();
            if there.is_empty() {
                // Some entries are told only as wide as their words.
                let is_beside = |one: &&Found<Id>| {
                    let line = Rect { x: window.x, width: window.width, ..one.element.bounds };
                    let is_entry = matches!(&one.element.role[..], "menuitem" | "listitem");
                    is_entry && one.spot.over && holds(&window, sight(&one.element.bounds)) && line.contains(place.0, place.1)
                };
                let beside = self.found.iter().filter(is_beside);
                there.extend(beside.min_by_key(|one| (one.element.bounds.x - place.0).abs()));
            }
            there.sort_by_key(|one| (!one.is_at(place), one.element.bounds.width as u64 * one.element.bounds.height as u64));
            let (first, others) = there.split_first()?;
            let mut element = first.element.clone();
            let others = others.iter().filter(|one| first.is_in_doubt() || one.is_in_doubt());
            others.for_each(|one| add(&mut element, one.element.clone()));
            Some(element)
        }

        fn elements(&self) -> Vec<SemanticElement> {
            self.found.iter().filter(|one| one.told).map(|one| one.element.clone()).collect()
        }
    }

    /// Asks an app for elements with all of these states and any of these roles, one bit for each.
    /// `most` of them, or with 0 all.
    fn matches(states: [i32; 2], roles: &[i32], most: i32) -> Vec<Value> {
        const ALL: Value = Value::Int32(1);
        const ANY: Value = Value::Int32(2);
        let bits = |bits: &[i32]| Value::Array("i".into(), bits.iter().copied().map(Value::Int32).collect());
        let some = roles.iter().any(|bits| *bits != 0);
        let rule = Value::Struct(vec![
            bits(&states),
            ALL,
            Value::Dict("s".into(), "s".into(), vec![]),
            ALL,
            bits(roles),
            if some { ANY } else { ALL },
            Value::Array("s".into(), vec![]),
            ALL,
            Value::Bool(false),
        ]);
        vec![rule, Value::Uint32(1), Value::Int32(most), Value::Bool(true)]
    }

    fn is_table(kind: u32) -> bool {
        matches!(kind, kind::LIST | kind::TABLE | kind::TREE | kind::TREE_TABLE)
    }

    fn is_page(node: &Node<Id>) -> bool {
        node.kind == kind::DOCUMENT_WEB && node.states & state::SHOWING != 0
    }

    fn bits(states: Option<Value>) -> u64 {
        let words = states.iter().flat_map(list).filter_map(number).map(|word| u64::from(word as u32));
        words.zip([0, 32]).map(|(word, by)| word << by).sum()
    }

    fn frame_of(told: Option<Value>) -> Frame {
        let numbers: Vec<_> = told.iter().flat_map(list).filter_map(number).collect();
        // Hidden things are at the end of the world, and to add to that would be too much.
        numbers.try_into().map(|frame: Frame| frame.map(|number| number.clamp(-1_000_000, 1_000_000))).unwrap_or_default()
    }

    fn label_of(relations: &Value) -> Option<Id> {
        const LABELLED_BY: i32 = 2;
        list(relations).iter().find_map(|relation| match list(relation) {
            [kind, labels] if number(kind) == Some(LABELLED_BY) => list(labels).iter().find_map(id),
            _ => None,
        })
    }

    /// The windows on the screen and before them what is in the one in front, or in the one that
    /// the person picked, with all windows of its app.
    fn seen(
        screen: &Screen,
        front: Option<u32>,
        picked: Option<(u32, &[u32])>,
    ) -> Result<(SemanticTree, Result<Option<Reader>>)> {
        let mut tree = linux_windows(front, picked.map(|(_, own)| own))?;
        let reader = front.map_or(Ok(None), |window| Reader::open(screen, window));
        if let Ok(Some(reader)) = &reader {
            // While a menu is open, a click beside it only closes it.
            let windows = if reader.menu_open { Vec::new() } else { std::mem::take(&mut tree.elements) };
            tree.elements = reader.elements();
            tree.elements.extend(windows);
        }
        Ok((tree, reader))
    }

    /// Native Wayland does not disclose screen coordinates for other applications.
    /// Keep the accessibility object's identity and invoke it by that identity. Window
    /// offsets must never become monitor coordinates or password blackout rectangles.
    #[derive(Default)]
    pub(crate) struct WaylandView {
        pub(crate) tree: SemanticTree,
        ids: Vec<Id>,
        top: Option<Id>,
        others: Vec<Id>,
    }

    impl WaylandView {
        pub(crate) fn available() -> bool {
            Bus::open().is_some()
        }

        pub(crate) fn read() -> Result<Self> {
            Self::inspect(false)
        }

        /// Window-relative offsets cannot mask a monitor. If a protected field
        /// could be visible, use named controls alone. A positive result is only
        /// a preflight for local review, never proof of global window coverage.
        pub(crate) fn for_picture() -> Option<Self> {
            let view = Self::inspect(true).ok()?;
            (view.top.is_some() && !view.ids.is_empty()
                && !view.tree.elements.iter().any(|el| el.sensitive)).then_some(view)
        }

        pub(crate) fn unchanged(&self, other: &Self) -> bool {
            self.top == other.top && self.others == other.others && self.ids == other.ids
                && self.tree.elements == other.tree.elements
        }

        fn inspect(picture: bool) -> Result<Self> {
            let Some(mut bus) = Bus::open() else { return Ok(Self::default()) };
            let root = ("org.a11y.atspi.Registry".into(), "/org/a11y/atspi/accessible/root".into());
            let apps = ids(bus.one((&root, ACCESSIBLE, "GetChildren", vec![])));
            let post = ("org.freedesktop.DBus".into(), "/org/freedesktop/DBus".into());
            let owners = bus.ask(&apps.iter().map(|app| {
                (&post, "org.freedesktop.DBus", "GetConnectionUnixProcessID", vec![Value::String(app.0.clone())])
            }).collect::<Vec<_>>());
            if picture && owners.iter().any(|pid| pid.as_ref().and_then(number).is_none()) {
                return Ok(Self::default());
            }
            let others = apps.iter().zip(owners).filter_map(|(app, owner)| {
                let pid = number(owner.as_ref()?)? as u32;
                (pid != std::process::id()).then_some(app)
            });
            let children = bus.all(others, "GetChildren");
            if picture && children.iter().any(Option::is_none) { return Ok(Self::default()) }
            let tops: Vec<_> = children.into_iter().flat_map(ids).collect();
            let states = bus.all(&tops, "GetState");
            if picture && states.iter().any(Option::is_none) { return Ok(Self::default()) }
            let mut main = None;
            let mut others = Vec::new();
            let visible: Vec<_> = tops.into_iter().zip(states).filter_map(|(top, flags)| {
                let flags = bits(flags);
                let active = flags & state::ACTIVE != 0;
                (flags & state::SHOWING != 0 && (picture || active)).then_some((top, active))
            }).collect();
            let roles = bus.all(visible.iter().map(|(top, _)| top), "GetRole");
            if bus.late { return Ok(Self::default()) }
            for ((top, active), role) in visible.into_iter().zip(roles) {
                // GNOME Shell's stage stays ACTIVE while an app has the keyboard.
                // Only application frames, dialogs and alerts identify a foreground app.
                match role.as_ref().and_then(number) {
                    Some(2 | 16 | 23) if active => {
                        if main.replace(top).is_some() { return Ok(Self::default()) }
                    }
                    Some(2 | 16 | 23) => others.push(top),
                    None if picture => return Ok(Self::default()),
                    _ => {}
                }
            }
            let Some(top) = main else { return Ok(Self::default()) };
            // Background windows (including Plasma's desktop and panel) can
            // show passwords too. Bound the work and withhold on uncertainty.
            if others.len() > 16 { return Ok(Self::default()) }
            for other in &others {
                let Some((reader, _, _)) = Self::window(bus, other, true)? else { return Ok(Self::default()) };
                bus = reader.bus;
                bus.go_on();
            }
            let Some((mut reader, name, window)) = Self::window(bus, &top, picture)? else {
                return Ok(Self::default());
            };
            reader.bus.go_on();
            reader.fill(std::slice::from_ref(&top), &window, &[]);
            if reader.bus.late { return Ok(Self::default()) }
            let mut tree = SemanticTree { target_app: name, ..SemanticTree::default() };
            let mut ids = Vec::new();
            for found in reader.found.into_iter().filter(|f| f.told && f.spot.id.0 == top.0) {
                ids.push(found.spot.id);
                tree.elements.push(SemanticElement { bounds: Rect::default(), ..found.element });
            }
            count(&mut tree);
            Ok(Self { tree, ids, top: Some(top), others })
        }

        fn window(mut bus: Bus, top: &Id, picture: bool) -> Result<Option<(Reader, Option<String>, Rect)>> {
            let app = (top.0.clone(), "/org/a11y/atspi/accessible/root".to_string());
            let name = bus.one(get(&app, "Name")).as_ref().and_then(text);
            let kit = bus.one(property(&app, "org.a11y.atspi.Application", "ToolkitName"));
            let kit = kit.as_ref().and_then(text).unwrap_or_default();
            let gtk4 = kit == "GTK";
            let size = bus.one((top, COMPONENT, "GetExtents", vec![Value::Uint32(gtk4.into())]));
            let [x, y, w, h] = frame_of(size);
            if w <= 0 || h <= 0 || bus.late { return Ok(None) }
            let mut reader = Reader {
                bus, window: 0, active: true, gtk3: kit == "gtk", gtk4,
                browser: matches!(&kit[..], "Chromium" | "Gecko"), kit, is_twin: false,
                top: top.clone(), fit: Fit { from: [x.into(), y.into()], to: [0., 0.], scale: 1. },
                found: vec![], menu_open: false, parts: vec![], blank: 0, page: Page::Unread,
                blind: vec![], tips: vec![], small: vec![], last: 0,
            };
            let window = Rect { width: w as u32, height: h as u32, ..Rect::default() };
            if picture {
                let (secrets, unknown) = reader.secrets(std::slice::from_ref(top), &window, &[], IN_FRONT)?;
                if !secrets.is_empty() || !unknown.is_empty() { return Ok(None) }
            }
            Ok(Some((reader, name, window)))
        }

        pub(crate) fn require_focus(&self, reference: u32) -> Result<()> {
            let current = Self::read()?;
            let index = reference.wrapping_sub(1) as usize;
            if current.top != self.top || current.ids.get(index) != self.ids.get(index) ||
                !current.tree.find_ref(reference).is_some_and(|el| el.focused && !el.sensitive && el.enabled) {
                bail!("The field did not take focus. Nothing was typed.");
            }
            Ok(())
        }

        pub(crate) fn act(&self, reference: u32, focus: bool, check: impl FnOnce() -> Result<()>) -> Result<()> {
            let current = Self::read()?;
            let index = reference.wrapping_sub(1) as usize;
            let id = self.ids.get(index).context("This control is no longer available.")?;
            let element = self.tree.find_ref(reference).context("Unknown control.")?;
            if current.top != self.top || current.ids.get(index) != Some(id) ||
                current.tree.find_ref(reference) != Some(element) || !element.enabled || element.sensitive {
                bail!("The control changed or is protected. Try again.");
            }
            let mut bus = Bus::open().context("The accessibility service is unavailable.")?;
            check()?;
            let reply = if focus {
                bus.one((id, COMPONENT, "GrabFocus", vec![]))
            } else {
                bus.one((id, "org.a11y.atspi.Action", "DoAction", vec![Value::Int32(0)]))
            };
            if !matches!(reply, Some(Value::Bool(true))) {
                bail!("The app did not accept the action.");
            }
            Ok(())
        }
    }

    #[derive(PartialEq)]
    struct Mask {
        hidden: Vec<Rect>,
        // The exposed pieces must still belong to the same windows at the same positions.
        sources: Vec<Source>,
    }

    /// Takes a picture and finds out where it shows passwords. The fields can move or go meanwhile,
    /// so they are read before and after it, and it counts only if both times are the same. `picked`
    /// is the window that the person picked, and tells all windows of its app.
    pub(crate) fn picture(
        picked: Option<(u32, &dyn Fn() -> Vec<u32>)>,
        take: impl Fn(Option<&[Source]>) -> Result<Option<RawFrame>>,
    ) -> Result<Option<RawFrame>> {
        const TRIES: usize = 4;
        const LONGEST: Duration = Duration::from_secs(3);
        let started = Instant::now();
        let Some(screen) = Screen::open() else { return take(None) };
        let xwayland = picked.is_none() && screen.is_xwayland();
        let mut silent = HashSet::new();
        let mut inspect = || hidden(&screen, picked, &mut silent, xwayland);
        let mut before = inspect();
        let mut tries = 1;
        loop {
            let sources = xwayland.then(|| before.as_ref().map_or(&[][..], |mask| mask.sources.as_slice()));
            let Some(mut frame) = take(sources)? else { return Ok(None) };
            let after = inspect();
            match (before, &after) {
                (Ok(before), Ok(after)) if before == *after => {
                    (frame.sensitive_rects, frame.password_detection_uncertain) = (before.hidden, false);
                    return Ok(Some(frame));
                }
                (Err(_), Err(_)) => tries = TRIES,
                _ => {}
            }
            if tries == TRIES || started.elapsed() > LONGEST {
                frame.password_detection_uncertain = true;
                return Ok(Some(frame));
            }
            (before, tries) = (after, tries + 1);
        }
    }

    /// What a picture of the screen may not show: password fields, and what can be seen of each
    /// window that does not tell where it has some. An error: the one that the order is about did
    /// not answer in time. If it is not on the bus at all, `look` calls it a `SilentApp`, and the
    /// order goes on: Control asks before every step there.
    /// `silent` are those that did not tell the last time. They are not asked again.
    fn hidden(
        screen: &Screen,
        picked: Option<(u32, &dyn Fn() -> Vec<u32>)>,
        silent: &mut HashSet<u32>,
        xwayland: bool,
    ) -> Result<Mask> {
        let front = picked.map(|(window, _)| window).or_else(|| screen.front());
        let own = picked.map(|(_, own)| own());
        let layers = screen.layers(&screen.managed());
        if picked.is_some() && layers.iter().all(|layer| layer.client != front) {
            bail!("nobody knows where the window is");
        }
        let (mut hidden, mut asked, mut unknown_apps) = (Vec::new(), Vec::new(), Vec::new());
        for (i, layer) in layers.iter().enumerate() {
            // Of two in one frame, nobody knows which one can be seen.
            let covers = layers[i + 1..].iter().filter(|above| above.is_solid && above.outer != layer.outer);
            let seen = covers.flat_map(|above| &above.parts).fold(layer.parts.clone(), uncovered);
            if seen.is_empty() || own.as_ref().is_some_and(|own| layer.client.is_none_or(|window| !own.contains(&window))) {
                continue;
            }
            // This program cannot ask itself.
            if layer.pid == Some(std::process::id()) {
                hidden.extend(seen);
                continue;
            }
            match layer.client {
                None => unknown_apps.push((layer, seen)),
                Some(window) if !screen.is_of_the_desktop(window) => asked.push((i, window, seen)),
                _ => {}
            }
        }
        // A window that the window manager does not know belongs to an app that is asked, or nobody
        // knows what it shows.
        let is_asked = |layer: &Layer| layer.pid.is_some() && asked.iter().any(|(i, ..)| layers[*i].pid == layer.pid);
        unknown_apps.retain(|(layer, _)| layer.is_solid && !is_asked(layer) && !screen.is_only_read(layer.outer));
        hidden.extend(unknown_apps.into_iter().flat_map(|(_, seen)| seen));
        // An app that takes long does not hold up the others.
        let told: Vec<_> = std::thread::scope(|scope| {
            let ask = |window: u32, patience: Duration| {
                let screen = Screen::open().context("no screen to look at")?;
                let Some((mut reader, roots, place, popups)) = Reader::find(&screen, window, xwayland)? else { return Ok(None) };
                reader.secrets(&roots, &place, &popups, patience).map(|(fields, unknown)| Some((fields, unknown, popups, place)))
            };
            let start = |(_, window, _): &(usize, u32, Vec<Rect>)| {
                let (window, is_front) = (*window, Some(*window) == front);
                let patience = if is_front { IN_FRONT } else { LONG_PATIENCE };
                (is_front || !silent.contains(&window)).then(|| scope.spawn(move || ask(window, patience)))
            };
            let started: Vec<_> = asked.iter().map(start).collect();
            started.into_iter().map(|one| one.map(|one| one.join().unwrap_or_else(|_| bail!("the app could not be read")))).collect()
        });
        // A small window over two windows of an app is known if one of them knows it.
        let mut blind = HashMap::<Option<u32>, Vec<Rect>>::new();
        let mut sources = Vec::new();
        for ((i, window, seen), told) in asked.into_iter().zip(told) {
            let pid = layers[i].pid;
            match told {
                Some(Ok(Some((fields, mut unknown, popups, place)))) => {
                    // Use the very same client origin as the password check.
                    if xwayland && screen.client_on_screen(window) {
                        sources.extend(Source::checked(&layers, i, place, seen));
                    }
                    // A field on what the app opened over its window can lie above everything else.
                    let is_above = |field: &Rect| popups.iter().any(|popup| holds(popup, sight(field)));
                    let (above, fields): (Vec<_>, Vec<_>) = fields.into_iter().partition(is_above);
                    let covers = layers[i + 1..].iter().filter(|over| over.is_solid && over.outer != layers[i].outer);
                    hidden.extend(covers.flat_map(|over| &over.parts).fold(fields, uncovered));
                    hidden.extend(above);
                    // The menus of Qt are in no window of the app.
                    let menus = if unknown.is_empty() { Vec::new() } else { pid.map(|pid| screen.choices(pid)).unwrap_or_default() };
                    unknown.retain(|popup| !menus.contains(popup));
                    blind.entry(pid).and_modify(|known| known.retain(|popup| unknown.contains(popup))).or_insert(unknown);
                }
                Some(Err(why)) if Some(window) == front => return Err(why),
                _ => {
                    silent.insert(window);
                    hidden.extend(seen);
                    hidden.extend(pid.map(|pid| screen.popups(pid)).unwrap_or_default());
                }
            }
        }
        hidden.extend(blind.into_values().flatten());
        hidden.sort_by_key(|place| (place.y, place.x, place.width, place.height));
        hidden.dedup();
        Ok(Mask { hidden, sources })
    }

    fn count(tree: &mut SemanticTree) {
        tree.elements.iter_mut().zip(1..).for_each(|(element, ref_id)| element.ref_id = ref_id);
    }

    pub(crate) fn read(picked: Option<(u32, &[u32])>) -> Result<SemanticTree> {
        let Some(screen) = Screen::open() else { return Ok(SemanticTree::default()) };
        let front = picked.map(|(window, _)| window).or_else(|| screen.front());
        let (mut tree, reader) = seen(&screen, front, picked)?;
        let is_own = |window| screen.told(window, "_NET_WM_PID").first() == Some(&std::process::id());
        // As in `hidden`.
        tree.app_is_black = matches!(reader, Ok(None))
            && front.is_some_and(|window| !is_own(window) && !screen.is_of_the_desktop(window));
        // The windows after them stay: the next step may go to one of them.
        let buttons = tree.elements.iter().filter(|el| el.role != "window").count();
        let room = MOST_TOLD.saturating_sub(tree.elements.len() - buttons);
        tree.elements.drain(room.min(buttons)..buttons);
        count(&mut tree);
        Ok(tree)
    }

    /// The same, and exactly what is at these places, whichever window lies there. Without a
    /// place it is what has the keyboard. An error: nobody can tell right now, or `SilentApp`.
    pub(crate) fn look(places: &[(i32, i32)], picked: Option<(u32, &[u32])>) -> Result<SemanticTree> {
        let screen = Screen::open().context("no screen to look at")?;
        let front_window = picked.map(|(window, _)| window).or_else(|| screen.front());
        let (mut tree, mut front) = seen(&screen, front_window, picked)?;
        let program = |window: u32| screen.told(window, "_NET_WM_PID").first().copied();
        let front_app = front_window.and_then(program);
        // This program never asks itself what it shows. Any other one that does not tell is silent.
        let is_not_own = |window: Option<u32>| window.is_some_and(|window| program(window) != Some(std::process::id()));
        let mut is_silent = false;
        // What a step meets, by name. Without a place that is the one in front.
        let mut windows = if places.is_empty() { Vec::from_iter(front_window) } else { Vec::new() };
        let (mut met, mut on_enter) = (Vec::new(), Vec::new());
        for &(x, y) in places {
            let there = screen.window_at(x, y);
            let is_its_own = front_app.is_some() && there.and_then(program) == front_app;
            let is_small = is_its_own && there.is_some_and(|there| !screen.clients().contains(&there));
            // The one that the person picked comes to the front before the step.
            let is_covered = picked.is_some_and(|(_, own)| there.is_none_or(|there| !own.contains(&there)));
            let front = match &mut front {
                Ok(front) => front.as_mut(),
                Err(_) if is_its_own || is_covered => bail!(NOT_IN_TIME),
                Err(_) => None,
            };
            let here = |el: &SemanticElement| el.role != "window" && el.bounds.contains(x, y);
            windows.extend(if is_small || is_covered { front_window } else { there });
            // A tooltip goes when the mouse comes, so what is under it counts.
            let is_tip = |tip: &Rect| tip.contains(x, y);
            let is_tip = there.is_some_and(|there| screen.is_tooltip(there)) || front.as_ref().is_some_and(|front| front.tips.iter().any(is_tip));
            let is_gone = is_covered || is_small && is_tip;
            // Next to its window the click is for whatever lies there.
            let is_beside = || front_window.and_then(|window| screen.place(window)).is_none_or(|window| !window.contains(x, y));
            if is_gone && !is_covered && is_beside() {
                bail!(NOT_IN_TIME);
            }
            if front.is_none() && (is_small || is_covered || there == front_window) {
                is_silent |= is_not_own(front_window);
                continue;
            }
            if let Some(front) = front.as_ref().filter(|_| is_small && !is_gone) {
                let over = there.and_then(|there| screen.place(there)).and_then(|window| front.over(window, (x, y)));
                if over.is_none() && front.blind.iter().any(|popup| popup.contains(x, y)) {
                    bail!(NOT_IN_TIME);
                }
                tree.elements.retain(|el| !here(el));
                met.extend(over.map(|mut over| {
                    if !here(&over) {
                        over.bounds = Rect { x, y, width: 1, height: 1 };
                    }
                    over
                }));
                continue;
            }
            let exact = match front {
                Some(front) if there == Some(front.window) || is_gone => {
                    let exact = front.at((x, y))?;
                    on_enter.extend(front.on_enter(exact.as_ref()));
                    exact.into_iter().map(|(element, _)| element).collect()
                }
                _ => {
                    // The front one has nothing there that a click would reach.
                    tree.elements.retain(|el| !here(el));
                    let Some(mut other) = there.map_or(Ok(None), |window| Reader::open(&screen, window))? else {
                        is_silent |= is_not_own(there);
                        continue;
                    };
                    let exact = other.at((x, y))?;
                    on_enter.extend(other.on_enter(exact.as_ref()));
                    let listed = || other.elements().into_iter().filter(here).collect();
                    exact.map_or_else(listed, |(element, _)| vec![element])
                }
            };
            if !exact.is_empty() {
                tree.elements.retain(|el| !here(el));
                met.extend(exact);
            }
        }
        tree.elements.splice(0..0, met);
        if places.is_empty() {
            let mut front = front?;
            is_silent = front.is_none() && is_not_own(front_window);
            // While a menu is open, the keys go there.
            if let Some(front) = front.as_ref().filter(|front| front.active) {
                let menus = program(front.window).map(|app| screen.menus(app)).unwrap_or_default();
                let is_marked = front.menu_open && front.found.iter().any(|one| one.told && one.element.focused);
                if !is_marked && front.blind.iter().any(|popup| menus.contains(popup)) {
                    bail!(NOT_IN_TIME);
                }
            }
            if let Some(front) = front.as_mut().filter(|front| front.active) {
                let listed = front.found.iter().filter(|one| one.told && one.element.focused);
                let mut focused: Vec<_> = listed.map(|one| (one.element.clone(), one.states)).collect();
                // A tab may only be the open one.
                if focused.iter().all(|(element, _)| element.role == "tab") {
                    focused = front.focused()?;
                    tree.elements.splice(0..0, focused.iter().map(|(element, _)| element.clone()));
                }
                let on = focused.iter().find(|(element, _)| element.role != "tab").or(focused.first());
                on_enter.extend(front.on_enter(on));
            }
        }
        tree.elements.extend(on_enter);
        // Two windows of an app can ask the same question.
        let owner = |window| screen.told(window, "WM_TRANSIENT_FOR").first().and_then(|owner| screen.title(*owner));
        let name = |window| screen.title(window).unwrap_or_else(|| format!("window-{window}"));
        let named = windows.into_iter().flat_map(|window| [Some(name(window)), owner(window)]).flatten();
        let named = named.collect::<Vec<_>>().join(" | ");
        if is_silent {
            return Err(SilentApp(named).into());
        }
        tree.target_app = Some(named);
        count(&mut tree);
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: u64 = state::SHOWING | state::SENSITIVE;

    /// An app made up for a test: its elements with their parents. The first one is its window.
    #[derive(Default)]
    struct App(Vec<(usize, Node<usize>)>);

    impl App {
        fn window(frame: Frame) -> Self {
            Self(vec![(0, Node { kind: 23, states: HERE, frame, ..Node::default() })])
        }

        fn put(&mut self, parent: usize, kind: u32, name: &str, states: u64, frame: Frame) -> usize {
            let id = self.0.len();
            self.0.push((parent, Node { kind, states: HERE | states, name: name.into(), frame, is_in_window: false, inside: vec![] }));
            self.0[parent].1.inside.push(id);
            id
        }

        fn hide(&mut self, id: usize) {
            self.0[id].1.states &= !state::SHOWING;
        }

        fn walk(&self, popups: &[Rect], anchored: bool) -> Vec<Found<usize>> {
            self.walk_on(area(0, 0, 1000, 800), popups, anchored)
        }

        fn walk_on(&self, window: Rect, popups: &[Rect], anchored: bool) -> Vec<Found<usize>> {
            self.walk_all(window, popups, anchored).into_iter().filter(|one| one.told).collect()
        }

        /// Also what is not told to a model.
        fn walk_all(&self, window: Rect, popups: &[Rect], anchored: bool) -> Vec<Found<usize>> {
            let fit = Fit::new(self.0[0].1.frame, &[window]).unwrap();
            let root = Spot::top(&0, fit, sight(&window));
            let ask = |spots: &[Spot<usize>]| spots.iter().map(|spot| self.0[spot.id].1.clone()).collect();
            walk(vec![root], popups, anchored, false, false, ask).found
        }

        /// "role name", with a star when it has the keyboard.
        fn told(&self, popups: &[Rect]) -> Vec<String> {
            let line = |one: Found<usize>| {
                format!("{} {}{}", one.element.role, one.element.label, if one.element.focused { " *" } else { "" })
            };
            self.walk(popups, false).into_iter().map(line).collect()
        }
    }

    fn area(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    /// The window in front covers a part of the one behind it.
    #[test]
    fn only_what_can_be_seen_of_a_place_is_left_of_it() {
        let place = area(10, 10, 100, 50);
        let left = |cover: Rect| uncovered(vec![place], &cover);
        for beside in [area(110, 10, 50, 50), area(0, 60, 500, 9), area(-90, 0, 100, 99), area(20, 20, 0, 9), area(20, 20, 9, 0)] {
            assert_eq!(left(beside), [place], "{beside:?}");
        }
        assert_eq!(left(area(0, 0, 500, 500)), []);
        assert_eq!(left(area(60, 0, 500, 500)), [area(10, 10, 50, 50)]);
        assert_eq!(left(area(0, 0, 500, 30)), [area(10, 30, 100, 30)]);
        let hole = [area(10, 10, 100, 10), area(10, 40, 100, 20), area(10, 20, 20, 20), area(50, 20, 60, 20)];
        assert_eq!(left(area(30, 20, 20, 20)), hole);
    }

    const WINDOW: Frame = [0, 0, 1000, 800];
    const SOME: Frame = [100, 100, 80, 30];

    #[test]
    fn elements_have_the_role_names_that_the_safety_rules_know() {
        let mut app = App::window(WINDOW);
        for (kind, states, _) in ROLES {
            app.put(0, kind, "it", states, SOME);
        }
        let told: Vec<_> = app.told(&[]);
        assert_eq!(told, ROLES.map(|(_, _, role)| format!("{role} it")));
    }

    const ROLES: [(u32, u64, &str); 15] = [
        (kind::BUTTON, 0, "button"),
        (kind::TOGGLE_BUTTON, 0, "button"),
        (kind::MENU_BUTTON, 0, "button"),
        (kind::LINK, 0, "link"),
        (kind::ENTRY, 0, "field"),
        (kind::TEXT, state::EDITABLE, "field"),
        (kind::SPIN_BUTTON, 0, "field"),
        (kind::CHECK_BOX, 0, "checkbox"),
        (kind::SWITCH, 0, "checkbox"),
        (kind::RADIO_BUTTON, 0, "radio"),
        (kind::COMBO_BOX, 0, "combobox"),
        (kind::PAGE_TAB, 0, "tab"),
        (kind::MENU_ITEM, 0, "menuitem"),
        (kind::LIST_ITEM, 0, "listitem"),
        (kind::TREE_ITEM, 0, "listitem"),
    ];

    #[test]
    fn a_password_field_is_marked_and_tells_nothing_more() {
        let mut app = App::window(WINDOW);
        app.put(0, kind::PASSWORD, "hunter2", state::EDITABLE | state::FOCUSED, SOME);
        let field = &app.walk(&[], false)[0].element;
        assert!(field.sensitive && field.focused);
        assert_eq!((&field.role[..], &field.label[..], &field.value_preview), ("field", "Password field", &None));
    }

    #[test]
    fn what_cannot_be_seen_or_named_is_left_out() {
        let mut app = App::window(WINDOW);
        let hidden = app.put(0, kind::BUTTON, "Hidden", 0, SOME);
        app.hide(hidden);
        app.put(0, kind::BUTTON, " ", 0, SOME);
        app.put(0, kind::BUTTON, "Tiny", 0, [100, 100, 3, 3]);
        app.put(0, kind::BUTTON, "Outside", 0, [100, 900, 80, 30]);
        app.put(0, kind::TEXT, "Only words", 0, SOME);
        app.put(0, kind::LABEL, "Only words", 0, SOME);
        app.put(0, kind::ENTRY, "", 0, SOME);
        let list = app.put(0, kind::SCROLL_PANE, "", 0, [0, 0, 300, 200]);
        app.put(list, kind::BUTTON, "Scrolled away", 0, [0, 300, 80, 30]);
        app.put(list, kind::BUTTON, "Half", 0, [0, 180, 80, 40]);
        assert_eq!(app.told(&[]), ["field ", "button Half"]);
        // The middle of what can be seen is where the click goes.
        assert_eq!(app.walk(&[], false)[1].element.bounds, area(0, 180, 80, 20));
    }

    #[test]
    fn an_element_that_is_switched_off_says_so() {
        let mut app = App::window(WINDOW);
        let button = app.put(0, kind::BUTTON, "Send", 0, SOME);
        app.0[button].1.states &= !state::SENSITIVE;
        assert!(!app.walk(&[], false)[0].element.enabled);
    }

    #[test]
    fn the_words_of_a_button_and_the_text_in_a_field_are_not_told_again() {
        let mut app = App::window(WINDOW);
        for kind in [kind::BUTTON, kind::LINK, kind::ENTRY] {
            let outer = app.put(0, kind, "Save  the\nfile", 0, SOME);
            app.put(outer, kind::LINK, "secret", 0, SOME);
        }
        assert_eq!(app.told(&[]), ["button Save the file", "link Save the file", "field Save the file"]);
    }

    #[test]
    fn a_line_of_a_list_is_one_entry() {
        let mut app = App::window(WINDOW);
        let table = app.put(0, kind::TABLE, "", 0, [0, 0, 400, 300]);
        for (line, name) in ["letter.txt", "photo.png"].into_iter().enumerate() {
            let top = line as i32 * 30;
            // A column that nobody sees, for the order of the lines.
            app.put(table, kind::TABLE_CELL, "1", 0, [0, top, 0, 30]);
            app.put(table, kind::TABLE_CELL, "", 0, [0, top, 20, 30]);
            app.put(table, kind::TABLE_CELL, name, 0, [0, top, 200, 30]);
            app.put(table, kind::TABLE_CELL, "12 kB", 0, [200, top, 200, 30]);
        }
        let list = app.put(0, kind::LIST_BOX, "", 0, [0, 400, 400, 300]);
        let item = app.put(list, kind::LIST_ITEM, "", 0, [0, 400, 400, 30]);
        app.put(item, kind::LABEL, "Wi-Fi", 0, [0, 400, 200, 30]);
        app.put(item, kind::BUTTON, "Forget", 0, [200, 400, 200, 30]);
        assert_eq!(app.told(&[]), ["listitem letter.txt", "listitem photo.png", "listitem Wi-Fi", "button Forget"]);
    }

    fn with_a_menu(app: &mut App, bar: u32) -> [usize; 3] {
        app.put(0, kind::BUTTON, "Save", 0, SOME);
        app.put(0, kind::PASSWORD, "", 0, SOME);
        let bar = app.put(0, bar, "", 0, [0, 0, 1000, 20]);
        let file = app.put(bar, kind::MENU, "File", 0, [0, 0, 40, 20]);
        let open = app.put(file, kind::MENU_ITEM, "Open", 0, [0, 20, 100, 20]);
        [file, open, app.put(file, kind::MENU_ITEM, "Delete all", 0, [0, 40, 100, 20])]
    }

    #[test]
    fn the_entries_of_a_closed_menu_are_not_there() {
        let mut app = App::window(WINDOW);
        with_a_menu(&mut app, kind::MENU_BAR);
        assert_eq!(app.told(&[]), ["button Save", "field Password field", "menuitem File"]);
        // Nor does a tooltip somewhere else open it.
        assert_eq!(app.told(&[area(500, 500, 100, 20)]).len(), 3);
        // Some give it no size instead of hiding it.
        let choice = app.put(0, kind::COMBO_BOX, "Colour", 0, SOME);
        let list = app.put(choice, kind::LIST, "", 0, [100, 130, 0, 0]);
        app.put(list, kind::LIST_ITEM, "Red", 0, [100, 130, 80, 20]);
        assert_eq!(app.told(&[]).len(), 4);
    }

    #[test]
    fn while_a_menu_is_open_only_its_entries_and_password_fields_are_told() {
        let mut app = App::window(WINDOW);
        let [file, _, delete] = with_a_menu(&mut app, kind::MENU_BAR);
        let menu = [area(0, 20, 100, 40)];
        let told = |app: &App| app.told(&menu);
        assert_eq!(told(&app), ["field Password field", "menuitem File", "menuitem Open", "menuitem Delete all"]);
        // GTK only selects them, and the entry of the bar stays selected.
        app.0[file].1.states |= state::SELECTED;
        assert_eq!(told(&app)[1], "menuitem File");
        app.0[delete].1.states |= state::SELECTED;
        assert_eq!(told(&app)[1..], ["menuitem File", "menuitem Open", "menuitem Delete all *"]);
    }

    #[test]
    fn an_open_list_to_choose_from_hides_nothing() {
        let mut app = App::window(WINDOW);
        app.put(0, kind::BUTTON, "Save", 0, SOME);
        let choice = app.put(0, kind::COMBO_BOX, "Colour", 0, [0, 780, 80, 20]);
        let list = app.put(choice, kind::LIST, "", 0, [0, 800, 80, 40]);
        app.put(list, kind::LIST_ITEM, "Red", 0, [0, 800, 80, 20]);
        // It reaches over the edge of the window.
        assert_eq!(app.told(&[area(0, 800, 80, 40)]), ["button Save", "combobox Colour", "listitem Red"]);
    }

    #[test]
    fn a_menu_that_a_web_page_draws_hides_nothing() {
        let mut app = App::window(WINDOW);
        let page = app.put(0, kind::DOCUMENT_WEB, "", 0, WINDOW);
        app.put(page, kind::BUTTON, "Delete account", 0, SOME);
        let menu = app.put(page, kind::MENU, "", 0, [0, 0, 100, 40]);
        app.put(menu, kind::MENU_ITEM, "Inbox", 0, [0, 0, 100, 20]);
        let list = app.put(page, kind::LIST, "", 0, [0, 200, 100, 40]);
        app.put(list, kind::LIST_ITEM, "Only words", 0, [0, 200, 100, 20]);
        let told = ["button Delete account", "menuitem Inbox"];
        assert_eq!(app.told(&[]), told);
        // What a page calls selected does not have the keyboard.
        app.0[page + 3].1.states |= state::SELECTED;
        assert_eq!(app.told(&[]), told);
        // Not even while a tooltip of the browser lies over it.
        assert_eq!(app.told(&[area(0, 0, 100, 40)]), told);
    }

    /// Its entries float, so the list itself has no height.
    #[test]
    fn a_list_without_a_height_on_a_web_page_is_not_closed() {
        let mut app = App::window(WINDOW);
        let page = app.put(0, kind::DOCUMENT_WEB, "", 0, WINDOW);
        let list = app.put(page, kind::LIST, "", 0, [100, 100, 300, 0]);
        let item = app.put(list, kind::LIST_ITEM, "", 0, SOME);
        app.put(item, kind::BUTTON, "Delete account", 0, SOME);
        assert_eq!(app.told(&[]), ["button Delete account"]);
    }

    #[test]
    fn a_step_meets_the_outermost_thing_that_can_be_pressed() {
        let node = |kind, name: &str| Node::<()> { kind, states: HERE, name: name.into(), ..Node::default() };
        let met = |way: &[Node<()>]| {
            reached(way, Around::Window).map(|(i, element)| (i, format!("{} {}", element.role, element.label)))
        };
        let [window, page] = [node(23, "Mail"), node(kind::DOCUMENT_WEB, "Mail")];
        let delete = node(kind::BUTTON, "Delete account");
        let [words, bin] = ["Delete", "Bin"].map(|name| node(kind::LINK, name));
        assert_eq!(met(std::slice::from_ref(&window)), None);
        assert_eq!(met(&[window.clone(), delete.clone(), words.clone()]), Some((1, "button Delete account".into())));
        // It may do something of its own.
        assert_eq!(met(&[window.clone(), page, bin, delete.clone()]), Some((2, "link Bin (Delete account)".into())));
        // A button in an entry is pressed for itself, and so is an entry of a list that a box opened.
        let [list, entry] = [node(kind::LIST, ""), node(kind::LIST_ITEM, "Bob")];
        let choice = node(kind::COMBO_BOX, "People");
        let in_an_entry = [window.clone(), list.clone(), entry.clone(), delete.clone()];
        assert_eq!(met(&in_an_entry), Some((3, "button Delete account".into())));
        assert_eq!(met(&[window.clone(), choice, list, entry]), Some((3, "listitem Bob".into())));
        // Without a name of its own, a button is what is in it.
        let nameless = [window.clone(), node(kind::BUTTON, ""), delete.clone()];
        assert_eq!(met(&nameless), Some((2, "button Delete account".into())));
        // Whichever of them it is, a password stays one.
        for way in [[node(kind::PASSWORD, ""), delete.clone()], [delete, node(kind::PASSWORD, "")]] {
            let (_, element) = reached(&[std::slice::from_ref(&window), &way[..]].concat(), Around::Window).unwrap();
            assert!(element.sensitive && element.label == "Password field", "{element:?}");
        }
    }

    #[test]
    fn the_open_tab_is_not_what_has_the_keyboard() {
        let mut app = App::window(WINDOW);
        app.put(0, kind::PAGE_TAB, "Profile", state::FOCUSED, SOME);
        assert_eq!(app.told(&[]), ["tab Profile *"]);
        app.put(0, kind::BUTTON, "Delete account", state::FOCUSED, SOME);
        assert_eq!(app.told(&[]), ["tab Profile", "button Delete account *"]);
    }

    #[test]
    fn a_long_list_ends_but_an_open_menu_is_never_missed() {
        let mut app = App::window(WINDOW);
        for _ in 0..200 {
            app.put(0, kind::BUTTON, "Row", 0, SOME);
        }
        let deep = app.put(0, 39, "", 0, WINDOW);
        let bar = app.put(deep, kind::MENU_BAR, "", 0, [0, 0, 1000, 20]);
        let file = app.put(bar, kind::MENU, "File", 0, [0, 0, 40, 20]);
        app.put(file, kind::MENU_ITEM, "Delete all", 0, [0, 20, 100, 20]);
        assert!(app.told(&[]).iter().all(|line| line == "button Row"));
        assert_eq!(app.told(&[area(0, 20, 100, 20)]), ["menuitem File", "menuitem Delete all"]);
    }

    #[test]
    fn an_app_with_thousands_of_elements_is_not_read_to_the_end() {
        let mut app = App::window(WINDOW);
        for _ in 0..3 * MOST_VISITED {
            app.put(0, 39, "", 0, SOME);
        }
        let mut asked = 0;
        let window = area(0, 0, 1000, 800);
        let fit = Fit::new(WINDOW, &[window]).unwrap();
        let root = Spot::top(&0, fit, sight(&window));
        walk(vec![root], &[], false, false, false, |spots| {
            asked += spots.len();
            spots.iter().map(|spot| app.0[spot.id].1.clone()).collect()
        });
        assert_eq!(asked, MOST_VISITED);
    }

    #[test]
    fn places_are_pixels_of_the_screen_also_when_it_is_scaled() {
        let button = [10, 20, 30, 40];
        for (frame, window, pixels) in [
            ([0, 0, 500, 400], area(100, 60, 500, 400), [110.0, 80.0, 140.0, 120.0]),
            ([0, 0, 500, 400], area(100, 60, 1000, 800), [120.0, 100.0, 180.0, 180.0]),
            // One and a half, and the app rounds the size of its window.
            ([0, 0, 501, 401], area(100, 60, 750, 600), [115.0, 90.0, 160.0, 150.0]),
            // It may count from the corner of the screen as well.
            ([5, 5, 500, 400], area(10, 10, 1000, 800), [20.0, 40.0, 80.0, 120.0]),
        ] {
            let there = Fit::new(frame, &[window]).unwrap().pixels(button);
            let off = there.iter().zip(pixels).map(|(is, should)| (is - should).abs()).fold(0.0, f64::max);
            assert!(off <= 1.0, "{frame:?} on {window:?}: {there:?}");
        }
    }

    #[test]
    fn the_window_is_the_one_with_the_same_shape() {
        // Alone, with its frame, and without its shadow.
        let shapes = [area(100, 100, 600, 400), area(95, 70, 610, 435), area(126, 123, 548, 354)];
        for shape in shapes {
            let frame = [shape.x, shape.y, shape.width as i32, shape.height as i32];
            assert_eq!(Fit::new(frame, &shapes).unwrap().to, [f64::from(shape.x), f64::from(shape.y)]);
        }
        // Another window of the app. Nobody knows where that one is.
        assert_eq!(Fit::new([0, 0, 300, 400], &shapes), None);
        assert_eq!(Fit::new([0, 0, 0, 0], &shapes), None);
    }

    #[test]
    fn a_place_of_the_screen_is_found_again_in_the_app() {
        let fit = Fit { from: [0.0, 0.0], to: [100.0, 60.0], scale: 2.0 };
        assert_eq!([(100, 60), (101, 61), (102, 63), (99, 60)].map(|at| fit.place(at)), [(0, 0), (0, 0), (1, 1), (-1, 0)]);
    }

    #[test]
    fn libreoffice_forgets_the_menu_above_what_it_draws_itself() {
        let mut app = App::window(WINDOW);
        let below = app.put(0, 39, "", 0, [0, 25, 1000, 775]);
        let drawn = app.put(below, kind::ROOT_PANE, "", 0, [0, 0, 1000, 775]);
        // Its menu a second time, without a height.
        let bar = app.put(drawn, kind::MENU_BAR, "", 0, [0, 0, 1000, 0]);
        app.put(bar, kind::MENU, "File", 0, [0, 0, 40, 20]);
        app.put(drawn, kind::BUTTON, "Save", 0, [90, 10, 40, 30]);
        // In between, GTK draws again and is right.
        let side = app.put(drawn, 39, "", 0, [900, 100, 100, 600]);
        let right = app.put(side, 39, "", 0, [900, 125, 100, 600]);
        app.put(right, kind::BUTTON, "Properties", 0, [910, 125, 40, 30]);
        // In a small window it may need more room than there is.
        let low = app.put(drawn, 39, "", 0, [800, 100, 100, 200]);
        let right = app.put(low, 39, "", 0, [800, 125, 100, 600]);
        app.put(right, kind::BUTTON, "Styles", 0, [810, 125, 40, 30]);
        // And what is in it may be scrolled.
        let long = app.put(right, 39, "", 0, [800, 25, 100, 900]);
        app.put(long, kind::BUTTON, "Gallery", 0, [810, 225, 40, 30]);
        let found = app.walk(&[], false);
        let places: Vec<_> = found.iter().map(|one| (&one.element.label[..], one.element.bounds)).collect();
        let [save, properties] = [area(90, 35, 40, 30), area(910, 125, 40, 30)];
        let [styles, gallery] = [area(810, 125, 40, 30), area(810, 225, 40, 30)];
        assert_eq!(places, [("Save", save), ("Properties", properties), ("Styles", styles), ("Gallery", gallery)]);
        // What is scrolled away stays away, however large it is.
        let mut app = App::window(WINDOW);
        let below = app.put(0, 39, "", 0, [0, 25, 1000, 775]);
        let drawn = app.put(below, kind::ROOT_PANE, "", 0, [0, 0, 1000, 775]);
        let away = app.put(drawn, 39, "", 0, [0, -775, 1000, 775]);
        app.put(away, kind::BUTTON, "First page", 0, [10, -700, 80, 30]);
        // More than there is room for, but not where the window would have it.
        let low = app.put(drawn, 39, "", 0, [800, 100, 100, 200]);
        let long = app.put(low, 39, "", 0, [800, 60, 100, 600]);
        app.put(long, kind::BUTTON, "Gallery", 0, [810, 140, 40, 30]);
        let found = app.walk(&[], false);
        let places: Vec<_> = found.iter().map(|one| (&one.element.label[..], one.element.bounds)).collect();
        assert_eq!(places, [("Gallery", area(810, 165, 40, 30))]);
        // On a web page the next picture of a row has the same size and is really beside it.
        let mut app = App::window(WINDOW);
        let page = app.put(0, kind::DOCUMENT_WEB, "", 0, WINDOW);
        let row = app.put(page, 39, "", 0, [0, 0, 300, 200]);
        let next = app.put(row, 39, "", 0, [300, 0, 300, 200]);
        app.put(next, kind::BUTTON, "Buy", 0, [310, 10, 80, 30]);
        assert_eq!(app.walk(&[], false)[0].element.bounds, area(310, 10, 80, 30));
    }

    #[test]
    fn a_page_in_chromium_counts_in_pixels_when_the_window_does_not() {
        // The window at 60,40 in steps of one and a half pixels and of two, and Firefox, where
        // the page counts as the window does.
        for (scale, page, save, should) in [
            (1.5, [93, 282, 984, 395], [387, 292, 74, 34], area(387, 292, 74, 34)),
            (2.0, [104, 364, 1312, 526], [496, 373, 99, 44], area(496, 373, 99, 44)),
            (2.0, [52, 182, 656, 263], [248, 187, 50, 22], area(496, 374, 100, 44)),
        ] {
            let [left, top] = [60.0, 40.0].map(|at: f64| at / scale);
            let mut app = App::window([left as i32, top as i32, 700, 450]);
            let panel = [left as i32 + 22, top as i32 + 162, 656, 263];
            let panel = app.put(0, 39, "", 0, panel);
            let page = app.put(panel, kind::DOCUMENT_WEB, "", 0, page);
            app.put(page, kind::BUTTON, "Save", 0, save);
            let window = area(60, 40, (700.0 * scale) as u32, (450.0 * scale) as u32);
            let found = app.walk_on(window, &[], false);
            let [at] = [found[0].element.bounds];
            let off = [at.x - should.x, at.y - should.y, at.width as i32 - should.width as i32, at.height as i32 - should.height as i32];
            assert!(off.iter().all(|off| off.abs() <= 1), "{scale}: {at:?}");
        }
    }

    /// GTK 4: a menu is somewhere else than the app tells, and what is in a box lies further
    /// right and down.
    #[test]
    fn a_menu_of_gtk_4_lies_where_its_window_is() {
        let mut app = App::window(WINDOW);
        let file = app.put(0, kind::MENU_ITEM, "File", 0, [0, 0, 40, 20]);
        let menu = app.put(file, kind::MENU, "", 0, [-11, 18, 106, 120]);
        let inside = app.put(menu, 39, "", 0, [-8, 32, 100, 102]);
        for (name, top) in [("Paste", 32), ("Copy", 62), ("Delete", 92)] {
            app.put(inside, kind::MENU_ITEM, name, 0, [-8, top, 88, 30]);
        }
        let popup = area(300, 200, 106, 120);
        let found = app.walk(&[popup], true);
        let paste = found.iter().find(|one| one.element.label == "Paste").unwrap();
        // The space between the edge of the menu and its entries is left out.
        assert_eq!(paste.element.bounds, area(309, 220, 88, 30));
        assert_eq!(paste.spot.surface, menu);
        // Without a window of its own it is closed.
        assert!(app.walk(&[], true).iter().all(|one| one.element.label != "Paste"));
        // A tooltip as large as a button does not move the button.
        app.put(0, kind::BUTTON, "Delete account", 0, SOME);
        let found = app.walk(&[area(500, 500, 80, 30)], true);
        assert_eq!(found.last().unwrap().element.bounds, area(100, 100, 80, 30));
    }

    /// GTK 4 counts what is in a box from the inside of its edge, but tells the place as if it
    /// were counted from the outside. These are the numbers of a real window: a box with a space of
    /// 13, in it a row with a space of 7.
    #[test]
    fn the_space_that_gtk_4_leaves_out_is_found_again() {
        let mut app = App::window([0, 0, 560, 420]);
        let outer = app.put(0, 39, "", 0, [0, 60, 560, 164]);
        let row = app.put(outer, 39, "", 0, [0, 60, 534, 48]);
        app.put(row, kind::BUTTON, "One", 0, [0, 60, 62, 34]);
        app.put(row, kind::BUTTON, "Two", 0, [68, 60, 59, 34]);
        app.put(outer, kind::BUTTON, "Four", 0, [0, 112, 534, 34]);
        // A space that belongs to the button is told.
        let last = app.put(outer, 39, "", 0, [0, 150, 534, 48]);
        app.put(last, kind::BUTTON, "Six", 0, [9, 150, 502, 34]);
        let window = area(300, 200, 560, 420);
        let places = |app: &App, anchored| -> Vec<_> {
            app.walk_on(window, &[], anchored).iter().map(|one| one.element.bounds).collect()
        };
        let right = [area(313, 325, 534, 34), area(320, 280, 62, 34), area(388, 280, 59, 34), area(329, 370, 502, 34)];
        assert_eq!(places(&app, true), right);
        // The others count right.
        assert_eq!(places(&app, false)[1], area(300, 260, 62, 34));
    }

    /// The space of a row whose buttons do not reach its end cannot be told from the room that is
    /// left. The one above and below is likely, but a button may be further on as well.
    #[test]
    fn where_a_place_is_not_certain_it_says_so() {
        for (outer, inner, likely, doubt) in [
            // Everywhere the same.
            ([100, 100], [80, 80], [10.0, 10.0], [[0.0, 0.0], [0.0, 0.0]]),
            ([500, 48], [200, 34], [7.0, 7.0], [[0.0, 12.0], [0.0, 0.0]]),
            // Beside the buttons of a title bar there is a little space, or it is only room.
            ([500, 40], [488, 40], [6.0, 0.0], [[-6.0, 0.0], [0.0, 0.0]]),
            ([500, 40], [480, 40], [10.0, 0.0], [[-10.0, 0.0], [0.0, 0.0]]),
            ([500, 40], [470, 40], [0.0, 0.0], [[0.0, 12.0], [0.0, 0.0]]),
            // Nothing says how much it is.
            ([500, 400], [200, 100], [0.0, 0.0], [[0.0, 12.0], [0.0, 12.0]]),
        ] {
            let space = Space::of([10, 20, outer[0], outer[1]], &[[10, 20, inner[0], inner[1]]]);
            assert_eq!((space.likely, space.doubt), (likely, doubt), "{outer:?} {inner:?}");
        }
        // One in the middle tells how large the box is inside. One that reaches over its edge tells nothing.
        assert_eq!(Space::of([0, 0, 120, 60], &[[40, 0, 20, 40]]).likely, [10.0, 10.0]);
        let over = [[0, 0, 100, 40], [0, -30, 100, 20], [0, 0, 700, 20]];
        assert_eq!(Space::of([0, 0, 120, 60], &over).likely, [10.0, 10.0]);
        assert_eq!(Space::of([0, 0, 120, 60], &[]), Space::default());
        // Buttons at the right end: the room before them is no space, the one after them is.
        assert_eq!(Space::of([0, 0, 300, 50], &[[116, 0, 80, 26], [200, 0, 76, 26]]).likely, [12.0, 12.0]);
        // It has no size, so nothing is in it.
        assert_eq!(Space::of([0; 4], &[[70, 90, 0, 0]]), Space::default());
        // A page of a stack tells the place of what is in it, which then counts it once more.
        assert_eq!(Space::of([10, 70, 120, 60], &[[20, 90, 120, 60]]).likely, [-10.0, -20.0]);
    }

    /// The numbers grow with the screen, what is hidden takes no room, and a window has no space.
    #[test]
    fn the_space_in_gtk_4_counts_in_steps_of_the_app() {
        let mut app = App::window([0, 0, 500, 400]);
        let row = app.put(0, 39, "", 0, [0, 100, 500, 48]);
        app.put(row, kind::BUTTON, "Save", 0, [0, 100, 486, 34]);
        let hidden = app.put(row, kind::BUTTON, "Hidden", 0, [0, 100, 500, 48]);
        app.hide(hidden);
        let found = app.walk(&[], true);
        assert_eq!(found[0].element.bounds, area(14, 214, 972, 68));
        assert!(!found[0].is_in_doubt());
        let mut app = App::window([0, 0, 500, 400]);
        app.put(0, kind::BUTTON, "Save", 0, [0, 0, 480, 380]);
        assert_eq!(app.walk(&[], true)[0].element.bounds, area(0, 0, 960, 760));
    }

    /// Without them nobody would know what lies further down, not even where a click there goes.
    #[test]
    fn all_boxes_of_gtk_4_are_known() {
        let mut app = App::window(WINDOW);
        for _ in 0..70 {
            app.put(0, kind::BUTTON, "Row", 0, SOME);
        }
        let deep = app.put(0, 39, "", 0, [0, 200, 300, 60]);
        let deep = app.put(deep, 39, "", 0, [0, 200, 280, 40]);
        app.put(deep, kind::BUTTON, "Delete", 0, [0, 200, 280, 40]);
        for (anchored, is_known) in [(true, true), (false, false)] {
            assert_eq!(app.walk(&[], anchored).iter().any(|one| one.element.label == "Delete"), is_known, "{anchored}");
        }
    }

    /// A step there may press either, so the question has to name both.
    #[test]
    fn a_place_in_doubt_grows_by_that() {
        let mut app = App::window([0, 0, 500, 400]);
        let row = app.put(0, 39, "", 0, [0, 100, 500, 48]);
        app.put(row, kind::BUTTON, "Save", 0, [0, 100, 100, 34]);
        let found = app.walk(&[], true);
        assert_eq!((found[0].element.bounds, found[0].spot.doubt[0]), (area(14, 214, 200, 68), [0.0, 24.0]));
        for (x, may, is) in [(100, true, true), (230, true, false), (240, false, false)] {
            assert_eq!((found[0].may_be_at((x, 240)), found[0].is_at((x, 240))), (may, is), "{x}");
        }
        // What is on a small window counts from there.
        let panel = app.put(row, 39, "", 0, [0, 0, 80, 60]);
        app.put(panel, kind::BUTTON, "Delete", 0, [0, 0, 70, 50]);
        let found = app.walk(&[area(600, 300, 160, 120)], true);
        let delete = found.iter().find(|one| one.element.label == "Delete").unwrap();
        assert_eq!((delete.element.bounds, delete.is_in_doubt()), (area(610, 310, 140, 100), false));
        assert!(delete.spot.over);
    }

    /// GTK 3 tells the entries of a drop-down in the box that opens it, and in a window beside that.
    #[test]
    fn what_is_told_twice_is_there_once() {
        let mut app = App::window(WINDOW);
        let choice = app.put(0, kind::COMBO_BOX, "Keep", 0, SOME);
        let menu = app.put(choice, kind::MENU, "", 0, [100, 130, 200, 60]);
        app.put(menu, kind::MENU_ITEM, "Delete", 0, [100, 130, 200, 30]);
        app.0[0].1.inside.push(menu);
        assert_eq!(app.told(&[area(100, 130, 200, 60)]), ["menuitem Delete"]);
    }

    /// Something else that the app put into its menu, for example a list with buttons.
    #[test]
    fn what_is_on_an_open_menu_beside_its_entries_stays_known() {
        let mut app = App::window(WINDOW);
        let menu = app.put(0, kind::MENU, "", 0, [100, 100, 200, 100]);
        app.put(menu, kind::MENU_ITEM, "Open", 0, [100, 100, 200, 30]);
        let list = app.put(menu, kind::LIST, "", 0, [100, 130, 200, 70]);
        app.put(list, kind::BUTTON, "Delete", 0, [100, 130, 200, 30]);
        app.put(0, kind::BUTTON, "Save", 0, [500, 500, 80, 30]);
        let found = app.walk_all(area(0, 0, 1000, 800), &[area(100, 100, 200, 100)], false);
        let known: Vec<_> = found.iter().map(|one| (&one.element.label[..], one.told)).collect();
        assert_eq!(known, [("Open", true), ("Delete", false)]);
    }

    #[test]
    fn what_is_covered_in_gtk_4_is_left_out() {
        let mut app = App::window(WINDOW);
        let there = app.put(0, kind::BUTTON, "Save", 0, SOME);
        app.put(0, kind::BUTTON, "Covered", 0, [500, 500, 80, 30]);
        app.put(0, kind::PASSWORD, "", 0, [600, 600, 80, 30]);
        app.put(0, kind::BUTTON, "With the keyboard", state::FOCUSED, [700, 700, 80, 30]);
        let hit = |places: &[(usize, (i32, i32))]| -> Vec<Option<Vec<usize>>> {
            let at = |(window, place): &(usize, (i32, i32))| {
                assert_eq!(*window, 0);
                // The text of the button.
                Some(if *place == (140, 115) { vec![99, there, 0] } else { vec![0] })
            };
            places.iter().map(at).collect()
        };
        let mut found = app.walk(&[], true);
        uncover(&mut found, &0, hit);
        let names: Vec<_> = found.iter().map(|one| &one.element.label[..]).collect();
        // The keys reach the others all the same.
        assert_eq!(names, ["Save", "Password field", "With the keyboard"]);
        // An app that stops answering keeps its buttons: there is something to ask about.
        let mut found = app.walk(&[], true);
        uncover(&mut found, &0, |places| vec![None; places.len()]);
        assert_eq!(found.len(), 4);
        // A small window lies over all of that.
        let menu = app.put(0, kind::MENU, "", 0, [0, 0, 200, 60]);
        app.put(menu, kind::MENU_ITEM, "Open", 0, [0, 0, 200, 60]);
        let mut found = app.walk(&[area(100, 100, 200, 60)], true);
        uncover(&mut found, &0, |places| vec![Some(vec![0]); places.len()]);
        assert!(found.iter().any(|one| one.element.label == "Open"));
    }
}
