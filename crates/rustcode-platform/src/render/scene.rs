//! Scene graph and display list primitives mirroring GPUI element rendering pipeline.

use crate::render::color::Rgba;
use crate::render::font::{FontLigatures, FontMetrics};
use crate::render::geometry::{Corners, Edges, Point, Rect, Transform2D, MAX_RECT_COORD};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod arc_bytes_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(val: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        val.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        Vec::<u8>::deserialize(d).map(Arc::new)
    }
}

fn fnv1a_hash_bytes(width: u32, height: u32, premultiplied: bool, bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in width
        .to_le_bytes()
        .into_iter()
        .chain(height.to_le_bytes())
        .chain(std::iter::once(u8::from(premultiplied)))
    {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quad {
    pub bounds: Rect,
    pub background: Option<Rgba>,
    pub border_color: Option<Rgba>,
    pub border_width: Edges,
    pub corner_radii: Corners,
}

impl Quad {
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            background: None,
            border_color: None,
            border_width: Edges::zero(),
            corner_radii: Corners::zero(),
        }
    }

    pub fn with_background(mut self, bg: Rgba) -> Self {
        self.background = Some(bg);
        self
    }

    pub fn with_border(mut self, color: Rgba, width: f32) -> Self {
        self.border_color = Some(color);
        self.border_width = Edges::all(width);
        self
    }

    pub fn with_border_edges(mut self, color: Rgba, edges: Edges) -> Self {
        self.border_color = Some(color);
        self.border_width = edges;
        self
    }

    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radii = Corners::all(radius);
        self
    }
}

