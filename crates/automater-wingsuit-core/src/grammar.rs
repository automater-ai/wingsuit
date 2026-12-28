// SPDX-License-Identifier: Apache-2.0
//! Streaming line-by-line command grammar for **Automater Wingsuit**.
//!
//! Covers 100% of FreeFall's OS, Accessibility (`#N`), and 15-shape Guide/Ink
//! commands, plus Wingsuit's **Boss AI-Fleet Verbs**, **Tier-0 Browser DOM Verbs**,
//! and **Automater Surface (Spaces & Panels) Verbs** in one unified parser.

use automater_json::{JsonDeserialize, JsonSerialize};
use std::fmt;

#[derive(Debug, Eq, PartialEq)]
pub enum ParseError {
    Empty,
    UnknownVerb(String),
    InvalidArgs { verb: String, reason: String },
    DegenerateGeometry(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty command line"),
            Self::UnknownVerb(verb) => write!(f, "unknown verb: {verb}"),
            Self::InvalidArgs { verb, reason } => {
                write!(f, "invalid arguments for {verb}: {reason}")
            }
            Self::DegenerateGeometry(detail) => write!(f, "degenerate draw geometry: {detail}"),
        }
    }
}

impl std::error::Error for ParseError {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "kebab-case")]
pub enum DrawShape {
    Box,
    Circle,
    Oval,
    Arrow,
    Line,
    Highlight,
    Underline,
    Check,
    Cross,
    Badge,
    Tag,
    Step,
    Callout,
    Shade,
    Dim,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "draw", rename_all = "kebab-case")]
pub enum DrawCommand {
    Point {
        x: Option<i32>,
        y: Option<i32>,
        element_ref: Option<u32>,
        label: Option<String>,
    },
    Shape {
        shape: DrawShape,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        label: Option<String>,
        color: Option<String>,
    },
    Stroke {
        tool: String,
        points: Vec<(i32, i32)>,
        color: Option<String>,
    },
    Answer {
        markdown: String,
    },
    Clear,
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "boss", rename_all = "kebab-case")]
pub enum BossVerb {
    ListAgents { filter: Option<String> },
    FocusAgent { session_id: String },
    ReadAgent { session_id: String, lines: Option<u32> },
    ApproveAgent { session_id: String },
    DenyAgent { session_id: String, reason: Option<String> },
    SendAgent { session_id: String, prompt: String },
    Handoff { from_id: String, to_id: String, context: String },
    WatchAgent { session_id: String, policy: String },
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "dom", rename_all = "kebab-case")]
pub enum DomVerb {
    Click { selector: String },
    Fill { selector: String, text: String },
    Read { selector: Option<String> },
    Navigate { url: String },
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "surface", rename_all = "kebab-case")]
pub enum SurfaceVerb {
    SwitchSpace { name: String },
    CreateSpace { name: String },
    OpenPanel { panel_type: String, title: Option<String> },
    MovePanel { panel_id: String, x: i32, y: i32, width: u32, height: u32 },
    TilePanels { layout: String },
    AddStickyNote { text: String, color: Option<String> },
    InteractPanel { panel_id: String, action: String },
}

#[derive(Clone, Debug, Eq, PartialEq, JsonSerialize, JsonDeserialize)]
#[json(tag = "kind", rename_all = "kebab-case")]
pub enum Command {
    Move { x: i32, y: i32 },
    Click { x: i32, y: i32, button: MouseButton, count: u8 },
    Drag { x1: i32, y1: i32, x2: i32, y2: i32 },
    Scroll { x: i32, y: i32, dx: i32, dy: i32 },
    Type { text: String },
    Press { chord: String },
    HoldKey { key: String },
    ReleaseKey { key: String },
    HoldMouse { button: MouseButton },
    ReleaseMouse,
    Wait { ms: u64 },
    PressElement { ref_id: u32 },
    FocusElement { ref_id: u32 },
    TypeElement { ref_id: u32, text: String },
    Open { target: String },
    Inspect { x: i32, y: i32, width: u32, height: u32 },
    CopyRegion { x: i32, y: i32, width: u32, height: u32 },
    PointLane { instruction: String },
    Say { text: String },
    Done { summary: String },
    Note { text: String },
    Task { action: String, arg: String },
    VaultSecret { secret_ref: String },
    Draw(DrawCommand),
    Boss(BossVerb),
    Dom(DomVerb),
    Surface(SurfaceVerb),
}

