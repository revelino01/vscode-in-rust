//! Hardware GPU render surface (`wgpu` + `cosmic-text`) and pure-Rust scene batching/clip/atlas primitives.

use crate::render::geometry::{Corners, Rect, MAX_RECT_COORD};
#[cfg(feature = "desktop")]
use crate::render::scene::GlyphRun;
use crate::render::scene::{Quad, Scene, SceneNode, Shadow};
use std::collections::HashMap;

#[cfg(feature = "desktop")]
use crate::render::geometry::Size;
#[cfg(feature = "desktop")]
use crate::render::surface::RenderSurface;
#[cfg(feature = "desktop")]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// Default glyph atlas texture dimension (width & height in texels).
/// Sized at 2048x2048 (16 MB RGBA8) so 2x/3x HiDPI Retina glyphs (4x–9x area)
/// fit comfortably without triggering mid-frame atlas resets.
pub const DEFAULT_ATLAS_SIZE: u32 = 2048;

/// Sanitize a HiDPI scale factor, falling back to `1.0` when non-finite or non-positive.
pub fn sanitize_scale_factor(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// Clamp `Corners` radii so each corner radius is finite, non-negative, and `<= min(width, height) / 2.0`.
pub fn clamp_corner_radii(radii: Corners, width: f32, height: f32) -> [f32; 4] {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return [0.0; 4];
    }
    let max_r = (width.min(height) * 0.5).max(0.0);
    let clamp_one = |r: f32| -> f32 {
        if r.is_finite() {
            r.clamp(0.0, max_r)
        } else {
            0.0
        }
    };
    [
        clamp_one(radii.top_left),
        clamp_one(radii.top_right),
        clamp_one(radii.bottom_right),
        clamp_one(radii.bottom_left),
    ]
}

/// Nested intersection clip stack matching `SceneNode::PushClip` / `SceneNode::PopClip`.
#[derive(Debug, Clone)]
pub struct ClipStack {
    viewport: Rect,
    stack: Vec<Rect>,
}

impl ClipStack {
    pub fn new(viewport: Rect) -> Self {
        let safe_viewport = if viewport.is_finite_positive() {
            viewport
        } else {
            Rect::zero()
        };
        Self {
            viewport: safe_viewport,
            stack: Vec::new(),
        }
    }

    pub fn set_viewport(&mut self, viewport: Rect) {
        self.viewport = if viewport.is_finite_positive() {
            viewport
        } else {
            Rect::zero()
        };
        self.stack.clear();
    }

    /// Push a clip rectangle, intersecting with the current active clip (or viewport).
    /// Non-finite or disjoint rectangles clamp to a zero-area clip so matching `pop()` stays balanced.
    pub fn push(&mut self, rect: Rect) {
        let base = self.current();
        let next = if rect.is_finite_positive() && base.is_finite_positive() {
            base.intersect(&rect).unwrap_or_else(Rect::zero)
        } else {
            Rect::zero()
        };
        self.stack.push(next);
    }

    /// Pop the top clip rectangle. Unbalanced pops on an empty stack are a safe no-op.
    pub fn pop(&mut self) {
        let _ = self.stack.pop();
    }

    /// Active clip rectangle in logical coordinates.
    pub fn current(&self) -> Rect {
        self.stack.last().copied().unwrap_or(self.viewport)
    }

    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    pub fn is_empty_clip(&self) -> bool {
        !self.current().is_finite_positive()
    }

    /// Compute a hardware `wgpu::RenderPass::set_scissor_rect` `[x, y, width, height]`
    /// in physical framebuffer pixels, clamped to `[0..fb_width, 0..fb_height]`.
    /// Returns `None` when the clip area is zero or entirely offscreen (caller should skip draw).
    pub fn scissor_rect(&self, scale_factor: f32, fb_width: u32, fb_height: u32) -> Option<[u32; 4]> {
        if fb_width == 0 || fb_height == 0 {
            return None;
        }
        let cur = self.current();
        if !cur.is_finite_positive() {
            return None;
        }
        let scale = sanitize_scale_factor(scale_factor);
        let fw = fb_width as f32;
        let fh = fb_height as f32;

        let x0 = (cur.min_x() * scale).floor().clamp(0.0, fw) as u32;
        let y0 = (cur.min_y() * scale).floor().clamp(0.0, fh) as u32;
        let x1 = (cur.max_x() * scale).ceil().clamp(0.0, fw) as u32;
        let y1 = (cur.max_y() * scale).ceil().clamp(0.0, fh) as u32;

        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some([x0, y0, x1 - x0, y1 - y0])
        }
    }
}

/// Global viewport uniform passed to all WGSL vertex/fragment shaders.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "desktop", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct GlobalsUniform {
    /// `[physical_width, physical_height, scale_factor, 0.0]`
    pub viewport: [f32; 4],
}

/// GPU instance payload for `SceneNode::Quad` in physical pixel coordinates.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "desktop", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct QuadInstance {
    /// `[x, y, width, height]` in physical pixels
    pub bounds: [f32; 4],
    /// `[r, g, b, a]` fill color
    pub bg_color: [f32; 4],
    /// `[r, g, b, a]` border color
    pub border_color: [f32; 4],
    /// `[top, right, bottom, left]` in physical pixels
    pub border_widths: [f32; 4],
    /// `[top_left, top_right, bottom_right, bottom_left]` clamped in physical pixels
    pub corner_radii: [f32; 4],
}

impl QuadInstance {
    /// Convert a logical `SceneNode::Quad` into a physical-pixel `QuadInstance`.
    /// Returns `None` for non-finite or zero/negative-area bounds.
    pub fn from_quad(quad: &Quad, scale_factor: f32) -> Option<Self> {
        if !quad.bounds.is_finite_positive() {
            return None;
        }
        let scale = sanitize_scale_factor(scale_factor);
        let x = quad.bounds.min_x() * scale;
        let y = quad.bounds.min_y() * scale;
        let w = quad.bounds.width() * scale;
        let h = quad.bounds.height() * scale;
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            return None;
        }

        let bg_color = quad
            .background
            .map_or([0.0; 4], |c| [c.r, c.g, c.b, c.a]);
        let border_color = quad
            .border_color
            .map_or([0.0; 4], |c| [c.r, c.g, c.b, c.a]);

        let sanitize_edge = |v: f32| -> f32 {
            if v.is_finite() && v > 0.0 {
                (v * scale).min(w.min(h))
            } else {
                0.0
            }
        };
        let border_widths = [
            sanitize_edge(quad.border_width.top),
            sanitize_edge(quad.border_width.right),
            sanitize_edge(quad.border_width.bottom),
            sanitize_edge(quad.border_width.left),
        ];

        let scaled_corners = Corners::new(
            quad.corner_radii.top_left * scale,
            quad.corner_radii.top_right * scale,
            quad.corner_radii.bottom_right * scale,
            quad.corner_radii.bottom_left * scale,
        );
        let corner_radii = clamp_corner_radii(scaled_corners, w, h);

        Some(Self {
            bounds: [x, y, w, h],
            bg_color,
            border_color,
            border_widths,
            corner_radii,
        })
    }

    pub fn is_visible(&self) -> bool {
        let has_bg = self.bg_color[3] > 0.0;
        let has_border = self.border_color[3] > 0.0
            && self.border_widths.iter().any(|&w| w > 0.0);
        has_bg || has_border
    }
}

/// GPU instance payload for `SceneNode::Shadow` in physical pixel coordinates.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "desktop", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct ShadowInstance {
    /// Expanded outer quad `[x, y, width, height]` in physical pixels
    pub bounds: [f32; 4],
    /// Core shadow box `[x, y, width, height]` after offset & spread in physical pixels
    pub shadow_rect: [f32; 4],
    /// `[r, g, b, a]`
    pub color: [f32; 4],
    /// `[blur_px, spread_px, corner_radius_px, 0.0]`
    pub params: [f32; 4],
}

impl ShadowInstance {
    /// Convert a logical `SceneNode::Shadow` into a physical-pixel `ShadowInstance`.
    /// Safely handles `blur == 0.0`, negative `spread`, and non-finite inputs without panicking.
    pub fn from_shadow(shadow: &Shadow, scale_factor: f32) -> Option<Self> {
        if !shadow.bounds.is_finite_positive()
            || !shadow.offset.x.is_finite()
            || !shadow.offset.y.is_finite()
            || shadow.offset.x.abs() > MAX_RECT_COORD
            || shadow.offset.y.abs() > MAX_RECT_COORD
            || !shadow.blur.is_finite()
            || shadow.blur > MAX_RECT_COORD
            || !shadow.spread.is_finite()
            || shadow.spread.abs() > MAX_RECT_COORD
            || !shadow.color.a.is_finite()
            || shadow.color.a <= 0.0
        {
            return None;
        }
        let scale = sanitize_scale_factor(scale_factor);
        let raw_blur = shadow.blur.max(0.0);
        if !(raw_blur * 2.0 + shadow.spread.abs()).is_finite() {
            return None;
        }
        let blur = raw_blur * scale;
        let spread = shadow.spread * scale;
        if !blur.is_finite()
            || !spread.is_finite()
            || blur > MAX_RECT_COORD
            || spread.abs() > MAX_RECT_COORD
            || !(blur * 2.0 + spread.abs()).is_finite()
        {
            return None;
        }

        let core_w = shadow.bounds.width() * scale + 2.0 * spread;
        let core_h = shadow.bounds.height() * scale + 2.0 * spread;
        if !core_w.is_finite() || !core_h.is_finite() || core_w <= 0.0 || core_h <= 0.0 {
            return None;
        }

        let core_x = (shadow.bounds.min_x() + shadow.offset.x) * scale - spread;
        let core_y = (shadow.bounds.min_y() + shadow.offset.y) * scale - spread;
        if !core_x.is_finite() || !core_y.is_finite() {
            return None;
        }

        let pad = blur.max(1.0);
        let outer_x = core_x - pad;
        let outer_y = core_y - pad;
        let outer_w = core_w + 2.0 * pad;
        let outer_h = core_h + 2.0 * pad;
        let corner_radius = (4.0 * scale).min(core_w.min(core_h) * 0.5);
        if !outer_x.is_finite()
            || !outer_y.is_finite()
            || !outer_w.is_finite()
            || !outer_h.is_finite()
            || outer_w <= 0.0
            || outer_h <= 0.0
            || !corner_radius.is_finite()
        {
            return None;
        }

        Some(Self {
            bounds: [outer_x, outer_y, outer_w, outer_h],
            shadow_rect: [core_x, core_y, core_w, core_h],
            color: [shadow.color.r, shadow.color.g, shadow.color.b, shadow.color.a],
            params: [blur, spread, corner_radius, 0.0],
        })
    }
}

/// GPU instance payload for a single rasterized glyph quad in physical pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "desktop", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub struct GlyphInstance {
    /// `[x, y, width, height]` in physical pixels
    pub pos_size: [f32; 4],
    /// `[u0, v0, u1, v1]` normalized atlas coordinates
    pub uv_rect: [f32; 4],
    /// `[r, g, b, a]`
    pub color: [f32; 4],
    /// `[is_color (1.0 or 0.0), 0.0, 0.0, 0.0]`
    pub mode: [f32; 4],
}

/// Cache key identifying a rasterized glyph in the atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphCacheKey {
    pub font_id: u64,
    pub glyph_id: u16,
    pub font_size_bits: u32,
    pub x_bin: u8,
    pub y_bin: u8,
    pub flags: u8,
}

/// Atlas placement record for a cached glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphAtlasRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub is_color: bool,
    pub last_used_frame: u64,
}

impl GlyphAtlasRect {
    pub fn uv_rect(&self, atlas_width: u32, atlas_height: u32) -> [f32; 4] {
        if atlas_width == 0 || atlas_height == 0 || self.width == 0 || self.height == 0 {
            return [0.0; 4];
        }
        let aw = atlas_width as f32;
        let ah = atlas_height as f32;
        [
            self.x as f32 / aw,
            self.y as f32 / ah,
            (self.x + self.width) as f32 / aw,
            (self.y + self.height) as f32 / ah,
        ]
    }
}

/// Result of attempting to fetch or insert a glyph into `GlyphAtlasAllocator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtlasInsertResult {
    Hit(GlyphAtlasRect),
    Allocated(GlyphAtlasRect),
    AllocatedAfterReset(GlyphAtlasRect),
    TooLarge,
}

/// Pure-Rust shelf-packing glyph atlas allocator with frame-aware hit tracking and overflow reset.
#[derive(Debug, Clone)]
pub struct GlyphAtlasAllocator {
    width: u32,
    height: u32,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    frame_counter: u64,
    hit_count: u64,
    miss_count: u64,
    reset_count: u64,
    entries: HashMap<GlyphCacheKey, GlyphAtlasRect>,
}

impl Default for GlyphAtlasAllocator {
    fn default() -> Self {
        Self::new(DEFAULT_ATLAS_SIZE, DEFAULT_ATLAS_SIZE)
    }
}

impl GlyphAtlasAllocator {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.max(16);
        let h = height.max(16);
        Self {
            width: w,
            height: h,
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
            frame_counter: 0,
            hit_count: 0,
            miss_count: 0,
            reset_count: 0,
            entries: HashMap::new(),
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn hit_count(&self) -> u64 {
        self.hit_count
    }

    pub fn miss_count(&self) -> u64 {
        self.miss_count
    }

    pub fn reset_count(&self) -> u64 {
        self.reset_count
    }

    pub fn get(&mut self, key: &GlyphCacheKey) -> Option<GlyphAtlasRect> {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used_frame = self.frame_counter;
            self.hit_count = self.hit_count.saturating_add(1);
            Some(*entry)
        } else {
            None
        }
    }

    pub fn insert(
        &mut self,
        key: GlyphCacheKey,
        glyph_width: u32,
        glyph_height: u32,
        left: i32,
        top: i32,
        is_color: bool,
    ) -> AtlasInsertResult {
        if let Some(existing) = self.get(&key) {
            return AtlasInsertResult::Hit(existing);
        }
        self.miss_count = self.miss_count.saturating_add(1);

        // Zero-area glyphs (e.g. spaces) occupy no atlas texels.
        if glyph_width == 0 || glyph_height == 0 {
            let rect = GlyphAtlasRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                left,
                top,
                is_color,
                last_used_frame: self.frame_counter,
            };
            self.entries.insert(key, rect);
            return AtlasInsertResult::Allocated(rect);
        }

        // Leave 1px padding around every glyph to avoid filtering bleed.
        let fits_width = matches!(glyph_width.checked_add(2), Some(w) if w <= self.width);
        let fits_height = matches!(glyph_height.checked_add(2), Some(h) if h <= self.height);
        if !fits_width || !fits_height {
            return AtlasInsertResult::TooLarge;
        }

        if let Some(rect) = self.try_allocate(glyph_width, glyph_height, left, top, is_color) {
            self.entries.insert(key, rect);
            return AtlasInsertResult::Allocated(rect);
        }

        // Atlas is full: clear stale entries and start from the top shelf.
        self.reset();
        if let Some(rect) = self.try_allocate(glyph_width, glyph_height, left, top, is_color) {
            self.entries.insert(key, rect);
            AtlasInsertResult::AllocatedAfterReset(rect)
        } else {
            AtlasInsertResult::TooLarge
        }
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        self.cursor_x = 1;
        self.cursor_y = 1;
        self.row_height = 0;
        self.reset_count = self.reset_count.saturating_add(1);
    }

    fn try_allocate(
        &mut self,
        glyph_width: u32,
        glyph_height: u32,
        left: i32,
        top: i32,
        is_color: bool,
    ) -> Option<GlyphAtlasRect> {
        if self.cursor_x.saturating_add(glyph_width).saturating_add(1) > self.width {
            self.cursor_x = 1;
            self.cursor_y = self
                .cursor_y
                .saturating_add(self.row_height.saturating_add(1));
            self.row_height = 0;
        }
        if self.cursor_y.saturating_add(glyph_height).saturating_add(1) > self.height {
            return None;
        }
        let rect = GlyphAtlasRect {
            x: self.cursor_x,
            y: self.cursor_y,
            width: glyph_width,
            height: glyph_height,
            left,
            top,
            is_color,
            last_used_frame: self.frame_counter,
        };
        self.cursor_x = self.cursor_x.saturating_add(glyph_width.saturating_add(1));
        self.row_height = self.row_height.max(glyph_height);
        Some(rect)
    }
}