fn default_glyph_weight() -> u16 {
    400
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlyphRun {
    pub text: String,
    pub origin: Point,
    pub bounds: Rect,
    pub color: Rgba,
    pub font_size: f32,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    #[serde(default)]
    pub strikethrough: bool,
    #[serde(default)]
    pub overline: bool,
    #[serde(default = "default_glyph_weight")]
    pub font_weight: u16,
    #[serde(default)]
    pub letter_spacing: f32,
    #[serde(default)]
    pub font_ligatures: FontLigatures,
    #[serde(default)]
    pub line_height: Option<f32>,
    #[serde(default)]
    pub tab_size: Option<usize>,
}

impl GlyphRun {
    pub fn new(text: String, origin: Point, bounds: Rect, color: Rgba, font_size: f32) -> Self {
        Self {
            text,
            origin,
            bounds,
            color,
            font_size,
            font_family: "monospace".to_string(),
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            overline: false,
            font_weight: 400,
            letter_spacing: 0.0,
            font_ligatures: FontLigatures::Disabled,
            line_height: None,
            tab_size: None,
        }
    }

    pub fn with_font_family(mut self, family: &str) -> Self {
        self.font_family = family.to_string();
        self
    }

    pub fn with_style(mut self, bold: bool, italic: bool, underline: bool) -> Self {
        self.bold = bold;
        self.italic = italic;
        self.underline = underline;
        self
    }

    pub fn with_strikethrough(mut self, strikethrough: bool) -> Self {
        self.strikethrough = strikethrough;
        self
    }

    pub fn with_overline(mut self, overline: bool) -> Self {
        self.overline = overline;
        self
    }

    pub fn with_decorations(
        mut self,
        underline: bool,
        strikethrough: bool,
        overline: bool,
    ) -> Self {
        self.underline = underline;
        self.strikethrough = strikethrough;
        self.overline = overline;
        self
    }

    pub fn with_line_height(mut self, line_height: f32) -> Self {
        self.line_height = if line_height.is_finite() && line_height > 0.0 {
            Some(line_height)
        } else {
            None
        };
        self
    }

    pub fn with_tab_size(mut self, tab_size: usize) -> Self {
        self.tab_size = Some(tab_size.clamp(1, 64));
        self
    }

    pub fn with_weight(mut self, weight: u16) -> Self {
        self.font_weight = weight.clamp(100, 1000);
        self
    }

    pub fn with_letter_spacing(mut self, letter_spacing: f32) -> Self {
        self.letter_spacing = if letter_spacing.is_finite() {
            letter_spacing
        } else {
            0.0
        };
        self
    }

    pub fn with_font_ligatures(mut self, ligatures: FontLigatures) -> Self {
        self.font_ligatures = ligatures;
        self
    }

    pub fn with_font_metrics(mut self, font: &FontMetrics) -> Self {
        self.font_family = font.font_family.clone();
        self.font_weight = font.font_weight;
        self.letter_spacing = font.letter_spacing;
        self.font_ligatures = font.font_ligatures.clone();
        if font.line_height.is_finite() && font.line_height > 0.0 {
            self.line_height = Some(font.line_height);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shadow {
    pub bounds: Rect,
    pub offset: Point,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
}

impl Shadow {
    pub fn new(bounds: Rect, offset: Point, blur: f32, spread: f32, color: Rgba) -> Self {
        Self {
            bounds,
            offset,
            blur,
            spread,
            color,
        }
    }

    /// Upgrade this shadow into a [`RoundedShadow`] with uniform corner radius.
    pub fn with_corner_radius(self, radius: f32) -> RoundedShadow {
        RoundedShadow {
            shadow: self,
            corner_radii: Corners::all(radius),
        }
    }

    /// Upgrade this shadow into a [`RoundedShadow`] with per-corner radii.
    pub fn with_corner_radii(self, corner_radii: Corners) -> RoundedShadow {
        RoundedShadow {
            shadow: self,
            corner_radii,
        }
    }
}

/// Drop shadow with explicit per-corner radii matching a rounded widget surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoundedShadow {
    pub shadow: Shadow,
    pub corner_radii: Corners,
}

impl RoundedShadow {
    pub fn new(shadow: Shadow, corner_radii: Corners) -> Self {
        Self {
            shadow,
            corner_radii,
        }
    }
}

/// Immutable RGBA8 raster image payload with a stable cache key for GPU upload/atlas caching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageData {
    pub cache_key: u64,
    pub width: u32,
    pub height: u32,
    #[serde(with = "arc_bytes_serde")]
    pub pixels: Arc<Vec<u8>>,
    #[serde(default)]
    pub premultiplied: bool,
}

impl ImageData {
    /// Create straight-alpha RGBA8 image data, validating `pixels.len() == width * height * 4`.
    pub fn from_rgba8(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        Self::new_internal(width, height, pixels, false)
    }

    /// Create premultiplied-alpha RGBA8 image data (e.g. from `tiny-skia` SVG rasterization).
    pub fn from_premultiplied_rgba8(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        Self::new_internal(width, height, pixels, true)
    }

    fn new_internal(width: u32, height: u32, pixels: Vec<u8>, premultiplied: bool) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if pixels.len() != expected {
            return None;
        }
        let cache_key = fnv1a_hash_bytes(width, height, premultiplied, &pixels);
        Some(Self {
            cache_key,
            width,
            height,
            pixels: Arc::new(pixels),
            premultiplied,
        })
    }

    pub fn with_cache_key(mut self, cache_key: u64) -> Self {
        self.cache_key = cache_key;
        self
    }
}

fn default_uv_rect() -> [f32; 4] {
    [0.0, 0.0, 1.0, 1.0]
}

fn default_opacity() -> f32 {
    1.0
}

/// Textured raster image quad with optional tint, opacity, UV crop, and rounded corner clipping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageQuad {
    pub bounds: Rect,
    pub image: ImageData,
    #[serde(default = "default_uv_rect")]
    pub uv_rect: [f32; 4],
    #[serde(default)]
    pub tint: Option<Rgba>,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub corner_radii: Corners,
}

impl ImageQuad {
    pub fn new(bounds: Rect, image: ImageData) -> Self {
        Self {
            bounds,
            image,
            uv_rect: default_uv_rect(),
            tint: None,
            opacity: 1.0,
            corner_radii: Corners::zero(),
        }
    }

    pub fn with_tint(mut self, color: Rgba) -> Self {
        self.tint = Some(color);
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self
    }

    pub fn with_uv_rect(mut self, uv_rect: [f32; 4]) -> Self {
        self.uv_rect = uv_rect;
        self
    }

    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radii = Corners::all(radius);
        self
    }

    pub fn with_corner_radii(mut self, corner_radii: Corners) -> Self {
        self.corner_radii = corner_radii;
        self
    }

    pub fn is_finite_valid(&self) -> bool {
        self.bounds.is_finite_positive()
            && self.opacity.is_finite()
            && self.opacity > 0.0
            && self.uv_rect.iter().all(|v| v.is_finite())
            && self.image.width > 0
            && self.image.height > 0
    }
}