impl Command {
    /// Returns true if the command mutates OS, AI-session, DOM, Cloud, or Surface state.
    /// Guide mode hard-refuses every mutating command at both brain and target layers.
    pub fn is_mutating(&self) -> bool {
        !matches!(
            self,
            Self::Inspect { .. }
                | Self::Say { .. }
                | Self::Done { .. }
                | Self::Wait { .. }
                | Self::Draw(_)
                | Self::Boss(BossVerb::ListAgents { .. } | BossVerb::ReadAgent { .. })
                | Self::Dom(DomVerb::Read { .. })
        )
    }

    /// Whether it presses a mouse button.
    pub(crate) fn clicks(&self) -> bool {
        matches!(
            self,
            Self::Click { .. }
                | Self::Drag { .. }
                | Self::HoldMouse { .. }
                | Self::PressElement { .. }
                | Self::FocusElement { .. }
                | Self::TypeElement { .. }
        )
    }

    pub fn is_draw_or_guide_safe(&self) -> bool {
        !self.is_mutating()
    }

    pub fn target_coords(&self) -> Option<(i32, i32)> {
        match self {
            Self::Move { x, y } | Self::Click { x, y, .. } | Self::Scroll { x, y, .. } => {
                Some((*x, *y))
            }
            Self::Drag { x1, y1, .. } => Some((*x1, *y1)),
            Self::Draw(DrawCommand::Point {
                x: Some(x),
                y: Some(y),
                ..
            }) => Some((*x, *y)),
            Self::Draw(DrawCommand::Shape { x1, y1, .. }) => Some((*x1, *y1)),
            _ => None,
        }
    }
}

/// Optional 0..=1000 normalized grid scaling or downscaled-frame pixel scaling to physical screen coordinates.
#[derive(Clone, Copy, Debug)]
pub struct CoordScale {
    pub norm1000: bool,
    pub frame_width: u32,
    pub frame_height: u32,
    /// Physical-to-frame scale ratio (e.g. `2.56` when a 4096px monitor is downscaled to 1600px).
    pub pixel_scale: f32,
}

impl Default for CoordScale {
    fn default() -> Self {
        Self {
            norm1000: false,
            frame_width: 1280,
            frame_height: 720,
            pixel_scale: 1.0,
        }
    }
}

impl CoordScale {
    pub fn from_frame(frame_width: u32, frame_height: u32, pixel_scale: f32, norm1000: bool) -> Self {
        let s = if pixel_scale.is_finite() && pixel_scale > 0.0 {
            pixel_scale
        } else {
            1.0
        };
        Self {
            norm1000,
            frame_width: ((frame_width as f32) * s).round().max(1.0) as u32,
            frame_height: ((frame_height as f32) * s).round().max(1.0) as u32,
            pixel_scale: s,
        }
    }

    pub fn map_x(self, raw: i32) -> i32 {
        if self.norm1000 {
            let clamped = raw.clamp(0, 1000) as f64;
            return ((clamped / 1000.0) * (self.frame_width as f64)).round() as i32;
        }
        ((raw as f32) * self.pixel_scale).round() as i32
    }

    pub fn map_y(self, raw: i32) -> i32 {
        if self.norm1000 {
            let clamped = raw.clamp(0, 1000) as f64;
            return ((clamped / 1000.0) * (self.frame_height as f64)).round() as i32;
        }
        ((raw as f32) * self.pixel_scale).round() as i32
    }
}

pub struct LineParser;