/// Ordered GPU draw command produced by scene batching.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCommand {
    SetScissor(Option<[u32; 4]>),
    DrawQuads(Vec<QuadInstance>),
    DrawShadows(Vec<ShadowInstance>),
    DrawGlyphs(Vec<GlyphInstance>),
}

/// Telemetry counters for a single rendered frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderFrameStats {
    pub quad_count: usize,
    pub shadow_count: usize,
    pub glyph_count: usize,
    pub draw_calls: usize,
    pub scissor_changes: usize,
    pub atlas_resets: u64,
    pub skipped_clipped: usize,
}

/// Pure-Rust scene batcher preserving z-order across `Quad`, `Shadow`, `PushClip`, and `PopClip`.
#[derive(Debug, Default)]
pub struct SceneBatchBuilder {
    pub commands: Vec<DrawCommand>,
    pub stats: RenderFrameStats,
    active_scissor: Option<Option<[u32; 4]>>,
}

impl SceneBatchBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn build_non_text(
        scene: &Scene,
        logical_viewport: Rect,
        scale_factor: f32,
        fb_width: u32,
        fb_height: u32,
    ) -> Self {
        let mut builder = Self::new();
        let mut clips = ClipStack::new(logical_viewport);
        for node in scene.nodes() {
            match node {
                SceneNode::PushClip(rect) => clips.push(*rect),
                SceneNode::PopClip => clips.pop(),
                SceneNode::Quad(quad) => {
                    let scissor = clips.scissor_rect(scale_factor, fb_width, fb_height);
                    if scissor.is_none() {
                        builder.stats.skipped_clipped += 1;
                        continue;
                    }
                    if let Some(inst) = QuadInstance::from_quad(quad, scale_factor) {
                        if inst.is_visible() {
                            builder.push_quad(inst, scissor);
                        }
                    }
                }
                SceneNode::Shadow(shadow) => {
                    let scissor = clips.scissor_rect(scale_factor, fb_width, fb_height);
                    if scissor.is_none() {
                        builder.stats.skipped_clipped += 1;
                        continue;
                    }
                    if let Some(inst) = ShadowInstance::from_shadow(shadow, scale_factor) {
                        builder.push_shadow(inst, scissor);
                    }
                }
                SceneNode::GlyphRun(_) => {}
            }
        }
        builder
    }

    pub fn ensure_scissor(&mut self, scissor: Option<[u32; 4]>) {
        if self.active_scissor != Some(scissor) {
            self.active_scissor = Some(scissor);
            self.commands.push(DrawCommand::SetScissor(scissor));
            self.stats.scissor_changes += 1;
        }
    }

    pub fn push_quad(&mut self, inst: QuadInstance, scissor: Option<[u32; 4]>) {
        self.ensure_scissor(scissor);
        self.stats.quad_count += 1;
        if let Some(DrawCommand::DrawQuads(ref mut vec)) = self.commands.last_mut() {
            vec.push(inst);
        } else {
            self.commands.push(DrawCommand::DrawQuads(vec![inst]));
            self.stats.draw_calls += 1;
        }
    }

    pub fn push_shadow(&mut self, inst: ShadowInstance, scissor: Option<[u32; 4]>) {
        self.ensure_scissor(scissor);
        self.stats.shadow_count += 1;
        if let Some(DrawCommand::DrawShadows(ref mut vec)) = self.commands.last_mut() {
            vec.push(inst);
        } else {
            self.commands.push(DrawCommand::DrawShadows(vec![inst]));
            self.stats.draw_calls += 1;
        }
    }

    pub fn push_glyph(&mut self, inst: GlyphInstance, scissor: Option<[u32; 4]>) {
        self.ensure_scissor(scissor);
        self.stats.glyph_count += 1;
        if let Some(DrawCommand::DrawGlyphs(ref mut vec)) = self.commands.last_mut() {
            vec.push(inst);
        } else {
            self.commands.push(DrawCommand::DrawGlyphs(vec![inst]));
            self.stats.draw_calls += 1;
        }
    }

    /// Force a break in the current glyph batch (used when the atlas resets mid-frame).
    pub fn split_glyph_batch(&mut self) {
        self.active_scissor = None;
    }
}

/// WGSL shader for instanced SDF rounded-corner quads with asymmetric borders.
pub const QUAD_WGSL: &str = r#"
struct Uniforms {
    viewport: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u_globals: Uniforms;

struct QuadIn {
    @location(0) bounds: vec4<f32>,
    @location(1) bg_color: vec4<f32>,
    @location(2) border_color: vec4<f32>,
    @location(3) border_widths: vec4<f32>,
    @location(4) corner_radii: vec4<f32>,
};

struct QuadOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) size: vec2<f32>,
    @location(2) bg_color: vec4<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) border_widths: vec4<f32>,
    @location(5) corner_radii: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) v_idx: u32, inst: QuadIn) -> QuadOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0)
    );
    let unit = corners[v_idx];
    let px = inst.bounds.xy + unit * inst.bounds.zw;
    let ndc_x = (px.x / max(u_globals.viewport.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u_globals.viewport.y, 1.0)) * 2.0;

    var out: QuadOut;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.local_pos = unit * inst.bounds.zw;
    out.size = inst.bounds.zw;
    out.bg_color = inst.bg_color;
    out.border_color = inst.border_color;
    out.border_widths = inst.border_widths;
    out.corner_radii = inst.corner_radii;
    return out;
}

fn sd_rounded_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: QuadOut) -> @location(0) vec4<f32> {
    let half_size = 0.5 * in.size;
    let p = in.local_pos - half_size;

    var r = in.corner_radii.x;
    if (p.x >= 0.0) {
        r = select(in.corner_radii.y, in.corner_radii.z, p.y >= 0.0);
    } else {
        r = select(in.corner_radii.x, in.corner_radii.w, p.y >= 0.0);
    }

    let dist_outer = sd_rounded_box(p, half_size, r);
    let outer_alpha = 1.0 - smoothstep(-0.5, 0.5, dist_outer);
    if (outer_alpha <= 0.0) {
        discard;
    }

    let bw = in.border_widths; // top, right, bottom, left
    let has_border = (in.border_color.a > 0.0) && (bw.x + bw.y + bw.z + bw.w > 0.0);

    let bg_pm = vec4<f32>(in.bg_color.rgb * in.bg_color.a, in.bg_color.a);
    if (!has_border) {
        return bg_pm * outer_alpha;
    }

    let inner_min = vec2<f32>(bw.w, bw.x);
    let inner_max = in.size - vec2<f32>(bw.y, bw.z);
    let inner_size = max(inner_max - inner_min, vec2<f32>(0.0));
    let border_pm = vec4<f32>(in.border_color.rgb * in.border_color.a, in.border_color.a);

    if (inner_size.x <= 0.0 || inner_size.y <= 0.0) {
        return border_pm * outer_alpha;
    }

    let inner_center = 0.5 * (inner_min + inner_max);
    let inner_half = 0.5 * inner_size;
    let inner_p = in.local_pos - inner_center;
    let max_adj_bw = max(
        select(bw.w, bw.y, p.x >= 0.0),
        select(bw.x, bw.z, p.y >= 0.0)
    );
    let inner_r = max(r - max_adj_bw, 0.0);
    let dist_inner = sd_rounded_box(inner_p, inner_half, inner_r);
    let inner_fill = 1.0 - smoothstep(-0.5, 0.5, dist_inner);

    return mix(border_pm, bg_pm, inner_fill) * outer_alpha;
}
"#;

/// WGSL shader for soft drop shadows (`SceneNode::Shadow`).
pub const SHADOW_WGSL: &str = r#"
struct Uniforms {
    viewport: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u_globals: Uniforms;

struct ShadowIn {
    @location(0) bounds: vec4<f32>,
    @location(1) shadow_rect: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,
};

struct ShadowOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) frag_px: vec2<f32>,
    @location(1) shadow_rect: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) v_idx: u32, inst: ShadowIn) -> ShadowOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0)
    );
    let unit = corners[v_idx];
    let px = inst.bounds.xy + unit * inst.bounds.zw;
    let ndc_x = (px.x / max(u_globals.viewport.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u_globals.viewport.y, 1.0)) * 2.0;

    var out: ShadowOut;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.frag_px = px;
    out.shadow_rect = inst.shadow_rect;
    out.color = inst.color;
    out.params = inst.params;
    return out;
}

fn sd_rounded_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r, r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: ShadowOut) -> @location(0) vec4<f32> {
    let center = in.shadow_rect.xy + 0.5 * in.shadow_rect.zw;
    let half_ext = 0.5 * in.shadow_rect.zw;
    let d = sd_rounded_box(in.frag_px - center, half_ext, in.params.z);
    let blur = in.params.x;

    var coverage: f32 = 0.0;
    if (blur <= 0.001) {
        coverage = 1.0 - smoothstep(-0.5, 0.5, d);
    } else {
        let t = 1.0 - smoothstep(-0.5, 1.0, d / blur);
        coverage = t * t;
    }

    let a = in.color.a * coverage;
    if (a <= 0.0) {
        discard;
    }
    return vec4<f32>(in.color.rgb * a, a);
}
"#;

/// WGSL shader for glyph atlas quads (alpha-masked text and full-color emoji).
pub const GLYPH_WGSL: &str = r#"
struct Uniforms {
    viewport: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u_globals: Uniforms;

@group(1) @binding(0)
var t_atlas: texture_2d<f32>;

@group(1) @binding(1)
var s_atlas: sampler;

struct GlyphIn {
    @location(0) pos_size: vec4<f32>,
    @location(1) uv_rect: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) mode: vec4<f32>,
};

struct GlyphOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) mode: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) v_idx: u32, inst: GlyphIn) -> GlyphOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0)
    );
    let unit = corners[v_idx];
    let px = inst.pos_size.xy + unit * inst.pos_size.zw;
    let ndc_x = (px.x / max(u_globals.viewport.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u_globals.viewport.y, 1.0)) * 2.0;

    var out: GlyphOut;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = mix(inst.uv_rect.xy, inst.uv_rect.zw, unit);
    out.color = inst.color;
    out.mode = inst.mode;
    return out;
}

@fragment
fn fs_main(in: GlyphOut) -> @location(0) vec4<f32> {
    let texel = textureSample(t_atlas, s_atlas, in.uv);
    if (in.mode.x > 0.5) {
        let a = texel.a * in.color.a;
        return vec4<f32>(texel.rgb * a, a);
    } else {
        let a = texel.a * in.color.a;
        return vec4<f32>(in.color.rgb * a, a);
    }
}
"#;

// ============================================================================
// Desktop-Gated Hardware GPU + cosmic-text Implementation
// ============================================================================

#[cfg(feature = "desktop")]
mod desktop_impl {
    use super::*;
    use crate::render::codicons::{CODICON_FONT_BYTES, SETI_FONT_BYTES};
    use crate::render::font::{
        default_monospace_font_family, default_ui_font_family, parse_css_font_features,
        parse_font_family_list, FontLigatures, FontMetrics, SharedTextMeasurer, TextMeasureSpec,
        TextMeasurer,
    };
    use cosmic_text::{
        Attrs, Buffer, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, Style,
        SwashCache, SwashContent, Weight, Wrap,
    };
    use parking_lot::Mutex;
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
    use std::sync::OnceLock;
    use unicode_segmentation::UnicodeSegmentation;
    use wgpu::util::DeviceExt;

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    enum ResolvedFamily {
        Named(String),
        Monospace,
        SansSerif,
        Serif,
        Cursive,
        Fantasy,
    }