/// Stroke pattern applied along a [`VectorPath`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum StrokeStyle {
    #[default]
    Solid,
    Dashed {
        dash_len: f32,
        gap_len: f32,
        #[serde(default)]
        phase: f32,
    },
    Dotted {
        dot_radius: f32,
        gap_len: f32,
        #[serde(default)]
        phase: f32,
    },
    Wavy {
        amplitude: f32,
        wavelength: f32,
        #[serde(default)]
        phase: f32,
    },
}

/// End-cap style for open vector paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineCap {
    #[default]
    Round,
    Butt,
    Square,
}

/// Join style between consecutive vector path segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineJoin {
    #[default]
    Round,
    Miter,
    Bevel,
}

/// GPU-accelerated vector stroke primitive supporting solid polylines, wavy diagnostic squiggles,
/// and dashed/dotted straight or rounded borders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorPath {
    pub points: Vec<Point>,
    #[serde(default)]
    pub closed: bool,
    pub color: Rgba,
    pub stroke_width: f32,
    #[serde(default)]
    pub style: StrokeStyle,
    #[serde(default)]
    pub cap: LineCap,
    #[serde(default)]
    pub join: LineJoin,
    #[serde(default)]
    pub corner_radii: Corners,
}

impl VectorPath {
    pub fn polyline(points: Vec<Point>, closed: bool, color: Rgba, stroke_width: f32) -> Self {
        Self {
            points,
            closed,
            color,
            stroke_width,
            style: StrokeStyle::Solid,
            cap: LineCap::Round,
            join: LineJoin::Round,
            corner_radii: Corners::zero(),
        }
    }

    /// Create a wavy diagnostic squiggle underline spanning `width` logical pixels from `origin`.
    pub fn wavy_underline(
        origin: Point,
        width: f32,
        color: Rgba,
        stroke_width: f32,
        amplitude: f32,
        wavelength: f32,
    ) -> Self {
        Self {
            points: vec![origin, Point::new(origin.x + width.max(0.0), origin.y)],
            closed: false,
            color,
            stroke_width,
            style: StrokeStyle::Wavy {
                amplitude: amplitude.max(0.25),
                wavelength: wavelength.max(1.0),
                phase: 0.0,
            },
            cap: LineCap::Round,
            join: LineJoin::Round,
            corner_radii: Corners::zero(),
        }
    }

    /// Create a dashed straight line segment.
    pub fn dashed_line(
        start: Point,
        end: Point,
        color: Rgba,
        stroke_width: f32,
        dash_len: f32,
        gap_len: f32,
    ) -> Self {
        Self {
            points: vec![start, end],
            closed: false,
            color,
            stroke_width,
            style: StrokeStyle::Dashed {
                dash_len: dash_len.max(0.5),
                gap_len: gap_len.max(0.5),
                phase: 0.0,
            },
            cap: LineCap::Butt,
            join: LineJoin::Round,
            corner_radii: Corners::zero(),
        }
    }

    /// Create a dotted straight line segment.
    pub fn dotted_line(
        start: Point,
        end: Point,
        color: Rgba,
        stroke_width: f32,
        gap_len: f32,
    ) -> Self {
        Self {
            points: vec![start, end],
            closed: false,
            color,
            stroke_width,
            style: StrokeStyle::Dotted {
                dot_radius: (stroke_width * 0.5).max(0.5),
                gap_len: gap_len.max(0.5),
                phase: 0.0,
            },
            cap: LineCap::Round,
            join: LineJoin::Round,
            corner_radii: Corners::zero(),
        }
    }

    /// Create a dashed rounded-rectangle outline with continuous dash flow around corners.
    pub fn dashed_rect(
        bounds: Rect,
        corner_radii: Corners,
        color: Rgba,
        stroke_width: f32,
        dash_len: f32,
        gap_len: f32,
    ) -> Self {
        let mut path = Self::rounded_rect_stroke(bounds, corner_radii, color, stroke_width);
        path.style = StrokeStyle::Dashed {
            dash_len: dash_len.max(0.5),
            gap_len: gap_len.max(0.5),
            phase: 0.0,
        };
        path.cap = LineCap::Butt;
        path
    }

    /// Create a dotted rounded-rectangle outline with continuous dot spacing around corners.
    pub fn dotted_rect(
        bounds: Rect,
        corner_radii: Corners,
        color: Rgba,
        stroke_width: f32,
        gap_len: f32,
    ) -> Self {
        let mut path = Self::rounded_rect_stroke(bounds, corner_radii, color, stroke_width);
        path.style = StrokeStyle::Dotted {
            dot_radius: (stroke_width * 0.5).max(0.5),
            gap_len: gap_len.max(0.5),
            phase: 0.0,
        };
        path
    }