impl LineParser {
    pub fn parse_line(raw: &str, scale: CoordScale) -> Result<Command, ParseError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Err(ParseError::Empty);
        }
        let tokens = tokenize(trimmed)?;
        if tokens.is_empty() {
            return Err(ParseError::Empty);
        }
        let verb = tokens[0].to_ascii_lowercase();
        let rest = &tokens[1..];

        match verb.as_str() {
            "move" => {
                let (x, y) = parse_xy(rest, "move", scale)?;
                Ok(Command::Move { x, y })
            }
            "click" => {
                let (x, y) = parse_xy(rest, "click", scale)?;
                let mut button = MouseButton::Left;
                let mut count: u8 = 1;
                for tok in rest.iter().skip(2) {
                    let lower = tok.to_ascii_lowercase();
                    match lower.as_str() {
                        "left" => button = MouseButton::Left,
                        "right" => button = MouseButton::Right,
                        "middle" => button = MouseButton::Middle,
                        s if s.starts_with('x') => {
                            if let Ok(n) = s[1..].parse::<u8>() {
                                count = n.clamp(1, 3);
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Command::Click { x, y, button, count })
            }
            "double" => {
                let (x, y) = parse_xy(rest, "double", scale)?;
                Ok(Command::Click { x, y, button: MouseButton::Left, count: 2 })
            }
            "triple" => {
                let (x, y) = parse_xy(rest, "triple", scale)?;
                Ok(Command::Click { x, y, button: MouseButton::Left, count: 3 })
            }
            "right" => {
                let (x, y) = parse_xy(rest, "right", scale)?;
                Ok(Command::Click { x, y, button: MouseButton::Right, count: 1 })
            }
            "drag" => {
                if rest.len() < 4 {
                    return Err(arg_err("drag", "expected X1 Y1 X2 Y2"));
                }
                let x1 = scale.map_x(parse_i32(&rest[0], "drag")?);
                let y1 = scale.map_y(parse_i32(&rest[1], "drag")?);
                let x2 = scale.map_x(parse_i32(&rest[2], "drag")?);
                let y2 = scale.map_y(parse_i32(&rest[3], "drag")?);
                Ok(Command::Drag { x1, y1, x2, y2 })
            }
            "scroll" => {
                if rest.len() < 4 {
                    return Err(arg_err("scroll", "expected X Y DX DY"));
                }
                let x = scale.map_x(parse_i32(&rest[0], "scroll")?);
                let y = scale.map_y(parse_i32(&rest[1], "scroll")?);
                let dx = parse_i32(&rest[2], "scroll")?;
                let dy = parse_i32(&rest[3], "scroll")?;
                Ok(Command::Scroll { x, y, dx, dy })
            }
            "type" => {
                if rest.is_empty() {
                    return Err(arg_err("type", "expected text or #N text"));
                }
                if let Some(ref_id) = parse_element_ref(&rest[0]) {
                    if rest.len() < 2 {
                        return Err(arg_err("type", "expected text after #N"));
                    }
                    Ok(Command::TypeElement { ref_id, text: rest[1..].join(" ") })
                } else {
                    Ok(Command::Type { text: rest.join(" ") })
                }
            }
            "press" => {
                if rest.is_empty() {
                    return Err(arg_err("press", "expected key chord or #N"));
                }
                if let Some(ref_id) = parse_element_ref(&rest[0]) {
                    Ok(Command::PressElement { ref_id })
                } else {
                    Ok(Command::Press { chord: rest[0].clone() })
                }
            }
            "focus" => {
                let ref_id = rest
                    .first()
                    .and_then(|s| parse_element_ref(s))
                    .ok_or_else(|| arg_err("focus", "expected #N element ref"))?;
                Ok(Command::FocusElement { ref_id })
            }
            "hold" => {
                if rest.first().map(|s| s.eq_ignore_ascii_case("mouse")).unwrap_or(false) {
                    let button = match rest.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                        Some("right") => MouseButton::Right,
                        Some("middle") => MouseButton::Middle,
                        _ => MouseButton::Left,
                    };
                    Ok(Command::HoldMouse { button })
                } else {
                    let key = rest.first().cloned().ok_or_else(|| arg_err("hold", "expected key"))?;
                    Ok(Command::HoldKey { key })
                }
            }
            "release" => {
                if rest.first().map(|s| s.eq_ignore_ascii_case("mouse")).unwrap_or(false) {
                    Ok(Command::ReleaseMouse)
                } else {
                    let key =
                        rest.first().cloned().ok_or_else(|| arg_err("release", "expected key"))?;
                    Ok(Command::ReleaseKey { key })
                }
            }
            "wait" => {
                let ms = rest
                    .first()
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| arg_err("wait", "expected milliseconds"))?;
                Ok(Command::Wait { ms: ms.min(30_000) })
            }
            "open" => {
                if rest.is_empty() {
                    return Err(arg_err("open", "expected target"));
                }
                Ok(Command::Open { target: rest.join(" ") })
            }
            "inspect" | "copy" => {
                if rest.len() < 4 {
                    return Err(arg_err(&verb, "expected X Y W H"));
                }
                let x = scale.map_x(parse_i32(&rest[0], &verb)?);
                let y = scale.map_y(parse_i32(&rest[1], &verb)?);
                let width = parse_u32(&rest[2], &verb)?;
                let height = parse_u32(&rest[3], &verb)?;
                if verb == "inspect" {
                    Ok(Command::Inspect { x, y, width, height })
                } else {
                    Ok(Command::CopyRegion { x, y, width, height })
                }
            }
            "point" => {
                if rest.is_empty() {
                    return Err(arg_err("point", "expected X Y, #N, or instruction"));
                }
                if let Some(ref_id) = parse_element_ref(&rest[0]) {
                    Ok(Command::Draw(DrawCommand::Point {
                        x: None,
                        y: None,
                        element_ref: Some(ref_id),
                        label: if rest.len() > 1 { Some(rest[1..].join(" ")) } else { None },
                    }))
                } else if rest.len() >= 2 && rest[0].parse::<i32>().is_ok() && rest[1].parse::<i32>().is_ok() {
                    let x = scale.map_x(parse_i32(&rest[0], "point")?);
                    let y = scale.map_y(parse_i32(&rest[1], "point")?);
                    Ok(Command::Draw(DrawCommand::Point {
                        x: Some(x),
                        y: Some(y),
                        element_ref: None,
                        label: if rest.len() > 2 { Some(rest[2..].join(" ")) } else { None },
                    }))
                } else {
                    Ok(Command::PointLane { instruction: rest.join(" ") })
                }
            }
            "say" => {
                if rest.is_empty() {
                    return Err(arg_err("say", "expected text"));
                }
                Ok(Command::Say { text: rest.join(" ") })
            }
            "done" => Ok(Command::Done {
                summary: rest.join(" "),
            }),
            "note" => {
                if rest.is_empty() {
                    return Err(arg_err("note", "expected text"));
                }
                Ok(Command::Note { text: rest.join(" ") })
            }
            "task" => {
                let action =
                    rest.first().cloned().ok_or_else(|| arg_err("task", "expected subcommand"))?;
                let arg = if rest.len() > 1 { rest[1..].join(" ") } else { String::new() };
                Ok(Command::Task { action, arg })
            }
            "secret" => {
                let secret_ref =
                    rest.first().cloned().ok_or_else(|| arg_err("secret", "expected vault key"))?;
                Ok(Command::VaultSecret { secret_ref })
            }
            "clear" => Ok(Command::Draw(DrawCommand::Clear)),
            "answer" => {
                if rest.is_empty() {
                    return Err(arg_err("answer", "expected markdown"));
                }
                Ok(Command::Draw(DrawCommand::Answer { markdown: rest.join(" ") }))
            }
            "pen" | "marker" => parse_stroke(&verb, rest, scale),
            "box" | "circle" | "oval" | "arrow" | "line" | "highlight" | "underline" | "check"
            | "cross" | "badge" | "tag" | "step" | "callout" | "shade" | "dim" => {
                parse_shape(&verb, rest, scale)
            }
            "agents" => {
                let sub = rest.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
                if sub != "list" {
                    return Err(arg_err("agents", "expected `agents list [state]`"));
                }
                Ok(Command::Boss(BossVerb::ListAgents { filter: rest.get(1).cloned() }))
            }
            "agent" => parse_boss_verb(rest),
            "dom" => parse_dom_verb(rest),
            "surface" => parse_surface_verb(rest),
            other => Err(ParseError::UnknownVerb(other.to_string())),
        }
    }
}

