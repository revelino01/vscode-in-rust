//! Presentation layer primitives: geometry, colors, scene graph, theme styles, font metrics, and input events.

pub mod codicons;
pub mod color;
pub mod event;
pub mod file_icons;
pub mod font;
pub mod geometry;
pub mod scene;
pub mod surface;
pub mod theme_style;
pub mod view;
pub mod wgpu_surface;

pub use codicons::{
    codicon, measure_label_width, measure_label_width_styled, parse_label, push_label_glyph_runs,
    truncate_label_to_width, LabelSegment, CODICON_FONT_BYTES, CODICON_FONT_FAMILY,
    SETI_FONT_BYTES, SETI_FONT_FAMILY,
};
pub use color::{Hsla, Rgba};
pub use event::{
    ClickTracker, CursorShape, EventResult, ImeComposition, InputEvent, KeyCode, KeyEvent,
    MouseButton, MouseEvent, MouseMoveEvent, ScrollEvent,
};
pub use font::{
    compute_line_height, compute_line_height_for_platform, default_monospace_font_family,
    default_ui_font_family, headless_text_measurer, parse_css_font_features,
    parse_font_family_list, parse_font_ligatures_value, parse_font_weight_str,
    parse_font_weight_value, FontLigatures, FontMetrics, HeadlessTextMeasurer, SharedTextMeasurer,
    TextMeasureSpec, TextMeasurer, EDITOR_FONT_SIZE_DEFAULT, TERMINAL_FONT_SIZE_DEFAULT,
    UI_FONT_SIZE_DEFAULT,
};
pub use file_icons::{FileIcons, FILE_ICON_ADVANCE};
pub use geometry::{Corners, Edges, Point, Rect, Size};
pub use scene::{GlyphRun, Quad, Scene, SceneNode, Shadow};
pub use surface::{MockRenderSurface, RenderSurface};
pub use theme_style::{
    ime_text_display_width, render_ime_preedit, ChromeColors, WidgetColors, WorkbenchThemeStyles,
};
pub use view::{GpuiElement, View, ViewContext};
pub use wgpu_surface::{
    clamp_corner_radii, sanitize_scale_factor, AtlasInsertResult, ClipStack, DrawCommand,
    GlobalsUniform, GlyphAtlasAllocator, GlyphAtlasRect, GlyphCacheKey, GlyphInstance,
    QuadInstance, RenderFrameStats, SceneBatchBuilder, ShadowInstance, DEFAULT_ATLAS_SIZE,
};
#[cfg(feature = "desktop")]
pub use wgpu_surface::{
    create_configured_font_system, desktop_text_measurer, read_png_rgba, CosmicTextMeasurer,
    ShapedGlyphInfo,
    ShapedGlyphRun, TextShaper, WgpuRenderSurface,
};