    /// Tessellate a rounded-rectangle border into a closed polyline.
    pub fn rounded_rect_stroke(
        bounds: Rect,
        corner_radii: Corners,
        color: Rgba,
        stroke_width: f32,
    ) -> Self {
        let mut points = Vec::new();
        if bounds.is_finite_positive() {
            let max_r = (bounds.width().min(bounds.height()) * 0.5).max(0.0);
            let clamp_r = |r: f32| if r.is_finite() { r.clamp(0.0, max_r) } else { 0.0 };
            let r_tl = clamp_r(corner_radii.top_left);
            let r_tr = clamp_r(corner_radii.top_right);
            let r_br = clamp_r(corner_radii.bottom_right);
            let r_bl = clamp_r(corner_radii.bottom_left);

            let x0 = bounds.min_x();
            let y0 = bounds.min_y();
            let x1 = bounds.max_x();
            let y1 = bounds.max_y();

            let push_arc = |pts: &mut Vec<Point>, cx: f32, cy: f32, r: f32, a0: f32, a1: f32| {
                if r <= 0.25 {
                    pts.push(Point::new(cx, cy));
                    return;
                }
                let steps = ((r * 0.75).ceil() as usize).clamp(4, 16);
                for i in 0..=steps {
                    let t = i as f32 / steps as f32;
                    let ang = a0 + (a1 - a0) * t;
                    pts.push(Point::new(cx + r * ang.cos(), cy + r * ang.sin()));
                }
            };

            let pi = std::f32::consts::PI;
            let half_pi = std::f32::consts::FRAC_PI_2;
            // Top-left (180° -> 270°)
            push_arc(&mut points, x0 + r_tl, y0 + r_tl, r_tl, pi, 1.5 * pi);
            // Top-right (270° -> 360°)
            push_arc(&mut points, x1 - r_tr, y0 + r_tr, r_tr, 1.5 * pi, 2.0 * pi);
            // Bottom-right (0° -> 90°)
            push_arc(&mut points, x1 - r_br, y1 - r_br, r_br, 0.0, half_pi);
            // Bottom-left (90° -> 180°)
            push_arc(&mut points, x0 + r_bl, y1 - r_bl, r_bl, half_pi, pi);
        }
        Self {
            points,
            closed: true,
            color,
            stroke_width,
            style: StrokeStyle::Solid,
            cap: LineCap::Round,
            join: LineJoin::Round,
            corner_radii,
        }
    }

    pub fn with_stroke_style(mut self, style: StrokeStyle) -> Self {
        self.style = style;
        self
    }

    pub fn with_cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    pub fn with_join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    pub fn with_corner_radii(mut self, corner_radii: Corners) -> Self {
        self.corner_radii = corner_radii;
        self
    }

    pub fn is_finite_valid(&self) -> bool {
        if self.points.len() < 2
            || !self.stroke_width.is_finite()
            || self.stroke_width <= 0.0
            || self.stroke_width > MAX_RECT_COORD
            || !self.color.a.is_finite()
            || self.color.a <= 0.0
        {
            return false;
        }
        let style_ok = match self.style {
            StrokeStyle::Solid => true,
            StrokeStyle::Dashed {
                dash_len,
                gap_len,
                phase,
            } => {
                dash_len.is_finite()
                    && dash_len > 0.0
                    && gap_len.is_finite()
                    && gap_len >= 0.0
                    && phase.is_finite()
            }
            StrokeStyle::Dotted {
                dot_radius,
                gap_len,
                phase,
            } => {
                dot_radius.is_finite()
                    && dot_radius > 0.0
                    && gap_len.is_finite()
                    && gap_len >= 0.0
                    && phase.is_finite()
            }
            StrokeStyle::Wavy {
                amplitude,
                wavelength,
                phase,
            } => {
                amplitude.is_finite()
                    && amplitude >= 0.0
                    && wavelength.is_finite()
                    && wavelength > 0.0
                    && phase.is_finite()
            }
        };
        style_ok
            && self.points.iter().all(|p| {
                p.x.is_finite()
                    && p.y.is_finite()
                    && p.x.abs() <= MAX_RECT_COORD
                    && p.y.abs() <= MAX_RECT_COORD
            })
    }