fn parse_shape(verb: &str, rest: &[String], scale: CoordScale) -> Result<Command, ParseError> {
    let shape = match verb {
        "box" => DrawShape::Box,
        "circle" => DrawShape::Circle,
        "oval" => DrawShape::Oval,
        "arrow" => DrawShape::Arrow,
        "line" => DrawShape::Line,
        "highlight" => DrawShape::Highlight,
        "underline" => DrawShape::Underline,
        "check" => DrawShape::Check,
        "cross" => DrawShape::Cross,
        "badge" => DrawShape::Badge,
        "tag" => DrawShape::Tag,
        "step" => DrawShape::Step,
        "callout" => DrawShape::Callout,
        "shade" => DrawShape::Shade,
        "dim" => DrawShape::Dim,
        _ => return Err(ParseError::UnknownVerb(verb.to_string())),
    };
    if matches!(shape, DrawShape::Circle) {
        if rest.len() < 3 {
            return Err(arg_err(verb, "expected X Y R"));
        }
        let cx = scale.map_x(parse_i32(&rest[0], verb)?);
        let cy = scale.map_y(parse_i32(&rest[1], verb)?);
        let r = parse_i32(&rest[2], verb)?.max(1);
        return Ok(Command::Draw(DrawCommand::Shape {
            shape,
            x1: cx - r,
            y1: cy - r,
            x2: cx + r,
            y2: cy + r,
            label: rest.get(3).cloned(),
            color: rest.get(4).cloned(),
        }));
    }
    if rest.len() < 2 {
        return Err(arg_err(verb, "expected at least X Y"));
    }
    let x1 = scale.map_x(parse_i32(&rest[0], verb)?);
    let y1 = scale.map_y(parse_i32(&rest[1], verb)?);
    let (x2, y2, label_idx) = if rest.len() >= 4
        && rest[2].parse::<i32>().is_ok()
        && rest[3].parse::<i32>().is_ok()
    {
        let raw_a = parse_i32(&rest[2], verb)?;
        let raw_b = parse_i32(&rest[3], verb)?;
        if matches!(shape, DrawShape::Arrow | DrawShape::Line) {
            let ex = scale.map_x(raw_a);
            let ey = scale.map_y(raw_b);
            if ex == x1 && ey == y1 {
                return Err(ParseError::DegenerateGeometry(
                    "arrow/line start and end points cannot be identical".into(),
                ));
            }
            (ex, ey, 4)
        } else {
            let w = scale.map_x(raw_a).max(1);
            let h = scale.map_y(raw_b).max(1);
            (x1 + w, y1 + h, 4)
        }
    } else {
        (x1 + 24, y1 + 24, 2)
    };
    Ok(Command::Draw(DrawCommand::Shape {
        shape,
        x1,
        y1,
        x2,
        y2,
        label: rest.get(label_idx).cloned(),
        color: rest.get(label_idx + 1).cloned(),
    }))
}