    impl ResolvedFamily {
        fn as_cosmic(&self) -> Family<'_> {
            match self {
                Self::Named(n) => Family::Name(n.as_str()),
                Self::Monospace => Family::Monospace,
                Self::SansSerif => Family::SansSerif,
                Self::Serif => Family::Serif,
                Self::Cursive => Family::Cursive,
                Self::Fantasy => Family::Fantasy,
            }
        }
    }

    fn find_installed_family(
        db: &cosmic_text::fontdb::Database,
        candidate: &str,
    ) -> Option<String> {
        for face in db.faces() {
            for (fam, _) in &face.families {
                if fam.eq_ignore_ascii_case(candidate) {
                    return Some(fam.clone());
                }
            }
        }
        None
    }

    fn resolve_family_spec(
        db: &cosmic_text::fontdb::Database,
        cache: &mut HashMap<String, ResolvedFamily>,
        raw_spec: &str,
    ) -> ResolvedFamily {
        if let Some(hit) = cache.get(raw_spec) {
            return hit.clone();
        }
        let resolved = resolve_family_spec_uncached(db, raw_spec);
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(raw_spec.to_string(), resolved.clone());
        resolved
    }

    fn resolve_family_spec_uncached(
        db: &cosmic_text::fontdb::Database,
        raw_spec: &str,
    ) -> ResolvedFamily {
        let candidates = parse_font_family_list(raw_spec);
        for candidate in candidates {
            let lower = candidate.to_ascii_lowercase();
            match lower.as_str() {
                "monospace" => return ResolvedFamily::Monospace,
                "sans-serif" | "system-ui" | "-apple-system" | "blinkmacsystemfont" => {
                    return ResolvedFamily::SansSerif;
                }
                "serif" => return ResolvedFamily::Serif,
                "cursive" => return ResolvedFamily::Cursive,
                "fantasy" => return ResolvedFamily::Fantasy,
                _ => {
                    if let Some(exact) = find_installed_family(db, &candidate) {
                        return ResolvedFamily::Named(exact);
                    }
                }
            }
        }
        ResolvedFamily::Monospace
    }

    /// Construct a `cosmic_text::FontSystem` with bundled Codicon & Seti fonts loaded and
    /// platform-default UI/monospace fallbacks configured identically for shaping and measuring.
    pub fn create_configured_font_system() -> FontSystem {
        let mut font_system = FontSystem::new();
        font_system.db_mut().load_font_data(CODICON_FONT_BYTES.to_vec());
        font_system.db_mut().load_font_data(SETI_FONT_BYTES.to_vec());

        let ui_candidates = parse_font_family_list(default_ui_font_family());
        for candidate in ui_candidates {
            if let Some(found) = find_installed_family(font_system.db(), &candidate) {
                font_system.db_mut().set_sans_serif_family(found);
                break;
            }
        }
        let mono_candidates = parse_font_family_list(default_monospace_font_family());
        for candidate in mono_candidates {
            if let Some(found) = find_installed_family(font_system.db(), &candidate) {
                font_system.db_mut().set_monospace_family(found);
                break;
            }
        }
        font_system
    }

    fn build_font_features(ligatures: &FontLigatures) -> FontFeatures {
        let mut features = FontFeatures::new();
        match ligatures {
            FontLigatures::Disabled => {
                features.disable(FeatureTag::STANDARD_LIGATURES);
                features.disable(FeatureTag::CONTEXTUAL_LIGATURES);
                features.disable(FeatureTag::CONTEXTUAL_ALTERNATES);
            }
            FontLigatures::Enabled => {
                features.enable(FeatureTag::STANDARD_LIGATURES);
                features.enable(FeatureTag::CONTEXTUAL_LIGATURES);
                features.enable(FeatureTag::CONTEXTUAL_ALTERNATES);
            }
            FontLigatures::Custom(spec) => {
                for (tag, val) in parse_css_font_features(spec) {
                    features.set(FeatureTag::new(&tag), val);
                }
            }
        }
        features
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_text_into_buffer(
        font_system: &mut FontSystem,
        buffer: &mut Buffer,
        family_cache: &mut HashMap<String, ResolvedFamily>,
        text: &str,
        font_family: &str,
        font_size: f32,
        line_height: f32,
        font_weight: u16,
        letter_spacing: f32,
        ligatures: &FontLigatures,
        bold: bool,
        italic: bool,
        tab_size: usize,
    ) {
        let safe_size = font_size.max(1.0);
        let safe_lh = line_height.max(1.0);
        let resolved_family = resolve_family_spec(font_system.db(), family_cache, font_family);
        let weight_num = if bold {
            font_weight.clamp(700, 1000)
        } else {
            font_weight.clamp(100, 1000)
        };
        let style = if italic { Style::Italic } else { Style::Normal };
        let features = build_font_features(ligatures);
        let mut attrs = Attrs::new()
            .family(resolved_family.as_cosmic())
            .weight(Weight(weight_num))
            .style(style)
            .font_features(features);
        if letter_spacing.is_finite() && letter_spacing != 0.0 {
            attrs = attrs.letter_spacing(letter_spacing / safe_size);
        }

        buffer.set_tab_width(font_system, tab_size.clamp(1, 64) as u16);
        buffer.set_metrics(font_system, Metrics::new(safe_size, safe_lh));
        buffer.set_size(font_system, None, None);
        buffer.set_wrap(font_system, Wrap::None);
        buffer.set_text(font_system, text, &attrs, Shaping::Advanced);
        buffer.shape_until_scroll(font_system, false);
    }

    struct ThreadWaker(std::thread::Thread);

    impl std::task::Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        let mut fut = std::pin::pin!(fut);
        let waker = std::task::Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = std::task::Context::from_waker(&waker);
        loop {
            match fut.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(val) => return val,
                std::task::Poll::Pending => std::thread::park(),
            }
        }
    }

    /// Choose the best compatible GPU adapter, strongly preferring hardware GPUs over
    /// software fallback adapters (WARP / llvmpipe) unless `force_software` is requested.
    fn request_adapter_with_fallback(
        instance: &wgpu::Instance,
        power_preference: wgpu::PowerPreference,
        compatible_surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<wgpu::Adapter, String> {
        request_adapter_with_options(instance, power_preference, compatible_surface, false)
    }

    fn adapter_rank(info: &wgpu::AdapterInfo, power_preference: wgpu::PowerPreference) -> i32 {
        let device_score = match info.device_type {
            wgpu::DeviceType::IntegratedGpu => match power_preference {
                wgpu::PowerPreference::HighPerformance => 300,
                _ => 400,
            },
            wgpu::DeviceType::DiscreteGpu => match power_preference {
                wgpu::PowerPreference::LowPower => 300,
                wgpu::PowerPreference::HighPerformance => 400,
                wgpu::PowerPreference::None => 380,
            },
            wgpu::DeviceType::VirtualGpu => 200,
            wgpu::DeviceType::Other => 100,
            wgpu::DeviceType::Cpu => 10,
        };
        let backend_bonus = match info.backend {
            wgpu::Backend::Dx12 | wgpu::Backend::Metal | wgpu::Backend::Vulkan => 20,
            _ => 0,
        };
        device_score + backend_bonus
    }

    fn request_adapter_with_options(
        instance: &wgpu::Instance,
        power_preference: wgpu::PowerPreference,
        compatible_surface: Option<&wgpu::Surface<'_>>,
        force_software: bool,
    ) -> Result<wgpu::Adapter, String> {
        if !force_software {
            let best_hw = instance
                .enumerate_adapters(wgpu::Backends::PRIMARY)
                .into_iter()
                .filter(|adapter| {
                    compatible_surface.is_none_or(|surf| adapter.is_surface_supported(surf))
                })
                .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
                .max_by_key(|adapter| adapter_rank(&adapter.get_info(), power_preference));
            if let Some(adapter) = best_hw {
                return Ok(adapter);
            }
        }
        let mut options = wgpu::RequestAdapterOptions {
            power_preference,
            compatible_surface,
            force_fallback_adapter: force_software,
        };
        if let Ok(adapter) = block_on(instance.request_adapter(&options)) {
            return Ok(adapter);
        }
        if !force_software {
            options.force_fallback_adapter = true;
            return block_on(instance.request_adapter(&options)).map_err(|e| e.to_string());
        }
        Err("Failed to request fallback software wgpu adapter".to_string())
    }

    /// Borrowed view over a text shaping / measurement cache key for zero-allocation lookups.
    trait TextShapeKeyRef {
        #[allow(clippy::type_complexity)]
        fn key_parts(
            &self,
        ) -> (
            &str,
            &str,
            u32,
            u16,
            u32,
            &FontLigatures,
            bool,
            bool,
            u16,
        );
    }

    impl PartialEq for dyn TextShapeKeyRef + '_ {
        fn eq(&self, other: &Self) -> bool {
            self.key_parts() == other.key_parts()
        }
    }

    impl Eq for dyn TextShapeKeyRef + '_ {}

    impl std::hash::Hash for dyn TextShapeKeyRef + '_ {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.key_parts().hash(state);
        }
    }

    #[derive(Clone, Debug)]
    struct TextShapeKey {
        text: String,
        font_family: String,
        font_size_bits: u32,
        font_weight: u16,
        letter_spacing_bits: u32,
        ligatures: FontLigatures,
        bold: bool,
        italic: bool,
        tab_size: u16,
    }

    impl TextShapeKeyRef for TextShapeKey {
        fn key_parts(
            &self,
        ) -> (
            &str,
            &str,
            u32,
            u16,
            u32,
            &FontLigatures,
            bool,
            bool,
            u16,
        ) {
            (
                &self.text,
                &self.font_family,
                self.font_size_bits,
                self.font_weight,
                self.letter_spacing_bits,
                &self.ligatures,
                self.bold,
                self.italic,
                self.tab_size,
            )
        }
    }

    impl PartialEq for TextShapeKey {
        fn eq(&self, other: &Self) -> bool {
            self.key_parts() == other.key_parts()
        }
    }

    impl Eq for TextShapeKey {}

    impl std::hash::Hash for TextShapeKey {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.key_parts().hash(state);
        }
    }

    impl<'a> std::borrow::Borrow<dyn TextShapeKeyRef + 'a> for TextShapeKey {
        fn borrow(&self) -> &(dyn TextShapeKeyRef + 'a) {
            self
        }
    }

    struct TextShapeKeyLookup<'a> {
        text: &'a str,
        font_family: &'a str,
        font_size_bits: u32,
        font_weight: u16,
        letter_spacing_bits: u32,
        ligatures: &'a FontLigatures,
        bold: bool,
        italic: bool,
        tab_size: u16,
    }

    impl TextShapeKeyLookup<'_> {
        fn to_owned_key(&self) -> TextShapeKey {
            TextShapeKey {
                text: self.text.to_string(),
                font_family: self.font_family.to_string(),
                font_size_bits: self.font_size_bits,
                font_weight: self.font_weight,
                letter_spacing_bits: self.letter_spacing_bits,
                ligatures: self.ligatures.clone(),
                bold: self.bold,
                italic: self.italic,
                tab_size: self.tab_size,
            }
        }
    }

    impl TextShapeKeyRef for TextShapeKeyLookup<'_> {
        fn key_parts(
            &self,
        ) -> (
            &str,
            &str,
            u32,
            u16,
            u32,
            &FontLigatures,
            bool,
            bool,
            u16,
        ) {
            (
                self.text,
                self.font_family,
                self.font_size_bits,
                self.font_weight,
                self.letter_spacing_bits,
                self.ligatures,
                self.bold,
                self.italic,
                self.tab_size,
            )
        }
    }

    struct CacheEntry<V> {
        last_used: u64,
        value: V,
    }

    /// Strictly bounded LRU-evicting text cache with zero-allocation lookups.
    struct BoundedTextCache<V> {
        max_entries: usize,
        clock: u64,
        hits: u64,
        misses: u64,
        evictions: u64,
        entries: HashMap<TextShapeKey, CacheEntry<V>>,
    }

    impl<V> BoundedTextCache<V> {
        fn new(max_entries: usize) -> Self {
            Self {
                max_entries: max_entries.max(16),
                clock: 0,
                hits: 0,
                misses: 0,
                evictions: 0,
                entries: HashMap::new(),
            }
        }

        fn get(&mut self, lookup: &TextShapeKeyLookup<'_>) -> Option<&V> {
            let query: &dyn TextShapeKeyRef = lookup;
            if let Some(entry) = self.entries.get_mut(query) {
                self.clock = self.clock.saturating_add(1);
                entry.last_used = self.clock;
                self.hits = self.hits.saturating_add(1);
                Some(&entry.value)
            } else {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }

        fn insert(&mut self, key: TextShapeKey, value: V) {
            if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
                self.evict_oldest_quarter();
            }
            self.clock = self.clock.saturating_add(1);
            self.entries.insert(
                key,
                CacheEntry {
                    last_used: self.clock,
                    value,
                },
            );
        }

        fn evict_oldest_quarter(&mut self) {
            let len = self.entries.len();
            if len == 0 {
                return;
            }
            let drop_count = (len / 4).max(1);
            let mut stamps: Vec<u64> = self.entries.values().map(|e| e.last_used).collect();
            let nth = drop_count.min(stamps.len().saturating_sub(1));
            let (_, threshold_ref, _) = stamps.select_nth_unstable(nth);
            let threshold = *threshold_ref;
            let before = self.entries.len();
            let mut remaining = drop_count;
            self.entries.retain(|_, entry| {
                if remaining > 0 && entry.last_used <= threshold {
                    remaining -= 1;
                    false
                } else {
                    true
                }
            });
            self.evictions = self
                .evictions
                .saturating_add(before.saturating_sub(self.entries.len()) as u64);
        }

        fn clear(&mut self) {
            self.entries.clear();
        }

        fn len(&self) -> usize {
            self.entries.len()
        }

        fn stats(&self) -> (usize, u64, u64, u64) {
            (self.entries.len(), self.hits, self.misses, self.evictions)
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct CachedLayoutGlyph {
        font_id: cosmic_text::fontdb::ID,
        glyph_id: u16,
        font_size: f32,
        x: f32,
        y: f32,
        w: f32,
        x_offset: f32,
        y_offset: f32,
        cache_key_flags: cosmic_text::CacheKeyFlags,
    }

    impl CachedLayoutGlyph {
        fn from_layout_glyph(g: &cosmic_text::LayoutGlyph) -> Self {
            Self {
                font_id: g.font_id,
                glyph_id: g.glyph_id,
                font_size: g.font_size,
                x: g.x,
                y: g.y,
                w: g.w,
                x_offset: g.x_offset,
                y_offset: g.y_offset,
                cache_key_flags: g.cache_key_flags,
            }
        }

        /// Compute physical pixel coordinates and rasterization cache key for this glyph.
        ///
        /// `physical_offset` MUST already be in **physical** framebuffer pixels
        /// (`(logical_x * scale, logical_baseline_y * scale)`), matching
        /// `cosmic_text::LayoutGlyph::physical`.
        fn physical(&self, physical_offset: (f32, f32), scale: f32) -> cosmic_text::PhysicalGlyph {
            let x_offset = self.font_size * self.x_offset;
            let y_offset = self.font_size * self.y_offset;
            let (cache_key, x, y) = cosmic_text::CacheKey::new(
                self.font_id,
                self.glyph_id,
                self.font_size * scale,
                (
                    (self.x + x_offset) * scale + physical_offset.0,
                    ((self.y - y_offset) * scale + physical_offset.1).trunc(),
                ),
                self.cache_key_flags,
            );
            cosmic_text::PhysicalGlyph { cache_key, x, y }
        }
    }

    #[derive(Debug, Clone)]
    struct CachedLayoutRun {
        line_w: f32,
        line_y: f32,
        glyphs: Vec<CachedLayoutGlyph>,
    }

    #[derive(Debug, Clone)]
    struct CachedShapedRun {
        runs: Vec<CachedLayoutRun>,
        max_line_w: f32,
        last_line_y: f32,
    }

    /// Inspectable shaped glyph metadata produced by `TextShaper`.
    #[derive(Debug, Clone)]
    pub struct ShapedGlyphInfo {
        pub glyph_id: u16,
        pub font_id: u64,
        pub x: f32,
        pub y: f32,
        pub advance_width: f32,
        pub has_bitmap: bool,
        pub is_color: bool,
    }

    /// Output of shaping a `GlyphRun` with `cosmic-text`.
    #[derive(Debug, Clone)]
    pub struct ShapedGlyphRun {
        pub text: String,
        pub glyphs: Vec<ShapedGlyphInfo>,
        pub total_advance_width: f32,
        pub baseline_y: f32,
    }

    /// Wrapper around `cosmic_text::FontSystem`, `SwashCache`, and bounded shaped-run LRU cache.
    pub struct TextShaper {
        pub font_system: FontSystem,
        pub swash_cache: SwashCache,
        scratch_buffer: Buffer,
        family_cache: HashMap<String, ResolvedFamily>,
        shaped_run_cache: BoundedTextCache<Arc<CachedShapedRun>>,
        swash_raster_count: usize,
    }

    impl Default for TextShaper {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TextShaper {
        /// Maximum cached shaped glyph runs kept in memory (preserves low RAM).
        pub const MAX_SHAPED_RUN_CACHE_ENTRIES: usize = 1024;
        /// Skip caching unusually long single runs to prevent RAM spikes on minified lines.
        const MAX_CACHED_RUN_BYTES: usize = 512;
        /// Reset CPU-side `SwashCache` after this many GPU atlas uploads so CPU RAM stays bounded.
        const MAX_SWASH_RASTER_BEFORE_RESET: usize = 512;

        pub fn new() -> Self {
            let mut font_system = create_configured_font_system();
            let swash_cache = SwashCache::new();
            let scratch_buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 21.0));
            Self {
                font_system,
                swash_cache,
                scratch_buffer,
                family_cache: HashMap::new(),
                shaped_run_cache: BoundedTextCache::new(Self::MAX_SHAPED_RUN_CACHE_ENTRIES),
                swash_raster_count: 0,
            }
        }

        pub fn load_font_bytes(&mut self, data: Vec<u8>) {
            self.font_system.db_mut().load_font_data(data);
            self.family_cache.clear();
            self.shaped_run_cache.clear();
            self.reset_swash_cache();
        }

        pub fn shaping_cache_stats(&self) -> (usize, u64, u64, u64) {
            self.shaped_run_cache.stats()
        }

        pub fn shaped_run_cache_len(&self) -> usize {
            self.shaped_run_cache.len()
        }

        fn reset_swash_cache(&mut self) {
            self.swash_cache = SwashCache::new();
            self.swash_raster_count = 0;
        }

        fn note_swash_raster(&mut self) {
            self.swash_raster_count += 1;
            if self.swash_raster_count >= Self::MAX_SWASH_RASTER_BEFORE_RESET {
                self.reset_swash_cache();
            }
        }

        fn prepare_scratch_buffer_for_run(&mut self, run: &GlyphRun, capped_text: &str) {
            let font_size = run.font_size;
            let line_height = (font_size * 1.5).round().max(1.0);
            shape_text_into_buffer(
                &mut self.font_system,
                &mut self.scratch_buffer,
                &mut self.family_cache,
                capped_text,
                &run.font_family,
                font_size,
                line_height,
                run.font_weight,
                run.letter_spacing,
                &run.font_ligatures,
                run.bold,
                run.italic,
                4,
            );
        }

        /// Return cached origin-independent shaped layout for `run`, shaping on cache miss.
        fn get_or_shape_cached(&mut self, run: &GlyphRun, capped_text: &str) -> Arc<CachedShapedRun> {
            let safe_ls = if run.letter_spacing.is_finite() {
                run.letter_spacing
            } else {
                0.0
            };
            let lookup = TextShapeKeyLookup {
                text: capped_text,
                font_family: &run.font_family,
                font_size_bits: run.font_size.max(1.0).to_bits(),
                font_weight: run.font_weight,
                letter_spacing_bits: safe_ls.to_bits(),
                ligatures: &run.font_ligatures,
                bold: run.bold,
                italic: run.italic,
                tab_size: 4,
            };
            if capped_text.len() <= Self::MAX_CACHED_RUN_BYTES {
                if let Some(hit) = self.shaped_run_cache.get(&lookup) {
                    return Arc::clone(hit);
                }
            }

            self.prepare_scratch_buffer_for_run(run, capped_text);
            let mut runs = Vec::new();
            let mut max_line_w = 0.0_f32;
            let mut last_line_y = run.font_size * 0.8;
            for layout_run in self.scratch_buffer.layout_runs() {
                max_line_w = max_line_w.max(layout_run.line_w);
                last_line_y = layout_run.line_y;
                let glyphs = layout_run
                    .glyphs
                    .iter()
                    .map(CachedLayoutGlyph::from_layout_glyph)
                    .collect();
                runs.push(CachedLayoutRun {
                    line_w: layout_run.line_w,
                    line_y: layout_run.line_y,
                    glyphs,
                });
            }
            let shaped = Arc::new(CachedShapedRun {
                runs,
                max_line_w,
                last_line_y,
            });
            if capped_text.len() <= Self::MAX_CACHED_RUN_BYTES {
                self.shaped_run_cache
                    .insert(lookup.to_owned_key(), Arc::clone(&shaped));
            }
            shaped
        }

        const MAX_SHAPED_RUN_CHARS: usize = 16_384;
        const MAX_SAFE_TEXT_ORIGIN_PX: f32 = 1.0e7;
        const MAX_SAFE_FONT_SIZE: f32 = 4096.0;

        fn is_valid_glyph_run(run: &GlyphRun, scale: f32) -> bool {
            !run.text.is_empty()
                && run.origin.x.is_finite()
                && run.origin.y.is_finite()
                && run.origin.x.abs() <= MAX_RECT_COORD
                && run.origin.y.abs() <= MAX_RECT_COORD
                && (run.origin.x * scale).is_finite()
                && (run.origin.y * scale).is_finite()
                && (run.origin.x * scale).abs() <= Self::MAX_SAFE_TEXT_ORIGIN_PX
                && (run.origin.y * scale).abs() <= Self::MAX_SAFE_TEXT_ORIGIN_PX
                && run.font_size.is_finite()
                && run.font_size > 0.0
                && run.font_size <= Self::MAX_SAFE_FONT_SIZE
                && (run.font_size * scale).is_finite()
                && (run.font_size * scale) <= Self::MAX_SAFE_FONT_SIZE * 16.0
        }

        fn truncate_run_text(text: &str) -> &str {
            if text.len() <= Self::MAX_SHAPED_RUN_CHARS {
                return text;
            }
            match text.char_indices().nth(Self::MAX_SHAPED_RUN_CHARS) {
                Some((byte_idx, _)) => &text[..byte_idx],
                None => text,
            }
        }

        /// Shape and rasterize-probe a `GlyphRun` without requiring a GPU device.
        pub fn shape_run(&mut self, run: &GlyphRun, scale_factor: f32) -> ShapedGlyphRun {
            let scale = sanitize_scale_factor(scale_factor);
            if !Self::is_valid_glyph_run(run, scale) {
                return ShapedGlyphRun {
                    text: String::new(),
                    glyphs: Vec::new(),
                    total_advance_width: 0.0,
                    baseline_y: 0.0,
                };
            }
            let capped_text = Self::truncate_run_text(&run.text);
            let cached = self.get_or_shape_cached(run, capped_text);

            let mut glyphs = Vec::new();
            let mut total_advance_width = 0.0_f32;
            let mut baseline_y = 0.0_f32;

            let run_x_px = run.origin.x * scale;
            for layout_run in &cached.runs {
                baseline_y = layout_run.line_y;
                total_advance_width = total_advance_width.max(layout_run.line_w);
                let run_y = run.origin.y + layout_run.line_y;
                let run_y_px = run_y * scale;
                if !run_y.is_finite()
                    || !run_y_px.is_finite()
                    || run_y_px.abs() > Self::MAX_SAFE_TEXT_ORIGIN_PX
                {
                    continue;
                }
                for g in &layout_run.glyphs {
                    let gx = (run.origin.x + g.x) * scale;
                    let gy = (run_y + g.y) * scale;
                    if !gx.is_finite()
                        || !gy.is_finite()
                        || gx.abs() > Self::MAX_SAFE_TEXT_ORIGIN_PX
                        || gy.abs() > Self::MAX_SAFE_TEXT_ORIGIN_PX
                    {
                        continue;
                    }
                    let phys = g.physical((run_x_px, run_y_px), scale);
                    let img_opt = self
                        .swash_cache
                        .get_image(&mut self.font_system, phys.cache_key)
                        .as_ref();
                    let (has_bitmap, is_color) = match img_opt {
                        Some(img) => (
                            img.placement.width > 0 && img.placement.height > 0,
                            matches!(img.content, SwashContent::Color),
                        ),
                        None => (false, false),
                    };
                    glyphs.push(ShapedGlyphInfo {
                        glyph_id: g.glyph_id,
                        font_id: hash_font_id(g.font_id),
                        x: g.x,
                        y: g.y,
                        advance_width: g.w,
                        has_bitmap,
                        is_color,
                    });
                }
            }

            ShapedGlyphRun {
                text: capped_text.to_string(),
                glyphs,
                total_advance_width,
                baseline_y,
            }
        }
    }

    fn hash_font_id(id: cosmic_text::fontdb::ID) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        hasher.finish()
    }

    fn glyph_cache_key_from_cosmic(key: cosmic_text::CacheKey) -> GlyphCacheKey {
        GlyphCacheKey {
            font_id: hash_font_id(key.font_id),
            glyph_id: key.glyph_id,
            font_size_bits: key.font_size_bits,
            x_bin: key.x_bin as u8,
            y_bin: key.y_bin as u8,
            flags: key.flags.bits() as u8,
        }
    }

    fn convert_swash_image_to_rgba8_into(
        out: &mut Vec<u8>,
        content: SwashContent,
        data: &[u8],
    ) -> bool {
        out.clear();
        match content {
            SwashContent::Color => {
                out.extend_from_slice(data);
                true
            }
            SwashContent::Mask => {
                out.reserve(data.len() * 4);
                for &alpha in data {
                    out.extend_from_slice(&[255, 255, 255, alpha]);
                }
                false
            }
            SwashContent::SubpixelMask => {
                let (chunks, _) = data.as_chunks::<3>();
                out.reserve(chunks.len() * 4);
                for rgb in chunks {
                    let avg = ((rgb[0] as u16 + rgb[1] as u16 + rgb[2] as u16) / 3) as u8;
                    out.extend_from_slice(&[255, 255, 255, avg]);
                }
                false
            }
        }
    }

    /// Reusable growable GPU vertex buffer + CPU staging `Vec`, avoiding per-frame allocations.
    struct ReusableInstanceBuffer<T: bytemuck::Pod> {
        label: &'static str,
        staging: Vec<T>,
        buffer: Option<wgpu::Buffer>,
        capacity_elems: usize,
        max_retained_elems: usize,
        shrink_idle_frames: u32,
        alloc_count: u64,
    }

    impl<T: bytemuck::Pod> ReusableInstanceBuffer<T> {
        fn new(label: &'static str, max_retained_elems: usize) -> Self {
            Self {
                label,
                staging: Vec::new(),
                buffer: None,
                capacity_elems: 0,
                max_retained_elems: max_retained_elems.max(256),
                shrink_idle_frames: 0,
                alloc_count: 0,
            }
        }

        fn begin_frame(&mut self) {
            self.staging.clear();
            if self.staging.capacity() > self.max_retained_elems * 2 {
                self.staging.shrink_to(self.max_retained_elems);
            }
        }

        #[inline]
        fn push(&mut self, inst: T) -> u32 {
            let idx = self.staging.len() as u32;
            self.staging.push(inst);
            idx
        }

        fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
            let count = self.staging.len();
            if count == 0 {
                return;
            }
            let need_grow = self.buffer.is_none() || count > self.capacity_elems;
            let need_shrink = if !need_grow
                && self.capacity_elems > self.max_retained_elems
                && count * 4 < self.capacity_elems
            {
                self.shrink_idle_frames = self.shrink_idle_frames.saturating_add(1);
                self.shrink_idle_frames >= 120
            } else {
                self.shrink_idle_frames = 0;
                false
            };

            if need_grow || need_shrink {
                let target_elems = if need_grow {
                    count.max(256).next_power_of_two()
                } else {
                    count.max(self.max_retained_elems).next_power_of_two()
                };
                let byte_size = (target_elems * std::mem::size_of::<T>()) as u64;
                self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(self.label),
                    size: byte_size,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                self.capacity_elems = target_elems;
                self.shrink_idle_frames = 0;
                self.alloc_count = self.alloc_count.saturating_add(1);
            }
            if let Some(buf) = &self.buffer {
                queue.write_buffer(buf, 0, bytemuck::cast_slice(&self.staging));
            }
        }

        fn buffer(&self) -> Option<&wgpu::Buffer> {
            self.buffer.as_ref()
        }

        fn alloc_count(&self) -> u64 {
            self.alloc_count
        }
    }

    enum FrameDrawOp {
        SetScissor([u32; 4]),
        Quads(std::ops::Range<u32>),
        Shadows(std::ops::Range<u32>),
        Glyphs(std::ops::Range<u32>),
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ActivePipeline {
        Quad,
        Shadow,
        Glyph,
    }

    enum RenderTarget {
        WindowSurface {
            surface: wgpu::Surface<'static>,
            config: wgpu::SurfaceConfiguration,
        },
        Offscreen {
            texture: wgpu::Texture,
            view: wgpu::TextureView,
            format: wgpu::TextureFormat,
        },
    }

    /// Hardware GPU `RenderSurface` backed by `wgpu` and `cosmic-text`.
    pub struct WgpuRenderSurface {
        _instance: wgpu::Instance,
        device: wgpu::Device,
        queue: wgpu::Queue,
        target: RenderTarget,
        physical_width: u32,
        physical_height: u32,
        scale_factor: f32,
        is_minimized: bool,
        globals_buffer: wgpu::Buffer,
        globals_bind_group: wgpu::BindGroup,
        last_uploaded_globals: Option<GlobalsUniform>,
        quad_pipeline: wgpu::RenderPipeline,
        shadow_pipeline: wgpu::RenderPipeline,
        glyph_pipeline: wgpu::RenderPipeline,
        quad_instances: ReusableInstanceBuffer<QuadInstance>,
        shadow_instances: ReusableInstanceBuffer<ShadowInstance>,
        glyph_instances: ReusableInstanceBuffer<GlyphInstance>,
        frame_ops: Vec<FrameDrawOp>,
        rgba_scratch: Vec<u8>,
        atlas_texture: wgpu::Texture,
        atlas_bind_group: wgpu::BindGroup,
        atlas_allocator: GlyphAtlasAllocator,
        shaper: TextShaper,
        last_stats: RenderFrameStats,
        device_lost: Arc<AtomicBool>,
        needs_recreate: bool,
        consecutive_surface_errors: u32,
    }

    impl WgpuRenderSurface {
        /// Create a `WgpuRenderSurface` attached to an owned `raw-window-handle` window (`Arc<W>`).
        pub fn new_for_window<W>(
            window: Arc<W>,
            width: u32,
            height: u32,
            scale_factor: f32,
        ) -> Result<Self, String>
        where
            W: HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
            let surface = instance
                .create_surface(window)
                .map_err(|e| format!("Failed to create wgpu surface: {e}"))?;
            Self::init_with_surface(instance, surface, width, height, scale_factor)
        }

        /// Create a `WgpuRenderSurface` using a forced software fallback adapter (WARP / llvmpipe).
        pub fn new_for_window_software<W>(
            window: Arc<W>,
            width: u32,
            height: u32,
            scale_factor: f32,
        ) -> Result<Self, String>
        where
            W: HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
            let surface = instance
                .create_surface(window)
                .map_err(|e| format!("Failed to create wgpu surface: {e}"))?;
            Self::init_with_surface_options(instance, surface, width, height, scale_factor, true)
        }

        /// Create a `WgpuRenderSurface` from a borrowed window reference.
        ///
        /// # Safety
        /// The caller must ensure `window` outlives the returned `WgpuRenderSurface`.
        pub unsafe fn new_for_raw_window<W>(
            window: &W,
            width: u32,
            height: u32,
            scale_factor: f32,
        ) -> Result<Self, String>
        where
            W: HasWindowHandle + HasDisplayHandle,
        {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
            let target = wgpu::SurfaceTargetUnsafe::from_window(window)
                .map_err(|e| format!("Invalid raw window handle: {e}"))?;
            let surface = instance
                .create_surface_unsafe(target)
                .map_err(|e| format!("Failed to create unsafe wgpu surface: {e}"))?;
            Self::init_with_surface(instance, surface, width, height, scale_factor)
        }

        /// Create a headless offscreen `WgpuRenderSurface` (no window handle required).
        /// Returns `Err(...)` cleanly if no compatible GPU adapter is available.
        pub fn new_headless(width: u32, height: u32, scale_factor: f32) -> Result<Self, String> {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
            let adapter = request_adapter_with_fallback(
                &instance,
                wgpu::PowerPreference::default(),
                None,
            )
            .map_err(|e| format!("No GPU adapter available for headless wgpu surface: {e}"))?;

            let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|e| format!("Failed to request wgpu device: {e}"))?;

            let safe_w = width.max(1);
            let safe_h = height.max(1);
            let is_minimized = width == 0 || height == 0;
            // Not an sRGB format: scene colours are already sRGB-encoded.
            let format = wgpu::TextureFormat::Rgba8Unorm;
            let texture = Self::create_offscreen_texture(&device, safe_w, safe_h, format);
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

            let target = RenderTarget::Offscreen {
                texture,
                view,
                format,
            };
            Self::finish_init(
                instance,
                device,
                queue,
                target,
                format,
                safe_w,
                safe_h,
                scale_factor,
                is_minimized,
            )
        }

        fn init_with_surface(
            instance: wgpu::Instance,
            surface: wgpu::Surface<'static>,
            width: u32,
            height: u32,
            scale_factor: f32,
        ) -> Result<Self, String> {
            Self::init_with_surface_options(instance, surface, width, height, scale_factor, false)
        }

        fn init_with_surface_options(
            instance: wgpu::Instance,
            surface: wgpu::Surface<'static>,
            width: u32,
            height: u32,
            scale_factor: f32,
            force_software: bool,
        ) -> Result<Self, String> {
            let adapter = request_adapter_with_options(
                &instance,
                wgpu::PowerPreference::None,
                Some(&surface),
                force_software,
            )
            .map_err(|e| format!("No compatible GPU adapter found for window surface: {e}"))?;

            let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|e| format!("Failed to request wgpu device: {e}"))?;

            let caps = surface.get_capabilities(&adapter);
            // Scene colours are already sRGB-encoded, so an sRGB target would encode them
            // twice. Where only sRGB formats are offered, render through a linear view.
            let format = caps
                .formats
                .iter()
                .copied()
                .find(|f| !f.is_srgb())
                .or_else(|| caps.formats.first().copied())
                .ok_or_else(|| "Surface reported no supported texture formats".to_string())?;
            let view_format = format.remove_srgb_suffix();
            let alpha_mode = caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Opaque);

            let safe_w = width.max(1);
            let safe_h = height.max(1);
            let is_minimized = width == 0 || height == 0;
            let config = wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                width: safe_w,
                height: safe_h,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 2,
                alpha_mode,
                view_formats: if view_format == format {
                    vec![]
                } else {
                    vec![view_format]
                },
            };
            if !is_minimized {
                surface.configure(&device, &config);
            }

            let target = RenderTarget::WindowSurface { surface, config };
            Self::finish_init(
                instance,
                device,
                queue,
                target,
                view_format,
                safe_w,
                safe_h,
                scale_factor,
                is_minimized,
            )
        }

        #[allow(clippy::too_many_arguments)]
        fn finish_init(
            instance: wgpu::Instance,
            device: wgpu::Device,
            queue: wgpu::Queue,
            target: RenderTarget,
            format: wgpu::TextureFormat,
            physical_width: u32,
            physical_height: u32,
            scale_factor: f32,
            is_minimized: bool,
        ) -> Result<Self, String> {
            let scale = sanitize_scale_factor(scale_factor);
            let globals = GlobalsUniform {
                viewport: [physical_width as f32, physical_height as f32, scale, 0.0],
            };
            let globals_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rustcode_globals_uniform"),
                contents: bytemuck::bytes_of(&globals),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });

            let globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("rustcode_globals_bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
            let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rustcode_globals_bg"),
                layout: &globals_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals_buffer.as_entire_binding(),
                }],
            });

            let atlas_size = DEFAULT_ATLAS_SIZE.min(device.limits().max_texture_dimension_2d);
            let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("rustcode_glyph_atlas"),
                size: wgpu::Extent3d {
                    width: atlas_size,
                    height: atlas_size,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());
            let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("rustcode_glyph_sampler"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::FilterMode::Nearest,
                ..Default::default()
            });

            let atlas_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("rustcode_atlas_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let atlas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rustcode_atlas_bg"),
                layout: &atlas_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&atlas_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&atlas_sampler),
                    },
                ],
            });

            let quad_pipeline = Self::create_quad_pipeline(&device, format, &globals_bgl);
            let shadow_pipeline = Self::create_shadow_pipeline(&device, format, &globals_bgl);
            let glyph_pipeline =
                Self::create_glyph_pipeline(&device, format, &globals_bgl, &atlas_bgl);

            let device_lost = Arc::new(AtomicBool::new(false));
            {
                let lost_flag = Arc::clone(&device_lost);
                device.set_device_lost_callback(move |_reason, _message| {
                    lost_flag.store(true, Ordering::SeqCst);
                });
            }

            Ok(Self {
                _instance: instance,
                device,
                queue,
                target,
                physical_width,
                physical_height,
                scale_factor: scale,
                is_minimized,
                globals_buffer,
                globals_bind_group,
                last_uploaded_globals: Some(globals),
                quad_pipeline,
                shadow_pipeline,
                glyph_pipeline,
                quad_instances: ReusableInstanceBuffer::new("rustcode_quad_instances", 4096),
                shadow_instances: ReusableInstanceBuffer::new("rustcode_shadow_instances", 256),
                glyph_instances: ReusableInstanceBuffer::new("rustcode_glyph_instances", 8192),
                frame_ops: Vec::new(),
                rgba_scratch: Vec::new(),
                atlas_texture,
                atlas_bind_group,
                atlas_allocator: GlyphAtlasAllocator::new(atlas_size, atlas_size),
                shaper: TextShaper::new(),
                last_stats: RenderFrameStats::default(),
                device_lost,
                needs_recreate: false,
                consecutive_surface_errors: 0,
            })
        }

        fn create_offscreen_texture(
            device: &wgpu::Device,
            width: u32,
            height: u32,
            format: wgpu::TextureFormat,
        ) -> wgpu::Texture {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("rustcode_offscreen_target"),
                size: wgpu::Extent3d {
                    width: width.max(1),
                    height: height.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        }

        fn create_quad_pipeline(
            device: &wgpu::Device,
            format: wgpu::TextureFormat,
            globals_bgl: &wgpu::BindGroupLayout,
        ) -> wgpu::RenderPipeline {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("rustcode_quad_shader"),
                source: wgpu::ShaderSource::Wgsl(QUAD_WGSL.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rustcode_quad_layout"),
                bind_group_layouts: &[globals_bgl],
                push_constant_ranges: &[],
            });
            let attrs = wgpu::vertex_attr_array![
                0 => Float32x4,
                1 => Float32x4,
                2 => Float32x4,
                3 => Float32x4,
                4 => Float32x4
            ];
            Self::build_instanced_pipeline(
                device,
                "rustcode_quad_pipeline",
                &layout,
                &shader,
                format,
                std::mem::size_of::<QuadInstance>() as u64,
                &attrs,
            )
        }

        fn create_shadow_pipeline(
            device: &wgpu::Device,
            format: wgpu::TextureFormat,
            globals_bgl: &wgpu::BindGroupLayout,
        ) -> wgpu::RenderPipeline {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("rustcode_shadow_shader"),
                source: wgpu::ShaderSource::Wgsl(SHADOW_WGSL.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rustcode_shadow_layout"),
                bind_group_layouts: &[globals_bgl],
                push_constant_ranges: &[],
            });
            let attrs = wgpu::vertex_attr_array![
                0 => Float32x4,
                1 => Float32x4,
                2 => Float32x4,
                3 => Float32x4
            ];
            Self::build_instanced_pipeline(
                device,
                "rustcode_shadow_pipeline",
                &layout,
                &shader,
                format,
                std::mem::size_of::<ShadowInstance>() as u64,
                &attrs,
            )
        }

        fn create_glyph_pipeline(
            device: &wgpu::Device,
            format: wgpu::TextureFormat,
            globals_bgl: &wgpu::BindGroupLayout,
            atlas_bgl: &wgpu::BindGroupLayout,
        ) -> wgpu::RenderPipeline {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("rustcode_glyph_shader"),
                source: wgpu::ShaderSource::Wgsl(GLYPH_WGSL.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("rustcode_glyph_layout"),
                bind_group_layouts: &[globals_bgl, atlas_bgl],
                push_constant_ranges: &[],
            });
            let attrs = wgpu::vertex_attr_array![
                0 => Float32x4,
                1 => Float32x4,
                2 => Float32x4,
                3 => Float32x4
            ];
            Self::build_instanced_pipeline(
                device,
                "rustcode_glyph_pipeline",
                &layout,
                &shader,
                format,
                std::mem::size_of::<GlyphInstance>() as u64,
                &attrs,
            )
        }

        fn build_instanced_pipeline(
            device: &wgpu::Device,
            label: &str,
            layout: &wgpu::PipelineLayout,
            shader: &wgpu::ShaderModule,
            format: wgpu::TextureFormat,
            stride: u64,
            attributes: &[wgpu::VertexAttribute],
        ) -> wgpu::RenderPipeline {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: stride,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes,
                    }],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        }

        /// Read back a headless surface as tightly packed RGBA8 rows.
        pub fn read_rgba(&self) -> Result<Vec<u8>, String> {
            let RenderTarget::Offscreen { texture, .. } = &self.target else {
                return Err("Pixel readback is only supported for headless surfaces".to_string());
            };
            let size = texture.size();
            let unpadded = size.width * 4;
            let padded = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rustcode_readback"),
                size: u64::from(padded) * u64::from(size.height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rustcode_readback_encoder"),
                });
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded),
                        rows_per_image: Some(size.height),
                    },
                },
                size,
            );
            self.queue.submit(std::iter::once(encoder.finish()));

            let slice = buffer.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            self.device
                .poll(wgpu::PollType::Wait)
                .map_err(|e| format!("GPU poll failed during readback: {e:?}"))?;
            rx.recv()
                .map_err(|e| format!("Readback callback dropped: {e}"))?
                .map_err(|e| format!("Failed to map readback buffer: {e:?}"))?;

            let data = slice.get_mapped_range();
            let mut rgba = Vec::with_capacity((unpadded * size.height) as usize);
            for row in data.chunks_exact(padded as usize) {
                rgba.extend_from_slice(&row[..unpadded as usize]);
            }
            drop(data);
            buffer.unmap();
            Ok(rgba)
        }

        /// Encode a headless surface as an RGBA PNG at `path`.
        pub fn save_png(&self, path: &std::path::Path) -> Result<(), String> {
            let rgba = self.read_rgba()?;
            let file = std::fs::File::create(path)
                .map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
            let mut encoder = png::Encoder::new(
                std::io::BufWriter::new(file),
                self.physical_width,
                self.physical_height,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("PNG header: {e}"))?;
            writer
                .write_image_data(&rgba)
                .map_err(|e| format!("PNG data: {e}"))?;
            writer.finish().map_err(|e| format!("PNG finish: {e}"))
        }

        /// Load custom font bytes (e.g., Codicons `.ttf` or bundled monospace font) into `FontSystem`.
        pub fn load_font_bytes(&mut self, data: Vec<u8>) {
            self.shaper.load_font_bytes(data);
        }

        /// Shape a `GlyphRun` using `cosmic-text` at the current surface scale factor.
        pub fn shape_glyph_run(&mut self, run: &GlyphRun) -> ShapedGlyphRun {
            self.shaper.shape_run(run, self.scale_factor)
        }

        pub fn physical_size(&self) -> (u32, u32) {
            (self.physical_width, self.physical_height)
        }

        pub fn scale_factor(&self) -> f32 {
            self.scale_factor
        }

        pub fn is_minimized(&self) -> bool {
            self.is_minimized
        }

        pub fn last_frame_stats(&self) -> &RenderFrameStats {
            &self.last_stats
        }

        pub fn atlas_stats(&self) -> (usize, u64, u64, u64) {
            (
                self.atlas_allocator.len(),
                self.atlas_allocator.hit_count(),
                self.atlas_allocator.miss_count(),
                self.atlas_allocator.reset_count(),
            )
        }

        /// Returns `(quad_allocs, shadow_allocs, glyph_allocs)` for reusable GPU vertex buffers.
        pub fn instance_buffer_alloc_counts(&self) -> (u64, u64, u64) {
            (
                self.quad_instances.alloc_count(),
                self.shadow_instances.alloc_count(),
                self.glyph_instances.alloc_count(),
            )
        }

        /// Returns `(entries, hits, misses, evictions)` for the bounded text-shaping cache.
        pub fn shaping_cache_stats(&self) -> (usize, u64, u64, u64) {
            self.shaper.shaping_cache_stats()
        }

        /// Returns `true` when the underlying GPU device and swapchain surface are healthy.
        pub fn is_healthy(&self) -> bool {
            !self.needs_recreate && !self.device_lost.load(Ordering::Acquire)
        }

        /// Returns whether the surface/device has been lost and clears the latched flag.
        pub fn take_needs_recreate(&mut self) -> bool {
            let lost = self.needs_recreate || self.device_lost.load(Ordering::Acquire);
            self.needs_recreate = false;
            lost
        }

        /// Resize the surface safely, guarding `0x0` minimized dimensions so `wgpu::SurfaceConfiguration` never panics.
        pub fn resize_surface(&mut self, width: u32, height: u32, scale_factor: f32) {
            let new_scale = sanitize_scale_factor(scale_factor);
            let scale_changed = (new_scale - self.scale_factor).abs() > f32::EPSILON;
            self.scale_factor = new_scale;
            if scale_changed && !self.atlas_allocator.is_empty() {
                self.atlas_allocator.reset();
                self.shaper.reset_swash_cache();
                self.clear_atlas_texture();
            }
            if width == 0 || height == 0 {
                self.is_minimized = true;
                return;
            }
            self.is_minimized = false;
            self.physical_width = width;
            self.physical_height = height;

            let globals = GlobalsUniform {
                viewport: [
                    self.physical_width as f32,
                    self.physical_height as f32,
                    self.scale_factor,
                    0.0,
                ],
            };
            if self.last_uploaded_globals != Some(globals) {
                self.queue
                    .write_buffer(&self.globals_buffer, 0, bytemuck::bytes_of(&globals));
                self.last_uploaded_globals = Some(globals);
            }

            match &mut self.target {
                RenderTarget::WindowSurface { surface, config } => {
                    config.width = width;
                    config.height = height;
                    surface.configure(&self.device, config);
                }
                RenderTarget::Offscreen {
                    texture,
                    view,
                    format,
                } => {
                    *texture = Self::create_offscreen_texture(&self.device, width, height, *format);
                    *view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                }
            }
        }

        fn upload_glyph_to_atlas(&self, rect: GlyphAtlasRect, rgba_bytes: &[u8]) {
            if rect.width == 0 || rect.height == 0 {
                return;
            }
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.atlas_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: rect.x,
                        y: rect.y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                rgba_bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(rect.width * 4),
                    rows_per_image: Some(rect.height),
                },
                wgpu::Extent3d {
                    width: rect.width,
                    height: rect.height,
                    depth_or_array_layers: 1,
                },
            );
        }

        fn clear_atlas_texture(&self) {
            let (aw, ah) = self.atlas_allocator.dimensions();
            let zeros = vec![0u8; (aw * ah * 4) as usize];
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.atlas_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &zeros,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(aw * 4),
                    rows_per_image: Some(ah),
                },
                wgpu::Extent3d {
                    width: aw,
                    height: ah,
                    depth_or_array_layers: 1,
                },
            );
        }

        fn record_scene_into_frame_buffers(&mut self, scene: &Scene) -> RenderFrameStats {
            let logical_size = self.size();
            let viewport = Rect::from_xywh(0.0, 0.0, logical_size.width, logical_size.height);
            let mut clips = ClipStack::new(viewport);
            let mut stats = RenderFrameStats::default();
            let mut active_scissor: Option<[u32; 4]> = None;

            self.quad_instances.begin_frame();
            self.shadow_instances.begin_frame();
            self.glyph_instances.begin_frame();
            self.frame_ops.clear();
            if self.frame_ops.capacity() > 4096 {
                self.frame_ops.shrink_to(1024);
            }
            self.atlas_allocator.begin_frame();

            let scale = self.scale_factor;
            let fb_w = self.physical_width;
            let fb_h = self.physical_height;
            let (atlas_w, atlas_h) = self.atlas_allocator.dimensions();

            macro_rules! ensure_scissor {
                ($sc:expr) => {{
                    if active_scissor != Some($sc) {
                        active_scissor = Some($sc);
                        self.frame_ops.push(FrameDrawOp::SetScissor($sc));
                        stats.scissor_changes += 1;
                    }
                }};
            }

            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(rect) => clips.push(*rect),
                    SceneNode::PopClip => clips.pop(),
                    SceneNode::Quad(quad) => {
                        let Some(scissor) = clips.scissor_rect(scale, fb_w, fb_h) else {
                            stats.skipped_clipped += 1;
                            continue;
                        };
                        if let Some(inst) = QuadInstance::from_quad(quad, scale) {
                            if inst.is_visible() {
                                ensure_scissor!(scissor);
                                let idx = self.quad_instances.push(inst);
                                stats.quad_count += 1;
                                if let Some(FrameDrawOp::Quads(range)) = self.frame_ops.last_mut() {
                                    range.end = idx + 1;
                                } else {
                                    self.frame_ops.push(FrameDrawOp::Quads(idx..idx + 1));
                                    stats.draw_calls += 1;
                                }
                            }
                        }
                    }
                    SceneNode::Shadow(shadow) => {
                        let Some(scissor) = clips.scissor_rect(scale, fb_w, fb_h) else {
                            stats.skipped_clipped += 1;
                            continue;
                        };
                        if let Some(inst) = ShadowInstance::from_shadow(shadow, scale) {
                            ensure_scissor!(scissor);
                            let idx = self.shadow_instances.push(inst);
                            stats.shadow_count += 1;
                            if let Some(FrameDrawOp::Shadows(range)) = self.frame_ops.last_mut() {
                                range.end = idx + 1;
                            } else {
                                self.frame_ops.push(FrameDrawOp::Shadows(idx..idx + 1));
                                stats.draw_calls += 1;
                            }
                        }
                    }
                    SceneNode::GlyphRun(run) => {
                        let Some(scissor) = clips.scissor_rect(scale, fb_w, fb_h) else {
                            stats.skipped_clipped += 1;
                            continue;
                        };
                        if !TextShaper::is_valid_glyph_run(run, scale) {
                            continue;
                        }

                        let capped_text = TextShaper::truncate_run_text(&run.text);
                        let shaped = self.shaper.get_or_shape_cached(run, capped_text);
                        let glyph_start_idx = self.glyph_instances.staging.len() as u32;
                        let mut reset_occurred = false;

                        let run_x_px = run.origin.x * scale;
                        for layout_run in &shaped.runs {
                            let run_y = run.origin.y + layout_run.line_y;
                            let run_y_px = run_y * scale;
                            if !run_y.is_finite()
                                || !run_y_px.is_finite()
                                || run_y_px.abs() > TextShaper::MAX_SAFE_TEXT_ORIGIN_PX
                            {
                                continue;
                            }
                            for g in &layout_run.glyphs {
                                let g_px = (run.origin.x + g.x) * scale;
                                let g_py = (run_y + g.y) * scale;
                                if !g_px.is_finite()
                                    || !g_py.is_finite()
                                    || g_px.abs() > TextShaper::MAX_SAFE_TEXT_ORIGIN_PX
                                    || g_py.abs() > TextShaper::MAX_SAFE_TEXT_ORIGIN_PX
                                {
                                    continue;
                                }
                                let phys = g.physical((run_x_px, run_y_px), scale);
                                let key = glyph_cache_key_from_cosmic(phys.cache_key);
                                let rect_opt = if let Some(hit) = self.atlas_allocator.get(&key) {
                                    Some(hit)
                                } else {
                                    let raster = {
                                        let img_opt = self
                                            .shaper
                                            .swash_cache
                                            .get_image(&mut self.shaper.font_system, phys.cache_key)
                                            .as_ref();
                                        img_opt.map(|img| {
                                            let is_color = convert_swash_image_to_rgba8_into(
                                                &mut self.rgba_scratch,
                                                img.content,
                                                &img.data,
                                            );
                                            (
                                                img.placement.width,
                                                img.placement.height,
                                                img.placement.left,
                                                img.placement.top,
                                                is_color,
                                            )
                                        })
                                    };
                                    let Some((gw, gh, left, top, is_color)) = raster else {
                                        continue;
                                    };
                                    self.shaper.note_swash_raster();
                                    match self.atlas_allocator.insert(
                                        key, gw, gh, left, top, is_color,
                                    ) {
                                        AtlasInsertResult::Hit(r)
                                        | AtlasInsertResult::Allocated(r) => {
                                            self.upload_glyph_to_atlas(r, &self.rgba_scratch);
                                            Some(r)
                                        }
                                        AtlasInsertResult::AllocatedAfterReset(r) => {
                                            reset_occurred = true;
                                            self.shaper.reset_swash_cache();
                                            self.clear_atlas_texture();
                                            self.upload_glyph_to_atlas(r, &self.rgba_scratch);
                                            Some(r)
                                        }
                                        AtlasInsertResult::TooLarge => None,
                                    }
                                };

                                if let Some(rect) = rect_opt {
                                    if rect.width > 0 && rect.height > 0 {
                                        let gx = phys.x as f32 + rect.left as f32;
                                        let gy = phys.y as f32 - rect.top as f32;
                                        self.glyph_instances.push(GlyphInstance {
                                            pos_size: [
                                                gx,
                                                gy,
                                                rect.width as f32,
                                                rect.height as f32,
                                            ],
                                            uv_rect: rect.uv_rect(atlas_w, atlas_h),
                                            color: [
                                                run.color.r,
                                                run.color.g,
                                                run.color.b,
                                                run.color.a,
                                            ],
                                            mode: [
                                                if rect.is_color { 1.0 } else { 0.0 },
                                                0.0,
                                                0.0,
                                                0.0,
                                            ],
                                        });
                                    }
                                }
                            }
                        }

                        let glyph_end_idx = self.glyph_instances.staging.len() as u32;
                        if glyph_end_idx > glyph_start_idx {
                            let added = (glyph_end_idx - glyph_start_idx) as usize;
                            stats.glyph_count += added;
                            if reset_occurred {
                                active_scissor = None;
                            }
                            ensure_scissor!(scissor);
                            if !reset_occurred {
                                if let Some(FrameDrawOp::Glyphs(range)) = self.frame_ops.last_mut()
                                {
                                    range.end = glyph_end_idx;
                                } else {
                                    self.frame_ops
                                        .push(FrameDrawOp::Glyphs(glyph_start_idx..glyph_end_idx));
                                    stats.draw_calls += 1;
                                }
                            } else {
                                self.frame_ops
                                    .push(FrameDrawOp::Glyphs(glyph_start_idx..glyph_end_idx));
                                stats.draw_calls += 1;
                            }
                        }

                        if run.underline && shaped.max_line_w > 0.0 {
                            let uw = shaped.max_line_w * scale;
                            let uh = (1.0 * scale).max(1.0);
                            let ux = run.origin.x * scale;
                            let uy = (run.origin.y + shaped.last_line_y + 2.0) * scale;
                            if ux.is_finite()
                                && uy.is_finite()
                                && uw.is_finite()
                                && uh.is_finite()
                                && uw > 0.0
                                && uh > 0.0
                            {
                                ensure_scissor!(scissor);
                                let idx = self.quad_instances.push(QuadInstance {
                                    bounds: [ux, uy, uw, uh],
                                    bg_color: [run.color.r, run.color.g, run.color.b, run.color.a],
                                    border_color: [0.0; 4],
                                    border_widths: [0.0; 4],
                                    corner_radii: [0.0; 4],
                                });
                                stats.quad_count += 1;
                                if let Some(FrameDrawOp::Quads(range)) = self.frame_ops.last_mut() {
                                    range.end = idx + 1;
                                } else {
                                    self.frame_ops.push(FrameDrawOp::Quads(idx..idx + 1));
                                    stats.draw_calls += 1;
                                }
                            }
                        }
                    }
                }
            }

            if self.rgba_scratch.capacity() > 65_536 {
                self.rgba_scratch.shrink_to(16_384);
            }
            stats.atlas_resets = self.atlas_allocator.reset_count();
            stats
        }
    }

    impl RenderSurface for WgpuRenderSurface {
        fn render_scene(&mut self, scene: &Scene) {
            if self.is_minimized || self.physical_width == 0 || self.physical_height == 0 {
                return;
            }
            if self.device_lost.load(Ordering::Acquire) {
                self.needs_recreate = true;
                return;
            }

            let globals = GlobalsUniform {
                viewport: [
                    self.physical_width as f32,
                    self.physical_height as f32,
                    self.scale_factor,
                    0.0,
                ],
            };
            if self.last_uploaded_globals != Some(globals) {
                self.queue
                    .write_buffer(&self.globals_buffer, 0, bytemuck::bytes_of(&globals));
                self.last_uploaded_globals = Some(globals);
            }

            let stats = self.record_scene_into_frame_buffers(scene);
            self.quad_instances.upload(&self.device, &self.queue);
            self.shadow_instances.upload(&self.device, &self.queue);
            self.glyph_instances.upload(&self.device, &self.queue);

            let fb_w = self.physical_width;
            let fb_h = self.physical_height;

            let surface_frame = match &self.target {
                RenderTarget::WindowSurface { surface, config } => {
                    match surface.get_current_texture() {
                        Ok(frame) => {
                            self.consecutive_surface_errors = 0;
                            Some(frame)
                        }
                        Err(wgpu::SurfaceError::Outdated) => {
                            surface.configure(&self.device, config);
                            match surface.get_current_texture() {
                                Ok(frame) => {
                                    self.consecutive_surface_errors = 0;
                                    Some(frame)
                                }
                                Err(_) => {
                                    self.consecutive_surface_errors += 1;
                                    if self.consecutive_surface_errors >= 2 {
                                        self.needs_recreate = true;
                                    }
                                    return;
                                }
                            }
                        }
                        Err(wgpu::SurfaceError::Lost) => {
                            surface.configure(&self.device, config);
                            match surface.get_current_texture() {
                                Ok(frame) => {
                                    self.consecutive_surface_errors = 0;
                                    Some(frame)
                                }
                                Err(_) => {
                                    self.needs_recreate = true;
                                    return;
                                }
                            }
                        }
                        Err(wgpu::SurfaceError::Timeout) => {
                            self.consecutive_surface_errors += 1;
                            if self.consecutive_surface_errors >= 3 {
                                self.needs_recreate = true;
                            }
                            return;
                        }
                        Err(wgpu::SurfaceError::OutOfMemory | wgpu::SurfaceError::Other) => {
                            self.needs_recreate = true;
                            return;
                        }
                    }
                }
                RenderTarget::Offscreen { .. } => None,
            };

            let target_view_owned;
            let target_view: &wgpu::TextureView = match (&self.target, &surface_frame) {
                (RenderTarget::WindowSurface { config, .. }, Some(frame)) => {
                    target_view_owned = frame.texture.create_view(&wgpu::TextureViewDescriptor {
                        format: Some(config.format.remove_srgb_suffix()),
                        ..Default::default()
                    });
                    &target_view_owned
                }
                (RenderTarget::Offscreen { view, .. }, _) => view,
                _ => return,
            };

            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rustcode_render_encoder"),
                });

            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("rustcode_main_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.117,
                                g: 0.117,
                                b: 0.117,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_scissor_rect(0, 0, fb_w, fb_h);
                pass.set_bind_group(0, &self.globals_bind_group, &[]);
                let mut active_pipeline: Option<ActivePipeline> = None;
                for op in &self.frame_ops {
                    match op {
                        FrameDrawOp::SetScissor([x, y, w, h]) => {
                            if *w > 0 && *h > 0 && x + w <= fb_w && y + h <= fb_h {
                                pass.set_scissor_rect(*x, *y, *w, *h);
                            }
                        }
                        FrameDrawOp::Quads(range) if !range.is_empty() => {
                            if let Some(buf) = self.quad_instances.buffer() {
                                if active_pipeline != Some(ActivePipeline::Quad) {
                                    pass.set_pipeline(&self.quad_pipeline);
                                    pass.set_vertex_buffer(0, buf.slice(..));
                                    active_pipeline = Some(ActivePipeline::Quad);
                                }
                                pass.draw(0..6, range.clone());
                            }
                        }
                        FrameDrawOp::Shadows(range) if !range.is_empty() => {
                            if let Some(buf) = self.shadow_instances.buffer() {
                                if active_pipeline != Some(ActivePipeline::Shadow) {
                                    pass.set_pipeline(&self.shadow_pipeline);
                                    pass.set_vertex_buffer(0, buf.slice(..));
                                    active_pipeline = Some(ActivePipeline::Shadow);
                                }
                                pass.draw(0..6, range.clone());
                            }
                        }
                        FrameDrawOp::Glyphs(range) if !range.is_empty() => {
                            if let Some(buf) = self.glyph_instances.buffer() {
                                if active_pipeline != Some(ActivePipeline::Glyph) {
                                    pass.set_pipeline(&self.glyph_pipeline);
                                    pass.set_bind_group(1, &self.atlas_bind_group, &[]);
                                    pass.set_vertex_buffer(0, buf.slice(..));
                                    active_pipeline = Some(ActivePipeline::Glyph);
                                }
                                pass.draw(0..6, range.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }

            self.queue.submit(std::iter::once(encoder.finish()));
            let mut reconfigure_suboptimal = false;
            if let Some(frame) = surface_frame {
                reconfigure_suboptimal = frame.suboptimal;
                frame.present();
            }
            if reconfigure_suboptimal {
                if let RenderTarget::WindowSurface { surface, config } = &self.target {
                    surface.configure(&self.device, config);
                }
            }
            self.last_stats = stats;
        }

        fn size(&self) -> Size {
            Size::new(
                self.physical_width as f32 / self.scale_factor,
                self.physical_height as f32 / self.scale_factor,
            )
        }

        fn resize(&mut self, width: u32, height: u32, scale_factor: f32) {
            self.resize_surface(width, height, scale_factor);
        }
    }

    #[derive(Clone, Debug)]
    struct CachedGlyphCluster {
        byte_start: usize,
        byte_end: usize,
        x_start: f32,
        x_end: f32,
    }

    #[derive(Clone, Debug)]
    struct CachedShapedLine {
        total_width: f32,
        clusters: Vec<CachedGlyphCluster>,
    }

    struct CosmicMeasurerState {
        font_system: FontSystem,
        scratch_buffer: Buffer,
        family_cache: HashMap<String, ResolvedFamily>,
        line_cache: BoundedTextCache<Arc<CachedShapedLine>>,
    }

    impl CosmicMeasurerState {
        const MAX_CACHE_ENTRIES: usize = 2048;
        const MAX_CACHED_LINE_BYTES: usize = 2048;

        fn new() -> Self {
            let mut font_system = create_configured_font_system();
            let scratch_buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 21.0));
            Self {
                font_system,
                scratch_buffer,
                family_cache: HashMap::new(),
                line_cache: BoundedTextCache::new(Self::MAX_CACHE_ENTRIES),
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn shape_cached(
            &mut self,
            text: &str,
            font_family: &str,
            font_size: f32,
            line_height: f32,
            font_weight: u16,
            letter_spacing: f32,
            ligatures: &FontLigatures,
            bold: bool,
            italic: bool,
            tab_size: usize,
        ) -> Arc<CachedShapedLine> {
            let capped = TextShaper::truncate_run_text(text);
            let safe_size = font_size.max(1.0);
            let lookup = TextShapeKeyLookup {
                text: capped,
                font_family,
                font_size_bits: safe_size.to_bits(),
                font_weight,
                letter_spacing_bits: if letter_spacing.is_finite() {
                    letter_spacing.to_bits()
                } else {
                    0.0_f32.to_bits()
                },
                ligatures,
                bold,
                italic,
                tab_size: tab_size.clamp(1, 64) as u16,
            };
            if capped.len() <= Self::MAX_CACHED_LINE_BYTES {
                if let Some(hit) = self.line_cache.get(&lookup) {
                    return Arc::clone(hit);
                }
            }

            let safe_lh = if line_height.is_finite() && line_height > 0.0 {
                line_height
            } else {
                (safe_size * 1.5).round().max(1.0)
            };
            shape_text_into_buffer(
                &mut self.font_system,
                &mut self.scratch_buffer,
                &mut self.family_cache,
                capped,
                font_family,
                safe_size,
                safe_lh,
                font_weight,
                letter_spacing,
                ligatures,
                bold,
                italic,
                tab_size,
            );

            let mut total_width = 0.0_f32;
            let mut clusters: Vec<CachedGlyphCluster> = Vec::new();
            let mut first_run = true;
            for layout_run in self.scratch_buffer.layout_runs() {
                total_width = total_width.max(layout_run.line_w);
                if first_run {
                    first_run = false;
                    for g in layout_run.glyphs.iter() {
                        let x_start = g.x;
                        let x_end = g.x + g.w;
                        if let Some(prev) = clusters.last_mut() {
                            if prev.byte_start == g.start && prev.byte_end == g.end {
                                prev.x_start = prev.x_start.min(x_start);
                                prev.x_end = prev.x_end.max(x_end);
                                continue;
                            }
                        }
                        clusters.push(CachedGlyphCluster {
                            byte_start: g.start,
                            byte_end: g.end,
                            x_start,
                            x_end,
                        });
                    }
                }
            }
            let shaped = Arc::new(CachedShapedLine {
                total_width,
                clusters,
            });
            if capped.len() <= Self::MAX_CACHED_LINE_BYTES {
                self.line_cache
                    .insert(lookup.to_owned_key(), Arc::clone(&shaped));
            }
            shaped
        }
    }

    /// Decode an 8-bit RGBA PNG (as written by `WgpuRenderSurface::save_png`).
    pub fn read_png_rgba(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
        let mut reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .map_err(|e| format!("PNG header: {e}"))?;
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| "PNG is too large".to_string())?;
        let mut data = vec![0; size];
        let info = reader
            .next_frame(&mut data)
            .map_err(|e| format!("PNG data: {e}"))?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err("Expected an 8-bit RGBA PNG".to_string());
        }
        data.truncate(info.buffer_size());
        Ok((info.width, info.height, data))
    }

    /// Cached desktop [`TextMeasurer`] backed by the shared `cosmic_text::FontSystem` setup.
    pub struct CosmicTextMeasurer {
        state: Mutex<CosmicMeasurerState>,
    }

    impl std::fmt::Debug for CosmicTextMeasurer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CosmicTextMeasurer").finish_non_exhaustive()
        }
    }

    impl Default for CosmicTextMeasurer {
        fn default() -> Self {
            Self::new()
        }
    }

    impl CosmicTextMeasurer {
        pub fn new() -> Self {
            Self {
                state: Mutex::new(CosmicMeasurerState::new()),
            }
        }

        /// Returns `(entries, hits, misses, evictions)` for the bounded line-measurement cache.
        pub fn cache_stats(&self) -> (usize, u64, u64, u64) {
            self.state.lock().line_cache.stats()
        }
    }

    fn clamp_to_char_boundary(s: &str, byte_idx: usize) -> usize {
        let mut idx = byte_idx.min(s.len());
        while idx > 0 && !s.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    impl TextMeasurer for CosmicTextMeasurer {
        fn measure_text(
            &self,
            text: &str,
            font: &FontMetrics,
            spec: &TextMeasureSpec<'_>,
        ) -> f32 {
            if text.is_empty()
                || !spec.font_size.is_finite()
                || spec.font_size <= 0.0
                || spec.font_size > TextShaper::MAX_SAFE_FONT_SIZE
            {
                return 0.0;
            }
            let lh = if font.line_height.is_finite() && font.line_height > 0.0 {
                (spec.font_size * 1.5).round().max(1.0)
            } else {
                1.0
            };
            let mut state = self.state.lock();
            state
                .shape_cached(
                    text,
                    spec.font_family,
                    spec.font_size,
                    lh,
                    spec.font_weight,
                    spec.letter_spacing,
                    spec.font_ligatures,
                    spec.bold,
                    spec.italic,
                    spec.tab_size,
                )
                .total_width
        }

        fn measure_line_prefix_width(
            &self,
            line: &str,
            byte_end: usize,
            font: &FontMetrics,
            tab_size: usize,
        ) -> f32 {
            if line.is_empty() || byte_end == 0 || !font.is_finite() || font.font_size <= 0.0 {
                return 0.0;
            }
            let clamped = clamp_to_char_boundary(line, byte_end);
            if clamped == 0 {
                return 0.0;
            }
            let shaped = {
                let mut state = self.state.lock();
                state.shape_cached(
                    line,
                    &font.font_family,
                    font.font_size,
                    font.line_height,
                    font.font_weight,
                    font.letter_spacing,
                    &font.font_ligatures,
                    false,
                    false,
                    tab_size,
                )
            };
            let capped_len = TextShaper::truncate_run_text(line).len();
            if clamped >= capped_len {
                return shaped.total_width;
            }
            if let Some(inside) = shaped
                .clusters
                .iter()
                .find(|c| c.byte_start < clamped && clamped < c.byte_end)
            {
                let seg = &line[inside.byte_start..inside.byte_end];
                let total_g = UnicodeSegmentation::graphemes(seg, true).count();
                if total_g > 1 {
                    let prefix_g =
                        UnicodeSegmentation::graphemes(&line[inside.byte_start..clamped], true)
                            .count();
                    let t = prefix_g as f32 / total_g as f32;
                    return inside.x_start + (inside.x_end - inside.x_start) * t;
                }
                return inside.x_start;
            }
            if let Some(exact) = shaped.clusters.iter().rfind(|c| c.byte_end == clamped) {
                return exact.x_end;
            }
            if let Some(next) = shaped.clusters.iter().find(|c| c.byte_start == clamped) {
                return next.x_start;
            }
            shaped
                .clusters
                .iter()
                .filter(|c| c.byte_end <= clamped)
                .map(|c| c.x_end)
                .max_by(|a, b| a.total_cmp(b))
                .unwrap_or(0.0)
        }

        fn hit_test_line_utf16(
            &self,
            line: &str,
            rel_x: f32,
            font: &FontMetrics,
            tab_size: usize,
            round: bool,
        ) -> usize {
            if line.is_empty()
                || !rel_x.is_finite()
                || rel_x <= 0.0
                || !font.is_finite()
                || font.font_size <= 0.0
            {
                return 0;
            }
            let shaped = {
                let mut state = self.state.lock();
                state.shape_cached(
                    line,
                    &font.font_family,
                    font.font_size,
                    font.line_height,
                    font.font_weight,
                    font.letter_spacing,
                    &font.font_ligatures,
                    false,
                    false,
                    tab_size,
                )
            };
            if shaped.clusters.is_empty() || rel_x >= shaped.total_width {
                return line.encode_utf16().count();
            }
            for c in &shaped.clusters {
                let seg_end = c.byte_end.min(line.len());
                let seg_start = c.byte_start.min(seg_end);
                let seg = &line[seg_start..seg_end];
                let graphemes: Vec<(usize, &str)> =
                    UnicodeSegmentation::grapheme_indices(seg, true).collect();
                if graphemes.len() > 1 {
                    let slot_w = (c.x_end - c.x_start) / graphemes.len() as f32;
                    for (i, (rel_b, g)) in graphemes.iter().enumerate() {
                        let sx = c.x_start + i as f32 * slot_w;
                        let ex = sx + slot_w;
                        let threshold = if round { (sx + ex) * 0.5 } else { ex };
                        if rel_x < threshold {
                            return line[..seg_start + *rel_b].encode_utf16().count();
                        }
                        if i + 1 == graphemes.len() && rel_x <= c.x_end {
                            let end_b = seg_start + *rel_b + g.len();
                            return line[..end_b].encode_utf16().count();
                        }
                    }
                } else if round {
                    let mid = (c.x_start + c.x_end) * 0.5;
                    if rel_x < mid {
                        return line[..seg_start].encode_utf16().count();
                    }
                    if rel_x <= c.x_end {
                        return line[..seg_end].encode_utf16().count();
                    }
                } else if rel_x < c.x_end {
                    return line[..seg_start].encode_utf16().count();
                }
            }
            line.encode_utf16().count()
        }
    }

    /// Return the process-wide cached [`CosmicTextMeasurer`] handle.
    pub fn desktop_text_measurer() -> SharedTextMeasurer {
        static DESKTOP_MEASURER: OnceLock<SharedTextMeasurer> = OnceLock::new();
        DESKTOP_MEASURER
            .get_or_init(|| SharedTextMeasurer::new(CosmicTextMeasurer::new()))
            .clone()
    }
}