    /// Axis-aligned bounding box expanded by stroke width and wave amplitude.
    pub fn bounds(&self) -> Option<Rect> {
        if !self.is_finite_valid() {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in &self.points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let extra = self.stroke_width * 0.5
            + match self.style {
                StrokeStyle::Wavy { amplitude, .. } => amplitude,
                StrokeStyle::Dotted { dot_radius, .. } => dot_radius,
                _ => 0.0,
            };
        Some(Rect::from_xywh(
            min_x - extra,
            min_y - extra,
            (max_x - min_x) + 2.0 * extra,
            (max_y - min_y) + 2.0 * extra,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SceneNode {
    Quad(Quad),
    GlyphRun(GlyphRun),
    Shadow(Shadow),
    RoundedShadow(RoundedShadow),
    Image(ImageQuad),
    Path(VectorPath),
    PushClip(Rect),
    PopClip,
    PushTransform(Transform2D),
    PopTransform,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    nodes: Vec<SceneNode>,
    #[serde(default)]
    pub clear_color: Option<Rgba>,
}

impl Scene {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            clear_color: None,
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(cap),
            clear_color: None,
        }
    }

    pub fn set_clear_color(&mut self, color: Rgba) {
        self.clear_color = Some(color);
    }

    pub fn with_clear_color(mut self, color: Rgba) -> Self {
        self.clear_color = Some(color);
        self
    }

    pub fn push_quad(&mut self, quad: Quad) {
        self.nodes.push(SceneNode::Quad(quad));
    }

    pub fn push_text(&mut self, glyph_run: GlyphRun) {
        self.nodes.push(SceneNode::GlyphRun(glyph_run));
    }

    pub fn push_shadow(&mut self, shadow: Shadow) {
        self.nodes.push(SceneNode::Shadow(shadow));
    }

    pub fn push_rounded_shadow(&mut self, shadow: RoundedShadow) {
        self.nodes.push(SceneNode::RoundedShadow(shadow));
    }

    pub fn push_image(&mut self, image: ImageQuad) {
        self.nodes.push(SceneNode::Image(image));
    }

    pub fn push_path(&mut self, path: VectorPath) {
        self.nodes.push(SceneNode::Path(path));
    }

    /// Append `other` with every length multiplied by `k`, text included. Used to draw a part
    /// at a different zoom than the window. Transforms are copied unchanged.
    pub fn append_scaled(&mut self, other: &Scene, k: f32) {
        let point = |p: Point| Point::new(p.x * k, p.y * k);
        let rect = |r: Rect| r.scaled_by(k);
        let corners = |c: Corners| {
            Corners::new(
                c.top_left * k,
                c.top_right * k,
                c.bottom_right * k,
                c.bottom_left * k,
            )
        };
        let shadow = |s: &mut Shadow| {
            s.bounds = rect(s.bounds);
            s.offset = point(s.offset);
            s.blur *= k;
            s.spread *= k;
        };
        for node in &other.nodes {
            let mut node = node.clone();
            match &mut node {
                SceneNode::Quad(q) => {
                    q.bounds = rect(q.bounds);
                    let e = q.border_width;
                    q.border_width = Edges::new(e.top * k, e.right * k, e.bottom * k, e.left * k);
                    q.corner_radii = corners(q.corner_radii);
                }
                SceneNode::GlyphRun(run) => {
                    run.origin = point(run.origin);
                    run.bounds = rect(run.bounds);
                    run.font_size *= k;
                    run.letter_spacing *= k;
                    run.line_height = run.line_height.map(|h| h * k);
                }
                SceneNode::Shadow(s) => shadow(s),
                SceneNode::RoundedShadow(s) => {
                    shadow(&mut s.shadow);
                    s.corner_radii = corners(s.corner_radii);
                }
                SceneNode::Image(img) => {
                    img.bounds = rect(img.bounds);
                    img.corner_radii = corners(img.corner_radii);
                }
                SceneNode::Path(path) => {
                    path.points.iter_mut().for_each(|p| *p = point(*p));
                    path.stroke_width *= k;
                    path.corner_radii = corners(path.corner_radii);
                }
                SceneNode::PushClip(r) => *r = rect(*r),
                SceneNode::PopClip | SceneNode::PushTransform(_) | SceneNode::PopTransform => {}
            }
            self.nodes.push(node);
        }
    }

    pub fn push_transform(&mut self, transform: Transform2D) {
        self.nodes.push(SceneNode::PushTransform(transform));
    }

    pub fn pop_transform(&mut self) {
        self.nodes.push(SceneNode::PopTransform);
    }

    pub fn push_finite_quad(&mut self, quad: Quad) {
        if quad.bounds.is_finite()
            && quad.bounds.width() >= 0.0
            && quad.bounds.height() >= 0.0
        {
            self.push_quad(quad);
        }
    }

    pub fn push_finite_text(&mut self, glyph_run: GlyphRun) {
        if glyph_run.origin.x.is_finite()
            && glyph_run.origin.y.is_finite()
            && glyph_run.origin.x.abs() <= MAX_RECT_COORD
            && glyph_run.origin.y.abs() <= MAX_RECT_COORD
            && glyph_run.bounds.is_finite()
            && glyph_run.bounds.width() >= 0.0
            && glyph_run.bounds.height() >= 0.0
            && glyph_run.font_size.is_finite()
            && glyph_run.font_size >= 0.0
        {
            self.push_text(glyph_run);
        }
    }

    fn is_finite_shadow(shadow: &Shadow) -> bool {
        shadow.bounds.is_finite()
            && shadow.bounds.width() >= 0.0
            && shadow.bounds.height() >= 0.0
            && shadow.offset.x.is_finite()
            && shadow.offset.y.is_finite()
            && shadow.offset.x.abs() <= MAX_RECT_COORD
            && shadow.offset.y.abs() <= MAX_RECT_COORD
            && shadow.blur.is_finite()
            && shadow.blur >= 0.0
            && shadow.blur <= MAX_RECT_COORD
            && shadow.spread.is_finite()
            && shadow.spread.abs() <= MAX_RECT_COORD
            && (shadow.blur * 2.0 + shadow.spread.abs()).is_finite()
    }

    pub fn push_finite_shadow(&mut self, shadow: Shadow) {
        if Self::is_finite_shadow(&shadow) {
            self.push_shadow(shadow);
        }
    }

    pub fn push_finite_rounded_shadow(&mut self, rounded: RoundedShadow) {
        if Self::is_finite_shadow(&rounded.shadow) {
            self.push_rounded_shadow(rounded);
        }
    }

    pub fn push_finite_image(&mut self, image: ImageQuad) {
        if image.is_finite_valid() {
            self.push_image(image);
        }
    }

    pub fn push_finite_path(&mut self, path: VectorPath) {
        if path.is_finite_valid() {
            self.push_path(path);
        }
    }

    pub fn push_finite_transform(&mut self, transform: Transform2D) {
        if transform.is_finite() {
            self.push_transform(transform);
        }
    }

    pub fn push_clip(&mut self, rect: Rect) {
        self.nodes.push(SceneNode::PushClip(rect));
    }

    pub fn pop_clip(&mut self) {
        self.nodes.push(SceneNode::PopClip);
    }

    pub fn append(&mut self, other: &mut Scene) {
        if self.clear_color.is_none() {
            self.clear_color = other.clear_color;
        }
        self.nodes.append(&mut other.nodes);
    }

    pub fn nodes(&self) -> &[SceneNode] {
        &self.nodes
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn clear(&mut self) {
        self.nodes.clear();
        self.clear_color = None;
    }

    // Helper queries for testing and inspection:

    pub fn quads(&self) -> Vec<&Quad> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                SceneNode::Quad(q) => Some(q),
                _ => None,
            })
            .collect()
    }

    pub fn glyph_runs(&self) -> Vec<&GlyphRun> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                SceneNode::GlyphRun(g) => Some(g),
                _ => None,
            })
            .collect()
    }

    pub fn images(&self) -> Vec<&ImageQuad> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                SceneNode::Image(img) => Some(img),
                _ => None,
            })
            .collect()
    }

    pub fn paths(&self) -> Vec<&VectorPath> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                SceneNode::Path(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    pub fn rounded_shadows(&self) -> Vec<&RoundedShadow> {
        self.nodes
            .iter()
            .filter_map(|node| match node {
                SceneNode::RoundedShadow(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    pub fn all_text(&self) -> String {
        self.glyph_runs()
            .into_iter()
            .map(|g| g.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn contains_text(&self, needle: &str) -> bool {
        if self.glyph_runs().iter().any(|g| g.text.contains(needle)) {
            return true;
        }

        // Check if concatenated glyph runs on the same visual line contain the needle
        let mut current_y: Option<f32> = None;
        let mut line_buf = String::new();

        for run in self.glyph_runs() {
            if let Some(y) = current_y {
                if (run.origin.y - y).abs() > 1.0 {
                    if line_buf.contains(needle) {
                        return true;
                    }
                    line_buf.clear();
                    current_y = Some(run.origin.y);
                }
            } else {
                current_y = Some(run.origin.y);
            }
            line_buf.push_str(&run.text);
        }

        line_buf.contains(needle)
    }


    pub fn hit_test(&self, point: Point) -> Vec<&SceneNode> {
        let mut clip_stack: Vec<Rect> = Vec::new();
        let mut hits = Vec::new();
        for node in &self.nodes {
            match node {
                SceneNode::PushClip(rect) => clip_stack.push(*rect),
                SceneNode::PopClip => {
                    clip_stack.pop();
                }
                SceneNode::Quad(q)
                    if clip_stack.iter().all(|c| c.contains(point)) && q.bounds.contains(point) =>
                {
                    hits.push(node);
                }
                SceneNode::GlyphRun(g)
                    if clip_stack.iter().all(|c| c.contains(point)) && g.bounds.contains(point) =>
                {
                    hits.push(node);
                }
                SceneNode::Image(img)
                    if clip_stack.iter().all(|c| c.contains(point))
                        && img.bounds.contains(point) =>
                {
                    hits.push(node);
                }
                SceneNode::Path(path)
                    if clip_stack.iter().all(|c| c.contains(point))
                        && path.bounds().is_some_and(|b| b.contains(point)) =>
                {
                    hits.push(node);
                }
                _ => {}
            }
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scene_construction_and_query() {
        let mut scene = Scene::new();
        scene.push_quad(Quad::new(Rect::from_xywh(0.0, 0.0, 100.0, 100.0)).with_background(Rgba::white()));
        scene.push_text(GlyphRun::new(
            "Hello GPUI".to_string(),
            Point::new(10.0, 10.0),
            Rect::from_xywh(10.0, 10.0, 80.0, 20.0),
            Rgba::black(),
            14.0,
        ));

        assert_eq!(scene.quads().len(), 1);
        assert_eq!(scene.glyph_runs().len(), 1);
        assert!(scene.contains_text("Hello"));

        let hits = scene.hit_test(Point::new(15.0, 15.0));
        assert_eq!(hits.len(), 2); // Both quad and glyph run
    }

    #[test]
    fn test_scene_push_finite_helpers_filter_invalid_nodes() {
        use crate::render::geometry::Size;

        let mut scene = Scene::new();
        let valid_rect = Rect::from_xywh(10.0, 10.0, 50.0, 20.0);

        // Invalid quads (NaN, > MAX_RECT_COORD, negative dimension) dropped
        scene.push_finite_quad(Quad::new(Rect::new(Point::new(f32::NAN, 0.0), Size::new(10.0, 10.0))));
        scene.push_finite_quad(Quad::new(Rect::new(Point::new(1.0e16, 0.0), Size::new(10.0, 10.0))));
        scene.push_finite_quad(Quad::new(Rect::new(Point::zero(), Size::new(-1.0, 10.0))));
        assert!(scene.is_empty());

        // Valid quad pushed
        scene.push_finite_quad(Quad::new(valid_rect).with_background(Rgba::white()));
        assert_eq!(scene.quads().len(), 1);

        // Invalid text (negative font_size, Inf origin, NaN bounds) dropped
        scene.push_finite_text(GlyphRun::new(
            "bad".to_string(),
            Point::new(0.0, 0.0),
            valid_rect,
            Rgba::black(),
            -1.0,
        ));
        scene.push_finite_text(GlyphRun::new(
            "bad".to_string(),
            Point::new(f32::INFINITY, 0.0),
            valid_rect,
            Rgba::black(),
            12.0,
        ));
        assert_eq!(scene.glyph_runs().len(), 0);

        // Valid text pushed
        scene.push_finite_text(GlyphRun::new(
            "ok".to_string(),
            Point::new(10.0, 10.0),
            valid_rect,
            Rgba::black(),
            12.0,
        ));
        assert_eq!(scene.glyph_runs().len(), 1);

        // Invalid shadows (NaN offset, negative blur, negative width) dropped
        scene.push_finite_shadow(Shadow {
            bounds: valid_rect,
            offset: Point::new(f32::NAN, 2.0),
            blur: 4.0,
            spread: 0.0,
            color: Rgba::black(),
        });
        scene.push_finite_shadow(Shadow {
            bounds: valid_rect,
            offset: Point::new(0.0, 2.0),
            blur: -1.0,
            spread: 0.0,
            color: Rgba::black(),
        });
        scene.push_finite_shadow(Shadow {
            bounds: valid_rect,
            offset: Point::new(0.0, 2.0),
            blur: f32::MAX,
            spread: 0.0,
            color: Rgba::black(),
        });
        scene.push_finite_shadow(Shadow {
            bounds: valid_rect,
            offset: Point::new(0.0, 2.0),
            blur: 4.0,
            spread: f32::MAX,
            color: Rgba::black(),
        });
        assert_eq!(scene.nodes().len(), 2);

        // Valid shadow pushed
        scene.push_finite_shadow(Shadow {
            bounds: valid_rect,
            offset: Point::new(0.0, 2.0),
            blur: 4.0,
            spread: 0.0,
            color: Rgba::black(),
        });
        assert_eq!(scene.nodes().len(), 3);
    }

    #[test]
    fn test_scene_extended_primitives_image_path_rounded_shadow_transform_clear_color() {
        let mut scene = Scene::new().with_clear_color(Rgba::from_hex("#1e1e1e").unwrap());
        assert_eq!(scene.clear_color, Some(Rgba::from_hex("#1e1e1e").unwrap()));

        let pixels = vec![255u8; 4 * 4 * 4];
        let img_data = ImageData::from_rgba8(4, 4, pixels).expect("valid RGBA8");
        assert!(ImageData::from_rgba8(0, 4, vec![]).is_none());
        assert!(ImageData::from_rgba8(4, 4, vec![0; 10]).is_none());

        scene.push_finite_image(
            ImageQuad::new(Rect::from_xywh(10.0, 10.0, 16.0, 16.0), img_data.clone())
                .with_tint(Rgba::from_hex("#007acc").unwrap())
                .with_opacity(0.8)
                .with_corner_radius(3.0),
        );
        assert_eq!(scene.images().len(), 1);
        assert_eq!(scene.hit_test(Point::new(15.0, 15.0)).len(), 1);

        let squiggle = VectorPath::wavy_underline(
            Point::new(10.0, 40.0),
            60.0,
            Rgba::from_hex("#f14c4c").unwrap(),
            1.2,
            1.5,
            6.0,
        );
        scene.push_finite_path(squiggle);
        let dashed_box = VectorPath::dashed_rect(
            Rect::from_xywh(100.0, 10.0, 50.0, 30.0),
            Corners::all(6.0),
            Rgba::white(),
            1.0,
            4.0,
            3.0,
        );
        assert!(dashed_box.points.len() > 8);
        scene.push_finite_path(dashed_box);
        assert_eq!(scene.paths().len(), 2);

        let rshadow = Shadow::new(
            Rect::from_xywh(20.0, 20.0, 80.0, 40.0),
            Point::new(0.0, 4.0),
            8.0,
            0.0,
            Rgba::new(0.0, 0.0, 0.0, 0.5),
        )
        .with_corner_radii(Corners::new(4.0, 6.0, 8.0, 10.0));
        scene.push_finite_rounded_shadow(rshadow);
        assert_eq!(scene.rounded_shadows().len(), 1);

        scene.push_finite_transform(Transform2D::rotate_around(0.5, Point::new(50.0, 50.0)));
        scene.push_text(
            GlyphRun::new(
                "decorated".to_string(),
                Point::new(40.0, 40.0),
                Rect::from_xywh(40.0, 40.0, 80.0, 20.0),
                Rgba::white(),
                14.0,
            )
            .with_decorations(true, true, true)
            .with_line_height(22.0)
            .with_tab_size(8),
        );
        scene.pop_transform();

        let run = scene.glyph_runs()[0];
        assert!(run.underline && run.strikethrough && run.overline);
        assert_eq!(run.line_height, Some(22.0));
        assert_eq!(run.tab_size, Some(8));

        // Serde roundtrip verifies ImageData Arc<Vec<u8>> and all new SceneNode variants
        let json = serde_json::to_string(&scene).expect("serialize scene");
        let back: Scene = serde_json::from_str(&json).expect("deserialize scene");
        assert_eq!(scene, back);
    }
}