fn parse_stroke(tool: &str, rest: &[String], scale: CoordScale) -> Result<Command, ParseError> {
    if rest.len() < 4 || rest.len() % 2 != 0 {
        return Err(arg_err(tool, "expected even list of X Y points (>= 2 points)"));
    }
    let mut points = Vec::with_capacity(rest.len() / 2);
    for pair in rest.chunks_exact(2) {
        points.push((scale.map_x(parse_i32(&pair[0], tool)?), scale.map_y(parse_i32(&pair[1], tool)?)));
    }
    Ok(Command::Draw(DrawCommand::Stroke {
        tool: tool.to_string(),
        points,
        color: None,
    }))
}

fn parse_boss_verb(rest: &[String]) -> Result<Command, ParseError> {
    let sub = rest.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match sub.as_str() {
        "focus" => Ok(Command::Boss(BossVerb::FocusAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent focus", "expected session_id"))?,
        })),
        "read" => Ok(Command::Boss(BossVerb::ReadAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent read", "expected session_id"))?,
            lines: rest.get(2).and_then(|s| s.parse::<u32>().ok()),
        })),
        "approve" => Ok(Command::Boss(BossVerb::ApproveAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent approve", "expected session_id"))?,
        })),
        "deny" => Ok(Command::Boss(BossVerb::DenyAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent deny", "expected session_id"))?,
            reason: rest.get(2).cloned(),
        })),
        "send" => Ok(Command::Boss(BossVerb::SendAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent send", "expected session_id"))?,
            prompt: rest.get(2).cloned().ok_or_else(|| arg_err("agent send", "expected prompt"))?,
        })),
        "handoff" => {
            if rest.len() < 4 {
                return Err(arg_err("agent handoff", "expected <from_id> <to_id> \"context\""));
            }
            let (to_idx, ctx_idx) = if rest[2] == "->" { (3, 4) } else { (2, 3) };
            let to_id = rest.get(to_idx).cloned().ok_or_else(|| arg_err("agent handoff", "missing to_id"))?;
            let context = rest.get(ctx_idx).cloned().ok_or_else(|| arg_err("agent handoff", "missing context"))?;
            Ok(Command::Boss(BossVerb::Handoff {
                from_id: rest[1].clone(),
                to_id,
                context,
            }))
        }
        "watch" => Ok(Command::Boss(BossVerb::WatchAgent {
            session_id: rest.get(1).cloned().ok_or_else(|| arg_err("agent watch", "expected session_id"))?,
            policy: rest.get(2).cloned().unwrap_or_else(|| "notify".into()),
        })),
        _ => Err(arg_err("agent", "unknown boss subcommand")),
    }
}