#[cfg(feature = "desktop")]
pub use desktop_impl::{
    create_configured_font_system, desktop_text_measurer, read_png_rgba, CosmicTextMeasurer,
    ShapedGlyphInfo,
    ShapedGlyphRun, TextShaper, WgpuRenderSurface,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::color::Rgba;
    use crate::render::geometry::{Edges, Point};

    #[test]
    fn test_corner_radius_clamping_to_half_min_dim() {
        let clamped = clamp_corner_radii(Corners::new(100.0, 20.0, -5.0, f32::NAN), 40.0, 24.0);
        // min(40, 24) / 2 = 12.0
        assert_eq!(clamped, [12.0, 12.0, 0.0, 0.0]);
        assert_eq!(clamp_corner_radii(Corners::all(10.0), 0.0, 20.0), [0.0; 4]);
    }

    #[test]
    fn test_quad_instance_asymmetric_borders_and_clamping() {
        let quad = Quad::new(Rect::from_xywh(10.0, 20.0, 100.0, 30.0))
            .with_background(Rgba::new(0.2, 0.4, 0.6, 0.8))
            .with_border_edges(Rgba::white(), Edges::new(1.0, 2.0, 3.0, 4.0))
            .with_corner_radius(50.0);

        let inst = QuadInstance::from_quad(&quad, 2.0).expect("valid quad");
        assert_eq!(inst.bounds, [20.0, 40.0, 200.0, 60.0]);
        assert_eq!(inst.border_widths, [2.0, 4.0, 6.0, 8.0]);
        // min(200, 60) / 2 = 30.0
        assert_eq!(inst.corner_radii, [30.0, 30.0, 30.0, 30.0]);
        assert!(inst.is_visible());

        // Zero-area or NaN quads return None
        assert!(QuadInstance::from_quad(&Quad::new(Rect::from_xywh(0.0, 0.0, 0.0, 10.0)), 1.0).is_none());
        assert!(QuadInstance::from_quad(&Quad::new(Rect::from_xywh(f32::NAN, 0.0, 10.0, 10.0)), 1.0).is_none());
    }

    #[test]
    fn test_shadow_instance_zero_blur_and_negative_spread() {
        let base = Shadow {
            bounds: Rect::from_xywh(10.0, 20.0, 100.0, 40.0),
            offset: Point::new(2.0, 4.0),
            blur: 0.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.5),
        };
        let zero_blur = ShadowInstance::from_shadow(&base, 1.0).expect("zero blur valid");
        assert_eq!(zero_blur.params[0], 0.0);
        assert_eq!(zero_blur.shadow_rect, [12.0, 24.0, 100.0, 40.0]);

        // Small negative spread shrinks core box safely
        let neg_spread = Shadow {
            spread: -5.0,
            ..base.clone()
        };
        let shrunk = ShadowInstance::from_shadow(&neg_spread, 1.0).expect("partial negative spread");
        assert_eq!(shrunk.shadow_rect, [17.0, 29.0, 90.0, 30.0]);

        // Excessive negative spread collapses to zero area -> None (never panics)
        let collapsed = Shadow {
            spread: -25.0,
            ..base.clone()
        };
        assert!(ShadowInstance::from_shadow(&collapsed, 1.0).is_none());

        // Overflowing blur/spread/offset/scale rejected cleanly instead of emitting +/-inf bounds
        let huge_blur = Shadow {
            blur: f32::MAX,
            ..base.clone()
        };
        assert!(ShadowInstance::from_shadow(&huge_blur, 2.0).is_none());

        let huge_spread = Shadow {
            spread: f32::MAX,
            ..base.clone()
        };
        assert!(ShadowInstance::from_shadow(&huge_spread, 1.0).is_none());

        let huge_scale = ShadowInstance::from_shadow(&base, f32::MAX);
        assert!(huge_scale.is_none());
    }

    #[test]
    fn test_clip_stack_nested_intersection_and_unbalanced_pop() {
        let viewport = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let mut stack = ClipStack::new(viewport);

        // Unbalanced pop on empty stack is a safe no-op
        stack.pop();
        assert_eq!(stack.depth(), 0);
        assert_eq!(stack.current(), viewport);

        // First clip
        stack.push(Rect::from_xywh(100.0, 50.0, 400.0, 300.0));
        assert_eq!(stack.current(), Rect::from_xywh(100.0, 50.0, 400.0, 300.0));

        // Nested clip intersects, never expands beyond parent
        stack.push(Rect::from_xywh(50.0, 100.0, 200.0, 400.0));
        assert_eq!(stack.current(), Rect::from_xywh(100.0, 100.0, 150.0, 250.0));
        assert_eq!(stack.scissor_rect(2.0, 1600, 1200), Some([200, 200, 300, 500]));

        // Disjoint nested clip produces empty scissor
        stack.push(Rect::from_xywh(700.0, 500.0, 50.0, 50.0));
        assert!(stack.is_empty_clip());
        assert_eq!(stack.scissor_rect(1.0, 800, 600), None);

        stack.pop();
        assert_eq!(stack.current(), Rect::from_xywh(100.0, 100.0, 150.0, 250.0));
        stack.pop();
        assert_eq!(stack.current(), Rect::from_xywh(100.0, 50.0, 400.0, 300.0));
        stack.pop();
        assert_eq!(stack.current(), viewport);
    }

    #[test]
    fn test_scene_batch_builder_clips_and_unclosed_push_clip() {
        let mut scene = Scene::new();
        scene.push_clip(Rect::from_xywh(10.0, 10.0, 100.0, 100.0));
        scene.push_quad(Quad::new(Rect::from_xywh(20.0, 20.0, 50.0, 50.0)).with_background(Rgba::white()));
        // Disjoint nested clip skips the quad
        scene.push_clip(Rect::from_xywh(500.0, 500.0, 50.0, 50.0));
        scene.push_quad(Quad::new(Rect::from_xywh(510.0, 510.0, 10.0, 10.0)).with_background(Rgba::black()));
        // Intentionally unclosed PushClip + extra PopClip safety
        scene.pop_clip();
        scene.pop_clip();
        scene.pop_clip();

        let batch = SceneBatchBuilder::build_non_text(
            &scene,
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
            1.5,
            1200,
            900,
        );
        assert_eq!(batch.stats.quad_count, 1);
        assert_eq!(batch.stats.skipped_clipped, 1);
    }

    #[test]
    fn test_glyph_atlas_allocator_hit_and_overflow_reset() {
        let mut atlas = GlyphAtlasAllocator::new(64, 64);
        let key1 = GlyphCacheKey {
            font_id: 1,
            glyph_id: 65,
            font_size_bits: 14.0_f32.to_bits(),
            x_bin: 0,
            y_bin: 0,
            flags: 0,
        };

        atlas.begin_frame();
        match atlas.insert(key1, 16, 16, 1, 12, false) {
            AtlasInsertResult::Allocated(r) => {
                assert_eq!((r.x, r.y, r.width, r.height), (1, 1, 16, 16));
            }
            other => panic!("expected Allocated, got {other:?}"),
        }

        // Frame 2: cache hit reuse
        atlas.begin_frame();
        match atlas.insert(key1, 16, 16, 1, 12, false) {
            AtlasInsertResult::Hit(r) => assert_eq!(r.last_used_frame, 2),
            other => panic!("expected Hit, got {other:?}"),
        }
        assert_eq!(atlas.hit_count(), 1);

        // Overflow small 64x64 atlas with many unique 20x20 glyphs
        let mut saw_reset = false;
        for gid in 100..120u16 {
            let k = GlyphCacheKey {
                glyph_id: gid,
                ..key1
            };
            if matches!(
                atlas.insert(k, 20, 20, 0, 15, false),
                AtlasInsertResult::AllocatedAfterReset(_)
            ) {
                saw_reset = true;
            }
        }
        assert!(saw_reset, "expected atlas overflow reset");
        assert!(atlas.reset_count() >= 1);

        // Oversized glyph returns TooLarge without panicking
        let huge_key = GlyphCacheKey {
            glyph_id: 999,
            ..key1
        };
        assert_eq!(
            atlas.insert(huge_key, 128, 128, 0, 0, false),
            AtlasInsertResult::TooLarge
        );

        // u32::MAX / u32::MAX - 1 dimensions return TooLarge without integer overflow panic
        let max_key = GlyphCacheKey {
            glyph_id: 1000,
            ..key1
        };
        assert_eq!(
            atlas.insert(max_key, u32::MAX, 10, 0, 0, false),
            AtlasInsertResult::TooLarge
        );
        let max_m1_key = GlyphCacheKey {
            glyph_id: 1001,
            ..key1
        };
        assert_eq!(
            atlas.insert(max_m1_key, 10, u32::MAX - 1, 0, 0, false),
            AtlasInsertResult::TooLarge
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_cosmic_text_shaping_ligatures_cjk_emoji_and_rtl() {
        let mut shaper = TextShaper::new();

        // 1. Monospace & programming ligatures
        let mono_run = GlyphRun::new(
            "fn main() -> bool { a !== b && c === d => e }".to_string(),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 500.0, 24.0),
            Rgba::white(),
            14.0,
        )
        .with_font_family("monospace");
        let shaped_mono = shaper.shape_run(&mono_run, 1.0);
        assert!(!shaped_mono.glyphs.is_empty());
        assert!(shaped_mono.total_advance_width > 0.0);

        // 2. CJK + combining mark + RTL + emoji fallback
        let intl_run = GlyphRun::new(
            "你好世界 日本語 e\u{0301} שלום 🚀 👨‍👩‍👧‍👦".to_string(),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 600.0, 24.0),
            Rgba::white(),
            16.0,
        );
        let shaped_intl = shaper.shape_run(&intl_run, 1.5);
        assert!(!shaped_intl.glyphs.is_empty());
        assert!(shaped_intl.total_advance_width > 0.0);

        // 3. Adversarial origins, invalid font sizes, and huge single-line runs must not panic or hang
        for bad_origin in [
            Point::new(f32::NAN, 0.0),
            Point::new(0.0, f32::INFINITY),
            Point::new(1.0e20, 0.0),
            Point::new(1.0e12, 0.0),
        ] {
            let bad_run = GlyphRun::new(
                "hello".to_string(),
                bad_origin,
                Rect::from_xywh(0.0, 0.0, 200.0, 24.0),
                Rgba::white(),
                14.0,
            );
            let shaped = shaper.shape_run(&bad_run, 1.5);
            assert!(shaped.glyphs.is_empty());
        }

        for bad_font_size in [0.0, -4.0, f32::NAN, f32::INFINITY, 1.0e9] {
            let bad_run = GlyphRun::new(
                "hello".to_string(),
                Point::new(0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 200.0, 24.0),
                Rgba::white(),
                bad_font_size,
            );
            let shaped = shaper.shape_run(&bad_run, 1.0);
            assert!(shaped.glyphs.is_empty());
        }

        let long_run = GlyphRun::new(
            "a".repeat(100_000),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 1000.0, 24.0),
            Rgba::white(),
            14.0,
        );
        let shaped_long = shaper.shape_run(&long_run, 1.0);
        assert!(shaped_long.glyphs.len() <= 16_384);
        assert!(shaped_long.text.chars().count() <= 16_384);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_cosmic_text_measurer_matches_text_shaper_and_handles_tabs_cjk() {
        use crate::render::codicons::{codicon, CODICON_FONT_FAMILY, SETI_FONT_FAMILY};
        use crate::render::font::{default_monospace_font_family, default_ui_font_family, FontMetrics};

        let mut shaper = TextShaper::new();
        assert!(shaper
            .font_system
            .db()
            .faces()
            .any(|f| f.families.iter().any(|(n, _)| n == CODICON_FONT_FAMILY)));
        assert!(shaper
            .font_system
            .db()
            .faces()
            .any(|f| f.families.iter().any(|(n, _)| n == SETI_FONT_FAMILY)));

        let measurer = desktop_text_measurer();
        let ui_font = FontMetrics::new(default_ui_font_family(), 13.0)
            .with_measurer(measurer.clone());
        let mono_font = FontMetrics::new(default_monospace_font_family(), 14.0)
            .with_measurer(measurer);

        let ui_run = GlyphRun::new(
            "Explorer: Workspace File Status".to_string(),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 600.0, 24.0),
            Rgba::white(),
            ui_font.font_size,
        )
        .with_font_metrics(&ui_font);
        let ui_shaped = shaper.shape_run(&ui_run, 1.0);
        let ui_measured = ui_font.text_width(&ui_run.text);
        assert!((ui_measured - ui_shaped.total_advance_width).abs() < 1e-3);

        let mono_run = GlyphRun::new(
            "let value = \"中文 🚀\";".to_string(),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 600.0, 24.0),
            Rgba::white(),
            mono_font.font_size,
        )
        .with_font_metrics(&mono_font);
        let mono_shaped = shaper.shape_run(&mono_run, 1.0);
        let mono_measured = mono_font.text_width(&mono_run.text);
        assert!((mono_measured - mono_shaped.total_advance_width).abs() < 1e-3);

        let branch_glyph = codicon("git-branch").unwrap().to_string();
        let icon_run = GlyphRun::new(
            branch_glyph.clone(),
            Point::new(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 50.0, 24.0),
            Rgba::white(),
            ui_font.font_size,
        )
        .with_font_family(CODICON_FONT_FAMILY);
        let icon_shaped = shaper.shape_run(&icon_run, 1.0);
        let icon_measured = ui_font.measure_styled_text(
            &branch_glyph,
            CODICON_FONT_FAMILY,
            ui_font.font_size,
            false,
            false,
        );
        assert!(icon_measured > 0.0);
        assert!((icon_measured - icon_shaped.total_advance_width).abs() < 1e-3);

        // Tabs expand wider at tab_size = 8 than tab_size = 2, and hit-testing round-trips
        let tab_line = "\tx";
        let w2 = mono_font.line_full_width(tab_line, 2);
        let w8 = mono_font.line_full_width(tab_line, 8);
        assert!(w8 > w2);
        let prefix_after_tab = mono_font.line_prefix_width(tab_line, 1, 4);
        assert!(prefix_after_tab > 0.0 && prefix_after_tab < mono_font.line_full_width(tab_line, 4));
        assert_eq!(mono_font.hit_test_line_utf16(tab_line, prefix_after_tab + 0.1, 4, false), 1);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_wgpu_headless_surface_optional_adapter_smoke() {
        match WgpuRenderSurface::new_headless(800, 600, 2.0) {
            Ok(mut surface) => {
                // Logical size = physical / scale_factor
                assert_eq!(surface.size(), Size::new(400.0, 300.0));

                let mut scene = Scene::new();
                scene.push_shadow(Shadow {
                    bounds: Rect::from_xywh(20.0, 20.0, 120.0, 60.0),
                    offset: Point::new(0.0, 4.0),
                    blur: 8.0,
                    spread: 0.0,
                    color: Rgba::new(0.0, 0.0, 0.0, 0.4),
                });
                scene.push_clip(Rect::from_xywh(10.0, 10.0, 300.0, 200.0));
                scene.push_quad(
                    Quad::new(Rect::from_xywh(20.0, 20.0, 120.0, 60.0))
                        .with_background(Rgba::new(0.15, 0.15, 0.18, 1.0))
                        .with_border_edges(Rgba::white(), Edges::new(1.0, 1.0, 2.0, 1.0))
                        .with_corner_radius(8.0),
                );
                scene.push_text(
                    GlyphRun::new(
                        "RustCode GPU -> OK 🚀".to_string(),
                        Point::new(28.0, 32.0),
                        Rect::from_xywh(28.0, 32.0, 200.0, 24.0),
                        Rgba::white(),
                        14.0,
                    )
                    .with_style(false, false, true),
                );
                scene.pop_clip();

                surface.render_scene(&scene);
                assert!(surface.last_frame_stats().quad_count >= 1);
                assert_eq!(surface.last_frame_stats().shadow_count, 1);

                // Guard 0x0 minimized resize without panicking
                surface.resize(0, 0, 2.0);
                assert!(surface.is_minimized());
                surface.render_scene(&scene);

                // Restore non-zero resize
                surface.resize(1280, 720, 1.25);
                assert!(!surface.is_minimized());
                assert_eq!(surface.size(), Size::new(1024.0, 576.0));

                // Re-rendering the same/similar scene reuses GPU instance buffers and hits shaping cache.
                let allocs_before = surface.instance_buffer_alloc_counts();
                let (_, hits_before, _, _) = surface.shaping_cache_stats();
                surface.render_scene(&scene);
                surface.render_scene(&scene);
                let allocs_after = surface.instance_buffer_alloc_counts();
                let (_, hits_after, _, _) = surface.shaping_cache_stats();
                assert_eq!(
                    allocs_before, allocs_after,
                    "steady-state frames must reuse GPU vertex buffers instead of reallocating"
                );
                assert!(
                    hits_after > hits_before,
                    "repeated frames must hit the text-shaping cache"
                );
            }
            Err(_) => {
                // Gracefully skip when running in a headless CI environment without any GPU/WARP adapter.
            }
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_bounded_text_shaping_and_measurer_caches() {
        use crate::render::font::{FontMetrics, TextMeasurer};

        let mut shaper = TextShaper::new();
        let make_run = |text: String, y: f32| {
            GlyphRun::new(
                text,
                Point::new(10.0, y),
                Rect::from_xywh(10.0, y, 400.0, 20.0),
                Rgba::white(),
                14.0,
            )
            .with_font_family("monospace")
        };

        // 1. Origin-independent cache hits (scrolling changes y every frame, must hit cache).
        let r1 = shaper.shape_run(&make_run("let smooth = true;".to_string(), 10.0), 1.0);
        let (_, hits1, misses1, _) = shaper.shaping_cache_stats();
        assert_eq!(hits1, 0);
        assert_eq!(misses1, 1);

        let r2 = shaper.shape_run(&make_run("let smooth = true;".to_string(), 42.5), 1.0);
        let (_, hits2, misses2, _) = shaper.shaping_cache_stats();
        assert_eq!(hits2, 1);
        assert_eq!(misses2, 1);
        assert_eq!(r1.glyphs.len(), r2.glyphs.len());
        assert!((r1.total_advance_width - r2.total_advance_width).abs() < 1e-4);

        // 2. Bounded capacity under churn (RAM cap).
        for i in 0..(TextShaper::MAX_SHAPED_RUN_CACHE_ENTRIES + 300) {
            let run = make_run(format!("tok_{i}"), 0.0);
            let _ = shaper.shape_run(&run, 1.0);
        }
        let (len, _, _, evictions) = shaper.shaping_cache_stats();
        assert!(
            len <= TextShaper::MAX_SHAPED_RUN_CACHE_ENTRIES,
            "shaping cache exceeded cap: {len}"
        );
        assert!(evictions > 0, "expected LRU evictions under churn");

        // 3. CosmicTextMeasurer cache hits and strict cap.
        let measurer = CosmicTextMeasurer::new();
        let font = FontMetrics::new("monospace", 14.0)
            .with_measurer(crate::render::font::SharedTextMeasurer::new(CosmicTextMeasurer::new()));
        let spec = font.as_measure_spec(4);
        let w1 = measurer.measure_text("cached_line_sample", &font, &spec);
        let w2 = measurer.measure_text("cached_line_sample", &font, &spec);
        assert!((w1 - w2).abs() < 1e-5);
        let (_, m_hits, m_misses, _) = measurer.cache_stats();
        assert_eq!(m_hits, 1);
        assert_eq!(m_misses, 1);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_wgpu_hidpi_glyph_run_alignment_scales_1x_1_5x_2x() {
        let logical_w = 800.0_f32;
        let logical_h = 600.0_f32;
        let box_rect = Rect::from_xywh(300.0, 200.0, 200.0, 40.0);
        let text_origin = Point::new(310.0, 208.0);
        let mut ink_counts: Vec<(f32, usize)> = Vec::new();

        let count_ink = |rgba: &[u8], fb_w: u32, fb_h: u32, x0: u32, y0: u32, x1: u32, y1: u32| {
            let mut count = 0usize;
            for py in y0.min(fb_h)..y1.min(fb_h) {
                for px in x0.min(fb_w)..x1.min(fb_w) {
                    let idx = ((py * fb_w + px) * 4) as usize;
                    let (r, g, b) = (rgba[idx], rgba[idx + 1], rgba[idx + 2]);
                    if r > 180 && g > 180 && b > 180 {
                        count += 1;
                    }
                }
            }
            count
        };

        for scale in [1.0_f32, 1.5_f32, 2.0_f32] {
            let phys_w = (logical_w * scale).round() as u32;
            let phys_h = (logical_h * scale).round() as u32;
            let mut surface = match WgpuRenderSurface::new_headless(phys_w, phys_h, scale) {
                Ok(s) => s,
                Err(_) => return,
            };

            let px0 = (box_rect.min_x() * scale).round() as u32;
            let py0 = (box_rect.min_y() * scale).round() as u32;
            let px1 = (box_rect.max_x() * scale).round() as u32;
            let py1 = (box_rect.max_y() * scale).round() as u32;

            // 1. Unclipped scene: glyphs must land strictly inside the scaled physical quad bounds,
            //    with zero ink leaking into the unscaled buggy region [300..500, 200..240].
            let build_scene = |clipped: bool| {
                let mut scene = Scene::new();
                if clipped {
                    scene.push_clip(box_rect);
                }
                scene.push_quad(
                    Quad::new(box_rect).with_background(Rgba::new(0.05, 0.15, 0.35, 1.0)),
                );
                scene.push_text(GlyphRun::new(
                    "RustCode HiDPI".to_string(),
                    text_origin,
                    box_rect,
                    Rgba::white(),
                    14.0,
                ));
                if clipped {
                    scene.pop_clip();
                }
                scene
            };

            let unclipped_scene = build_scene(false);
            surface.render_scene(&unclipped_scene);
            assert_eq!(
                surface.last_frame_stats().atlas_resets,
                0,
                "atlas must not reset on simple HiDPI frame at scale {scale}"
            );
            let rgba = surface.read_rgba().expect("read_rgba unclipped");
            let total_ink = count_ink(&rgba, phys_w, phys_h, 0, 0, phys_w, phys_h);
            let inside_ink = count_ink(&rgba, phys_w, phys_h, px0, py0, px1, py1);
            assert!(
                inside_ink > 0,
                "expected visible glyph ink inside physical quad [{px0}..{px1}, {py0}..{py1}] at scale {scale}"
            );
            assert_eq!(
                inside_ink, total_ink,
                "all glyph ink must lie strictly inside physical quad at scale {scale} (inside={inside_ink}, total={total_ink})"
            );
            if scale >= 1.5 {
                let buggy_unscaled_ink = count_ink(&rgba, phys_w, phys_h, 300, 200, 500, 240);
                assert_eq!(
                    buggy_unscaled_ink, 0,
                    "zero glyph ink must appear in unscaled region [300..500, 200..240] at scale {scale}"
                );
            }
            ink_counts.push((scale, inside_ink));

            // 2. Clipped scene (like modals/sidebars): scaled scissor must NOT clip away glyphs.
            let clipped_scene = build_scene(true);
            surface.render_scene(&clipped_scene);
            let clipped_rgba = surface.read_rgba().expect("read_rgba clipped");
            let clipped_inside = count_ink(&clipped_rgba, phys_w, phys_h, px0, py0, px1, py1);
            let clipped_total = count_ink(&clipped_rgba, phys_w, phys_h, 0, 0, phys_w, phys_h);
            assert_eq!(
                clipped_inside, inside_ink,
                "clipped glyph ink must match unclipped ink at scale {scale}"
            );
            assert_eq!(clipped_inside, clipped_total);

            // 3. Dynamic scale-factor transition clears stale DPI glyphs and stays aligned.
            if (scale - 2.0).abs() < f32::EPSILON {
                let (entries_2x, _, _, _) = surface.atlas_stats();
                assert!(entries_2x > 0);
                surface.resize(800, 600, 1.0);
                let (entries_after_reset, _, _, _) = surface.atlas_stats();
                assert_eq!(
                    entries_after_reset, 0,
                    "changing scale_factor must clear stale glyphs from previous DPI"
                );
                surface.render_scene(&clipped_scene);
                let after_rgba = surface.read_rgba().expect("read_rgba after scale change");
                let after_inside = count_ink(&after_rgba, 800, 600, 300, 200, 500, 240);
                let after_total = count_ink(&after_rgba, 800, 600, 0, 0, 800, 600);
                assert!(after_inside > 0);
                assert_eq!(after_inside, after_total);
            }
        }

        // Rasterized glyph ink area at 2.0x should be significantly larger than at 1.0x (~4x).
        if let (Some(&(_, ink_1x)), Some(&(_, ink_2x))) = (ink_counts.first(), ink_counts.last()) {
            assert!(
                ink_2x > ink_1x * 2,
                "expected 2.0x Retina glyph ink ({ink_2x}) to be >2x the 1.0x ink ({ink_1x})"
            );
        }
    }
}
