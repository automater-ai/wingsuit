//! Pure-Rust 2D premultiplied-RGBA8888 software rasterizer replacing `tiny-skia`.

use std::marker::PhantomData;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    pub fn from_rgba(r: f32, g: f32, b: f32, a: f32) -> Option<Self> {
        if (0.0..=1.0).contains(&r)
            && (0.0..=1.0).contains(&g)
            && (0.0..=1.0).contains(&b)
            && (0.0..=1.0).contains(&a)
        {
            Some(Self { r, g, b, a })
        } else {
            None
        }
    }

    fn to_rgba8_premul(self) -> [u8; 4] {
        let a = self.a.clamp(0.0, 1.0);
        let r = (self.r.clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8;
        let g = (self.g.clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8;
        let b = (self.b.clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8;
        let aa = (a * 255.0 + 0.5) as u8;
        [r, g, b, aa]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn from_xy(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Rect {
    pub fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Option<Self> {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return None;
        }
        Some(Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        })
    }

    pub fn from_ltrb(left: f32, top: f32, right: f32, bottom: f32) -> Option<Self> {
        if !left.is_finite()
            || !top.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
            || right <= left
            || bottom <= top
        {
            return None;
        }
        Some(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    pub fn left(&self) -> f32 {
        self.left
    }
    pub fn top(&self) -> f32 {
        self.top
    }
    pub fn right(&self) -> f32 {
        self.right
    }
    pub fn bottom(&self) -> f32 {
        self.bottom
    }
    pub fn width(&self) -> f32 {
        self.right - self.left
    }
    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub sx: f32,
    pub kx: f32,
    pub ky: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Self::identity()
    }
}

impl Transform {
    pub const fn identity() -> Self {
        Self {
            sx: 1.0,
            kx: 0.0,
            ky: 0.0,
            sy: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub const fn from_translate(tx: f32, ty: f32) -> Self {
        Self {
            sx: 1.0,
            kx: 0.0,
            ky: 0.0,
            sy: 1.0,
            tx,
            ty,
        }
    }

    pub const fn from_scale(sx: f32, sy: f32) -> Self {
        Self {
            sx,
            kx: 0.0,
            ky: 0.0,
            sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[inline]
    fn map_point(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.sx * x + self.kx * y + self.tx,
            self.ky * x + self.sy * y + self.ty,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FillRule {
    Winding,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineCap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineJoin {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub width: f32,
    pub miter_limit: f32,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            width: 1.0,
            miter_limit: 4.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpreadMode {
    Pad,
    Reflect,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GradientStop {
    pub position: f32,
    pub color: Color,
}

impl GradientStop {
    pub fn new(position: f32, color: Color) -> Self {
        Self {
            position: position.clamp(0.0, 1.0),
            color,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Shader<'a> {
    SolidColor(Color),
    LinearGradient {
        start: Point,
        end: Point,
        stops: Vec<GradientStop>,
        mode: SpreadMode,
        transform: Transform,
        _phantom: PhantomData<&'a ()>,
    },
}

pub struct LinearGradient;

impl LinearGradient {
    #[allow(clippy::new_ret_no_self)]
    pub fn new<'a>(
        start: Point,
        end: Point,
        mut stops: Vec<GradientStop>,
        mode: SpreadMode,
        transform: Transform,
    ) -> Option<Shader<'a>> {
        if stops.is_empty() {
            return None;
        }
        stops.sort_by(|a, b| {
            a.position
                .partial_cmp(&b.position)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Some(Shader::LinearGradient {
            start,
            end,
            stops,
            mode,
            transform,
            _phantom: PhantomData,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Paint<'a> {
    pub shader: Shader<'a>,
    pub anti_alias: bool,
}

impl<'a> Default for Paint<'a> {
    fn default() -> Self {
        Self {
            shader: Shader::SolidColor(Color::BLACK),
            anti_alias: true,
        }
    }
}

impl<'a> Paint<'a> {
    pub fn set_color(&mut self, color: Color) {
        self.shader = Shader::SolidColor(color);
    }

    pub fn set_color_rgba8(&mut self, r: u8, g: u8, b: u8, a: u8) {
        self.shader = Shader::SolidColor(Color::from_rgba8(r, g, b, a));
    }
}

impl<'a> Shader<'a> {
    fn sample_premul_at(&self, x: f32, y: f32) -> [f32; 4] {
        match self {
            Self::SolidColor(c) => {
                let a = c.a.clamp(0.0, 1.0);
                [
                    c.r.clamp(0.0, 1.0) * a,
                    c.g.clamp(0.0, 1.0) * a,
                    c.b.clamp(0.0, 1.0) * a,
                    a,
                ]
            }
            Self::LinearGradient {
                start,
                end,
                stops,
                mode,
                transform,
                ..
            } => {
                let (sx, sy) = transform.map_point(start.x, start.y);
                let (ex, ey) = transform.map_point(end.x, end.y);
                let dx = ex - sx;
                let dy = ey - sy;
                let len2 = dx * dx + dy * dy;
                let mut t = if len2 <= 1e-12 {
                    0.0
                } else {
                    ((x - sx) * dx + (y - sy) * dy) / len2
                };
                t = match mode {
                    SpreadMode::Pad => t.clamp(0.0, 1.0),
                    SpreadMode::Repeat => t.rem_euclid(1.0),
                    SpreadMode::Reflect => {
                        let r = t.rem_euclid(2.0);
                        if r > 1.0 { 2.0 - r } else { r }
                    }
                };
                let color = sample_stops(stops, t);
                let a = color.a.clamp(0.0, 1.0);
                [
                    color.r.clamp(0.0, 1.0) * a,
                    color.g.clamp(0.0, 1.0) * a,
                    color.b.clamp(0.0, 1.0) * a,
                    a,
                ]
            }
        }
    }
}

fn sample_stops(stops: &[GradientStop], t: f32) -> Color {
    if t <= stops[0].position {
        return stops[0].color;
    }
    let last = stops.len() - 1;
    if t >= stops[last].position {
        return stops[last].color;
    }
    for w in stops.windows(2) {
        if t >= w[0].position && t <= w[1].position {
            let span = (w[1].position - w[0].position).max(1e-12);
            let f = (t - w[0].position) / span;
            let c0 = w[0].color;
            let c1 = w[1].color;
            return Color {
                r: c0.r + (c1.r - c0.r) * f,
                g: c0.g + (c1.g - c0.g) * f,
                b: c0.b + (c1.b - c0.b) * f,
                a: c0.a + (c1.a - c0.a) * f,
            };
        }
    }
    stops[last].color
}

#[derive(Clone, Debug)]
struct Subpath {
    points: Vec<(f32, f32)>,
    closed: bool,
}

#[derive(Clone, Debug)]
pub struct Path {
    subpaths: Vec<Subpath>,
}

#[derive(Clone, Debug, Default)]
pub struct PathBuilder {
    subpaths: Vec<Subpath>,
    cur: Option<(f32, f32)>,
}

impl PathBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_circle(cx: f32, cy: f32, radius: f32) -> Option<Path> {
        if !cx.is_finite() || !cy.is_finite() || !radius.is_finite() || radius <= 0.0 {
            return None;
        }
        let mut pb = Self::new();
        pb.push_circle(cx, cy, radius);
        pb.finish()
    }

    pub fn from_rect(rect: Rect) -> Path {
        let mut pb = Self::new();
        pb.push_rect(rect);
        pb.finish().expect("valid rect produces path")
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.subpaths.push(Subpath {
            points: vec![(x, y)],
            closed: false,
        });
        self.cur = Some((x, y));
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        if self.subpaths.is_empty() {
            self.move_to(0.0, 0.0);
        }
        if let Some(sp) = self.subpaths.last_mut() {
            sp.points.push((x, y));
        }
        self.cur = Some((x, y));
    }

    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x0, y0) = self.cur.unwrap_or((0.0, 0.0));
        let steps = 16;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let px = u * u * x0 + 2.0 * u * t * cx + t * t * x;
            let py = u * u * y0 + 2.0 * u * t * cy + t * t * y;
            self.line_to(px, py);
        }
    }

    pub fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x0, y0) = self.cur.unwrap_or((0.0, 0.0));
        let steps = 24;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let px = u * u * u * x0 + 3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t * x;
            let py = u * u * u * y0 + 3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t * y;
            self.line_to(px, py);
        }
    }

    pub fn close(&mut self) {
        if let Some(sp) = self.subpaths.last_mut() {
            sp.closed = true;
            if let Some(&first) = sp.points.first() {
                self.cur = Some(first);
            }
        }
    }

    pub fn push_rect(&mut self, rect: Rect) {
        self.subpaths.push(Subpath {
            points: vec![
                (rect.left, rect.top),
                (rect.right, rect.top),
                (rect.right, rect.bottom),
                (rect.left, rect.bottom),
            ],
            closed: true,
        });
        self.cur = Some((rect.left, rect.top));
    }

    pub fn push_circle(&mut self, cx: f32, cy: f32, radius: f32) {
        if radius <= 0.0 {
            return;
        }
        let segments = ((radius * 2.0).ceil() as usize).clamp(24, 96);
        let mut pts = Vec::with_capacity(segments);
        for i in 0..segments {
            let angle = (i as f32 / segments as f32) * std::f32::consts::TAU;
            pts.push((cx + radius * angle.cos(), cy + radius * angle.sin()));
        }
        self.cur = pts.first().copied();
        self.subpaths.push(Subpath {
            points: pts,
            closed: true,
        });
    }

    pub fn finish(self) -> Option<Path> {
        if self.subpaths.iter().all(|s| s.points.is_empty()) {
            None
        } else {
            Some(Path {
                subpaths: self.subpaths,
            })
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pixmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Pixmap {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        Some(Self {
            width,
            height,
            data: vec![0; len],
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn fill(&mut self, color: Color) {
        let px = color.to_rgba8_premul();
        for dst in self.data.chunks_exact_mut(4) {
            dst.copy_from_slice(&px);
        }
    }

    pub fn fill_rect(
        &mut self,
        rect: Rect,
        paint: &Paint<'_>,
        transform: Transform,
        _mask: Option<&()>,
    ) {
        let path = PathBuilder::from_rect(rect);
        self.fill_path(&path, paint, FillRule::Winding, transform, None);
    }

    pub fn fill_path(
        &mut self,
        path: &Path,
        paint: &Paint<'_>,
        fill_rule: FillRule,
        transform: Transform,
        _mask: Option<&()>,
    ) {
        let mut edges: Vec<(f32, f32, f32, f32, i32)> = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for sp in &path.subpaths {
            if sp.points.len() < 2 {
                continue;
            }
            let transformed: Vec<(f32, f32)> = sp
                .points
                .iter()
                .map(|&(x, y)| {
                    let p = transform.map_point(x, y);
                    min_x = min_x.min(p.0);
                    min_y = min_y.min(p.1);
                    max_x = max_x.max(p.0);
                    max_y = max_y.max(p.1);
                    p
                })
                .collect();

            let count = transformed.len();
            for i in 0..count {
                let (x0, y0) = transformed[i];
                let (x1, y1) = transformed[(i + 1) % count];
                if (y0 - y1).abs() < 1e-6 {
                    continue;
                }
                if y0 < y1 {
                    edges.push((x0, y0, x1, y1, 1));
                } else {
                    edges.push((x1, y1, x0, y0, -1));
                }
            }
        }

        if edges.is_empty() {
            return;
        }

        let x_start = (min_x.floor() as i32).max(0);
        let y_start = (min_y.floor() as i32).max(0);
        let x_end = (max_x.ceil() as i32).min(self.width as i32);
        let y_end = (max_y.ceil() as i32).min(self.height as i32);
        if x_start >= x_end || y_start >= y_end {
            return;
        }

        let ss = if paint.anti_alias { 4usize } else { 1usize };
        let inv_ss = 1.0 / (ss * ss) as f32;
        let row_w = (x_end - x_start) as usize;
        let mut xs: Vec<(f32, i32)> = Vec::new();
        let mut cov_row = vec![0u16; row_w];

        for py in y_start..y_end {
            cov_row.fill(0);
            for sy in 0..ss {
                let sample_y = py as f32 + (sy as f32 + 0.5) / ss as f32;
                xs.clear();
                for &(x0, y0, x1, y1, dir) in &edges {
                    if sample_y >= y0 && sample_y < y1 {
                        let t = (sample_y - y0) / (y1 - y0);
                        let x = x0 + (x1 - x0) * t;
                        xs.push((x, dir));
                    }
                }
                if xs.is_empty() {
                    continue;
                }
                xs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

                for sx in 0..ss {
                    let sub_off = (sx as f32 + 0.5) / ss as f32;
                    let mut edge_idx = 0usize;
                    let mut winding = 0i32;
                    let mut parity = false;
                    for (col, px) in (x_start..x_end).enumerate() {
                        let sample_x = px as f32 + sub_off;
                        while edge_idx < xs.len() && xs[edge_idx].0 <= sample_x {
                            winding += xs[edge_idx].1;
                            parity = !parity;
                            edge_idx += 1;
                        }
                        let inside = match fill_rule {
                            FillRule::Winding => winding != 0,
                            FillRule::EvenOdd => parity,
                        };
                        if inside {
                            cov_row[col] += 1;
                        }
                    }
                }
            }

            let y_base = (py as usize) * (self.width as usize);
            for (col, &hits) in cov_row.iter().enumerate() {
                if hits == 0 {
                    continue;
                }
                let cov = hits as f32 * inv_ss;
                let px = x_start + col as i32;
                let src = paint.shader.sample_premul_at(px as f32 + 0.5, py as f32 + 0.5);
                let off = (y_base + px as usize) * 4;
                blend_premul_pixel(&mut self.data[off..off + 4], src, cov);
            }
        }
    }

    pub fn stroke_path(
        &mut self,
        path: &Path,
        paint: &Paint<'_>,
        stroke: &Stroke,
        transform: Transform,
        _mask: Option<&()>,
    ) {
        if stroke.width <= 0.0 {
            return;
        }
        let scale = ((transform.sx.abs() + transform.sy.abs()) * 0.5).max(1e-4);
        let half_w = (stroke.width * scale) * 0.5;
        let aa = if paint.anti_alias { 0.75 } else { 0.0 };
        let expand = half_w + aa + 1.0;

        let mut segments: Vec<((f32, f32), (f32, f32))> = Vec::new();
        let mut caps: Vec<(f32, f32, f32, f32)> = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for sp in &path.subpaths {
            if sp.points.is_empty() {
                continue;
            }
            let pts: Vec<(f32, f32)> = sp
                .points
                .iter()
                .map(|&(x, y)| {
                    let p = transform.map_point(x, y);
                    min_x = min_x.min(p.0);
                    min_y = min_y.min(p.1);
                    max_x = max_x.max(p.0);
                    max_y = max_y.max(p.1);
                    p
                })
                .collect();
            if pts.len() == 1 {
                segments.push((pts[0], pts[0]));
                continue;
            }
            let end_i = if sp.closed { pts.len() } else { pts.len() - 1 };
            for i in 0..end_i {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                segments.push((a, b));
            }
            if !sp.closed && stroke.line_cap == LineCap::Square {
                let (a0, a1) = (pts[0], pts[1]);
                let dx = a0.0 - a1.0;
                let dy = a0.1 - a1.1;
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                caps.push((a0.0, a0.1, dx / len, dy / len));
                let (b0, b1) = (pts[pts.len() - 1], pts[pts.len() - 2]);
                let dx = b0.0 - b1.0;
                let dy = b0.1 - b1.1;
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                caps.push((b0.0, b0.1, dx / len, dy / len));
            }
        }

        if segments.is_empty() {
            return;
        }

        let x0 = ((min_x - expand).floor() as i32).max(0);
        let y0 = ((min_y - expand).floor() as i32).max(0);
        let x1 = ((max_x + expand).ceil() as i32).min(self.width as i32);
        let y1 = ((max_y + expand).ceil() as i32).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let rw = (x1 - x0) as usize;
        let rh = (y1 - y0) as usize;
        let mut mask = vec![0.0f32; rw * rh];

        for &((ax, ay), (bx, by)) in &segments {
            let sx0 = ((ax.min(bx) - expand).floor() as i32).max(x0);
            let sy0 = ((ay.min(by) - expand).floor() as i32).max(y0);
            let sx1 = ((ax.max(bx) + expand).ceil() as i32).min(x1);
            let sy1 = ((ay.max(by) + expand).ceil() as i32).min(y1);
            let vx = bx - ax;
            let vy = by - ay;
            let len2 = vx * vx + vy * vy;
            let is_butt = stroke.line_cap == LineCap::Butt;

            for py in sy0..sy1 {
                let fy = py as f32 + 0.5;
                let row_off = (py - y0) as usize * rw;
                for px in sx0..sx1 {
                    let fx = px as f32 + 0.5;
                    let dist = if len2 <= 1e-8 {
                        ((fx - ax).powi(2) + (fy - ay).powi(2)).sqrt()
                    } else {
                        let t = ((fx - ax) * vx + (fy - ay) * vy) / len2;
                        if is_butt && stroke.line_join != LineJoin::Round && (t < 0.0 || t > 1.0) {
                            // Still include round join approximation at interior vertices cleanly
                            ((fx - ax - vx * t.clamp(0.0, 1.0)).powi(2)
                                + (fy - ay - vy * t.clamp(0.0, 1.0)).powi(2))
                            .sqrt()
                        } else {
                            let tc = t.clamp(0.0, 1.0);
                            let cx = ax + vx * tc;
                            let cy = ay + vy * tc;
                            ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt()
                        }
                    };
                    let cov = if paint.anti_alias {
                        (half_w + 0.5 - dist).clamp(0.0, 1.0)
                    } else if dist <= half_w {
                        1.0
                    } else {
                        0.0
                    };
                    let idx = row_off + (px - x0) as usize;
                    if cov > mask[idx] {
                        mask[idx] = cov;
                    }
                }
            }
        }

        for &(cx, cy, ux, uy) in &caps {
            let ex = cx + ux * half_w;
            let ey = cy + uy * half_w;
            let sx0 = ((cx.min(ex) - expand).floor() as i32).max(x0);
            let sy0 = ((cy.min(ey) - expand).floor() as i32).max(y0);
            let sx1 = ((cx.max(ex) + expand).ceil() as i32).min(x1);
            let sy1 = ((cy.max(ey) + expand).ceil() as i32).min(y1);
            for py in sy0..sy1 {
                let fy = py as f32 + 0.5;
                let row_off = (py - y0) as usize * rw;
                for px in sx0..sx1 {
                    let fx = px as f32 + 0.5;
                    let along = (fx - cx) * ux + (fy - cy) * uy;
                    let perp = ((fx - cx) * (-uy) + (fy - cy) * ux).abs();
                    if along >= 0.0 && along <= half_w + aa && perp <= half_w + aa {
                        let d_end = (along - half_w).max(perp - half_w);
                        let cov = if paint.anti_alias {
                            (0.5 - d_end).clamp(0.0, 1.0)
                        } else if d_end <= 0.0 {
                            1.0
                        } else {
                            0.0
                        };
                        let idx = row_off + (px - x0) as usize;
                        if cov > mask[idx] {
                            mask[idx] = cov;
                        }
                    }
                }
            }
        }

        for row in 0..rh {
            let py = y0 + row as i32;
            let y_base = (py as usize) * (self.width as usize);
            let mask_row = &mask[row * rw..(row + 1) * rw];
            for (col, &cov) in mask_row.iter().enumerate() {
                if cov <= 0.0 {
                    continue;
                }
                let px = x0 + col as i32;
                let src = paint.shader.sample_premul_at(px as f32 + 0.5, py as f32 + 0.5);
                let off = (y_base + px as usize) * 4;
                blend_premul_pixel(&mut self.data[off..off + 4], src, cov);
            }
        }
    }
}

#[inline]
fn blend_premul_pixel(dst: &mut [u8], src: [f32; 4], cov: f32) {
    let sa = src[3] * cov;
    if sa <= 0.0 {
        return;
    }
    let sr = src[0] * cov;
    let sg = src[1] * cov;
    let sb = src[2] * cov;
    let inv = 1.0 - sa;
    dst[0] = ((sr * 255.0 + dst[0] as f32 * inv) + 0.5).clamp(0.0, 255.0) as u8;
    dst[1] = ((sg * 255.0 + dst[1] as f32 * inv) + 0.5).clamp(0.0, 255.0) as u8;
    dst[2] = ((sb * 255.0 + dst[2] as f32 * inv) + 0.5).clamp(0.0, 255.0) as u8;
    dst[3] = ((sa * 255.0 + dst[3] as f32 * inv) + 0.5).clamp(0.0, 255.0) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_rect_circle_triangle_and_stroke_path() {
        let mut pm = Pixmap::new(64, 64).unwrap();
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(0x62, 0xDE, 0xC0, 0xFF));
        pm.fill_rect(Rect::from_xywh(8.0, 8.0, 16.0, 16.0).unwrap(), &paint, Transform::identity(), None);
        // Inside rect
        assert_eq!(&pm.data()[(16 * 64 + 16) * 4..(16 * 64 + 16) * 4 + 4], &[0x62, 0xDE, 0xC0, 0xFF]);
        // Outside rect
        assert_eq!(&pm.data()[(2 * 64 + 2) * 4..(2 * 64 + 2) * 4 + 4], &[0, 0, 0, 0]);

        let circle = PathBuilder::from_circle(48.0, 48.0, 8.0).unwrap();
        pm.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);
        assert!(pm.data()[(48 * 64 + 48) * 4 + 3] > 200);

        let mut pb = PathBuilder::new();
        pb.move_to(4.0, 56.0);
        pb.line_to(28.0, 56.0);
        let line = pb.finish().unwrap();
        pm.stroke_path(
            &line,
            &paint,
            &Stroke {
                width: 4.0,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
        assert!(pm.data()[(56 * 64 + 16) * 4 + 3] > 200);
    }

    #[test]
    fn linear_gradient_fills_horizontal_fade() {
        let mut pm = Pixmap::new(20, 10).unwrap();
        let grad = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(20.0, 0.0),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(20, 30, 40, 255)),
                GradientStop::new(1.0, Color::from_rgba8(20, 30, 40, 0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        let paint = Paint {
            shader: grad,
            anti_alias: false,
        };
        pm.fill_rect(Rect::from_xywh(0.0, 0.0, 20.0, 10.0).unwrap(), &paint, Transform::identity(), None);
        let left_a = pm.data()[(5 * 20 + 0) * 4 + 3];
        let right_a = pm.data()[(5 * 20 + 19) * 4 + 3];
        assert!(left_a > 230 && right_a < 25, "left={left_a} right={right_a}");
    }
}