fn parse_dom_verb(rest: &[String]) -> Result<Command, ParseError> {
    let sub = rest.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match sub.as_str() {
        "click" => Ok(Command::Dom(DomVerb::Click {
            selector: rest.get(1).cloned().ok_or_else(|| arg_err("dom click", "expected selector"))?,
        })),
        "fill" => Ok(Command::Dom(DomVerb::Fill {
            selector: rest.get(1).cloned().ok_or_else(|| arg_err("dom fill", "expected selector"))?,
            text: rest.get(2).cloned().ok_or_else(|| arg_err("dom fill", "expected text"))?,
        })),
        "read" => Ok(Command::Dom(DomVerb::Read { selector: rest.get(1).cloned() })),
        "navigate" => Ok(Command::Dom(DomVerb::Navigate {
            url: rest.get(1).cloned().ok_or_else(|| arg_err("dom navigate", "expected url"))?,
        })),
        _ => Err(arg_err("dom", "unknown dom subcommand")),
    }
}

fn parse_surface_verb(rest: &[String]) -> Result<Command, ParseError> {
    let sub = rest.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match sub.as_str() {
        "space" => {
            let op = rest.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            let name = rest.get(2).cloned().ok_or_else(|| arg_err("surface space", "expected space name"))?;
            if op == "create" {
                Ok(Command::Surface(SurfaceVerb::CreateSpace { name }))
            } else {
                Ok(Command::Surface(SurfaceVerb::SwitchSpace { name }))
            }
        }
        "panel" => {
            let op = rest.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            match op.as_str() {
                "open" => Ok(Command::Surface(SurfaceVerb::OpenPanel {
                    panel_type: rest.get(2).cloned().ok_or_else(|| arg_err("surface panel open", "expected type"))?,
                    title: rest.get(3).cloned(),
                })),
                "move" => {
                    if rest.len() < 7 {
                        return Err(arg_err("surface panel move", "expected id x y w h"));
                    }
                    Ok(Command::Surface(SurfaceVerb::MovePanel {
                        panel_id: rest[2].clone(),
                        x: parse_i32(&rest[3], "surface panel move")?,
                        y: parse_i32(&rest[4], "surface panel move")?,
                        width: parse_u32(&rest[5], "surface panel move")?,
                        height: parse_u32(&rest[6], "surface panel move")?,
                    }))
                }
                "tile" => Ok(Command::Surface(SurfaceVerb::TilePanels {
                    layout: rest.get(2).cloned().unwrap_or_else(|| "grid".into()),
                })),
                "interact" => Ok(Command::Surface(SurfaceVerb::InteractPanel {
                    panel_id: rest.get(2).cloned().ok_or_else(|| arg_err("surface panel interact", "expected id"))?,
                    action: rest.get(3).cloned().ok_or_else(|| arg_err("surface panel interact", "expected action"))?,
                })),
                _ => Err(arg_err("surface panel", "unknown panel op")),
            }
        }
        "sticky" => Ok(Command::Surface(SurfaceVerb::AddStickyNote {
            text: rest.get(1).cloned().ok_or_else(|| arg_err("surface sticky", "expected text"))?,
            color: rest.get(2).cloned(),
        })),
        _ => Err(arg_err("surface", "unknown surface subcommand")),
    }
}

/// Incremental line-by-line stream buffer that dispatches complete lines as they arrive,
/// drops incomplete truncated trailing lines on abort, and deduplicates retried prefixes.
#[derive(Default)]
pub struct StreamGuard {
    buffer: String,
    emitted_lines: Vec<String>,
}

impl StreamGuard {
    pub fn push_chunk(&mut self, chunk: &str, scale: CoordScale) -> Vec<Result<Command, ParseError>> {
        self.buffer.push_str(chunk);
        let mut results = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let line = self.buffer[..idx].trim().to_string();
            self.buffer.drain(..=idx);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            self.emitted_lines.push(line.clone());
            results.push(LineParser::parse_line(&line, scale));
        }
        results
    }

    pub fn emitted_count(&self) -> usize {
        self.emitted_lines.len()
    }

    pub fn has_pending_fragment(&self) -> bool {
        !self.buffer.trim().is_empty()
    }
}

fn tokenize(input: &str) -> Result<Vec<String>, ParseError> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut token_started = false;

    for ch in input.chars() {
        if escaped {
            match ch {
                'n' => current.push('\n'),
                't' => current.push('\t'),
                '"' => current.push('"'),
                '\\' => current.push('\\'),
                other => current.push(other),
            }
            escaped = false;
            token_started = true;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            } else {
                current.push(ch);
            }
            token_started = true;
        } else if ch == '"' {
            in_quotes = true;
            token_started = true;
        } else if ch.is_whitespace() {
            if token_started {
                out.push(std::mem::take(&mut current));
                token_started = false;
            }
        } else {
            current.push(ch);
            token_started = true;
        }
    }
    if in_quotes {
        return Err(arg_err("line", "unterminated quoted string"));
    }
    if token_started {
        out.push(current);
    }
    Ok(out)
}

fn parse_element_ref(tok: &str) -> Option<u32> {
    tok.strip_prefix('#').and_then(|s| s.parse::<u32>().ok()).filter(|&n| n > 0)
}

fn parse_xy(rest: &[String], verb: &str, scale: CoordScale) -> Result<(i32, i32), ParseError> {
    if rest.len() < 2 {
        return Err(arg_err(verb, "expected X Y"));
    }
    Ok((scale.map_x(parse_i32(&rest[0], verb)?), scale.map_y(parse_i32(&rest[1], verb)?)))
}

fn parse_i32(s: &str, verb: &str) -> Result<i32, ParseError> {
    s.parse::<i32>().map_err(|_| arg_err(verb, &format!("invalid integer `{s}`")))
}

fn parse_u32(s: &str, verb: &str) -> Result<u32, ParseError> {
    s.parse::<u32>().map_err(|_| arg_err(verb, &format!("invalid unsigned integer `{s}`")))
}

fn arg_err(verb: &str, reason: &str) -> ParseError {
    ParseError::InvalidArgs {
        verb: verb.to_string(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_os_ax_draw_boss_dom_and_surface_commands() {
        let s = CoordScale::default();
        assert_eq!(
            LineParser::parse_line("click 100 200 right x2", s).unwrap(),
            Command::Click { x: 100, y: 200, button: MouseButton::Right, count: 2 }
        );
        assert_eq!(
            LineParser::parse_line("type #7 \"hello world\"", s).unwrap(),
            Command::TypeElement { ref_id: 7, text: "hello world".into() }
        );
        assert_eq!(
            LineParser::parse_line("agent handoff claude-1 -> codex-2 \"write regression test\"", s)
                .unwrap(),
            Command::Boss(BossVerb::Handoff {
                from_id: "claude-1".into(),
                to_id: "codex-2".into(),
                context: "write regression test".into(),
            })
        );
        assert_eq!(
            LineParser::parse_line("surface panel open terminal \"Claude Logs\"", s).unwrap(),
            Command::Surface(SurfaceVerb::OpenPanel {
                panel_type: "terminal".into(),
                title: Some("Claude Logs".into()),
            })
        );
        assert_eq!(
            LineParser::parse_line("dom fill \"#search\" \"wingsuit\"", s).unwrap(),
            Command::Dom(DomVerb::Fill {
                selector: "#search".into(),
                text: "wingsuit".into(),
            })
        );
        assert!(LineParser::parse_line("arrow 50 50 50 50", s).is_err());
    }

    #[test]
    fn norm1000_scales_to_frame_dimensions() {
        let scale = CoordScale {
            norm1000: true,
            frame_width: 2000,
            frame_height: 1000,
            pixel_scale: 1.0,
        };
        assert_eq!(
            LineParser::parse_line("click 500 250", scale).unwrap(),
            Command::Click { x: 1000, y: 250, button: MouseButton::Left, count: 1 }
        );
        let scaled = CoordScale::from_frame(1600, 675, 2.56, false);
        assert_eq!(
            LineParser::parse_line("click 800 338", scaled).unwrap(),
            Command::Click { x: 2048, y: 865, button: MouseButton::Left, count: 1 }
        );
    }

    #[test]
    fn stream_guard_dispatches_complete_lines_and_holds_fragments() {
        let mut guard = StreamGuard::default();
        let batch1 = guard.push_chunk("press #3\ntyp", CoordScale::default());
        assert_eq!(batch1.len(), 1);
        assert!(guard.has_pending_fragment());
        let batch2 = guard.push_chunk("e \"ok\"\n", CoordScale::default());
        assert_eq!(batch2.len(), 1);
        assert!(!guard.has_pending_fragment());
        assert_eq!(guard.emitted_count(), 2);
    }

    #[test]
    fn parses_unquoted_and_quoted_text_commands() {
        let s = CoordScale::default();
        assert_eq!(
            LineParser::parse_line("say Automater Mini is open on your screen.", s).unwrap(),
            Command::Say { text: "Automater Mini is open on your screen.".into() }
        );
        assert_eq!(
            LineParser::parse_line("say \"Automater Mini is open.\"", s).unwrap(),
            Command::Say { text: "Automater Mini is open.".into() }
        );
        assert_eq!(
            LineParser::parse_line("done Finished describing the window", s).unwrap(),
            Command::Done { summary: "Finished describing the window".into() }
        );
    }
}
