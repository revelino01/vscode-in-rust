//! Presentation layer primitives: geometry, colors, scene graph, theme styles, font metrics, and input events.

pub mod codicons;
pub mod color;
pub mod event;
pub mod file_icons;
pub mod font;
pub mod geometry;
pub mod markdown;
pub mod png_diff;
pub mod scene;
pub mod scrollbar_fade;
pub mod surface;
pub mod svg;
pub mod theme_style;
pub mod view;
pub mod wgpu_surface;

pub use codicons::{
    active_product_icon_theme, codicon, codicon_modifier_transform, label_has_animation,
    measure_label_width, measure_label_width_styled, parse_label, parse_label_animated,
    parse_label_animated_with_theme, push_label_glyph_runs, push_label_glyph_runs_animated,
    push_label_glyph_runs_with_product_theme, resolve_codicon, resolve_codicon_with_theme,
    set_active_product_icon_theme, truncate_label_to_width, AnimatedLabelSegment, CodiconModifier,
    LabelSegment, CODICON_FONT_BYTES, CODICON_FONT_FAMILY, SETI_FONT_BYTES, SETI_FONT_FAMILY,
};
pub use color::{Hsla, Rgba};
pub use event::{
    ClickTracker, CursorShape, EventResult, ImeComposition, InputEvent, KeyCode, KeyEvent,
    MouseButton, MouseEvent, MouseMoveEvent, ScrollEvent,
};
pub use font::{
    compute_line_height, compute_line_height_for_platform, default_monospace_font_family,
    default_ui_font_family, headless_text_measurer, line_may_have_rtl, parse_css_font_features,
    parse_font_family_list, parse_font_ligatures_value, parse_font_weight_str,
    parse_font_weight_value, parse_generic_font_family, resolve_font_family_chain,
    BidiGraphemeSlot, BidiHitTestResult, BidiLineLayout, BidiVisualRun, CaretAffinity,
    FontLigatures, FontMetrics, GenericFontFamily, HeadlessTextMeasurer, ResolvedFontFamily,
    SharedTextMeasurer, TextDirection, TextMeasureSpec, TextMeasurer, EDITOR_FONT_SIZE_DEFAULT,
    TERMINAL_FONT_SIZE_DEFAULT, UI_FONT_SIZE_DEFAULT,
};
pub use file_icons::{
    decode_png_bytes, load_png_cached, FileIcons, IconThemeRenderer, ResolvedIcon,
    FILE_ICON_ADVANCE, FILE_ICON_BOX,
};
pub use geometry::{Corners, Edges, Point, Rect, Size, Transform2D};
pub use markdown::{
    decode_remote_image, is_remote_image_url, measure_markdown, parse_markdown, remote_image_urls,
    render_markdown, InlineStyle, MarkdownLinkHit, MarkdownRenderOptions, MarkdownRenderResult,
    MarkdownSurfaceState, MdBlock, MdInline, MdListItem, RemoteImage, RemoteImages, TableAlign,
};
pub use png_diff::{
    compare_or_update_golden, diff_rgba, read_png_rgba, write_png_rgba, GoldenOutcome,
    DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
};
pub use scene::{
    GlyphRun, ImageData, ImageQuad, LineCap, LineJoin, Quad, RoundedShadow, Scene, SceneNode,
    Shadow, StrokeStyle, VectorPath,
};
pub use scrollbar_fade::{
    scrollbar_opacity, scrollbar_pointer, scrollbar_pointer_moved, scrollbar_pointer_moved_at,
    scrollbars_animating, ScrollbarFade, SCROLLBAR_FADE, SCROLLBAR_HIDE_DELAY,
};
pub use surface::{MockRenderSurface, RenderSurface};
pub use svg::{
    global_svg_cache, rasterize_svg, rasterize_svg_cached, SvgCache, DEFAULT_SVG_CACHE_CAPACITY,
    MAX_SVG_RASTER_DIM,
};
pub use theme_style::{
    ime_text_display_width, render_ime_preedit, ChartColors, ChromeColors, DiffEditorColors,
    EditorDecorationColors, GitDecorationColors, InteractiveStateColors, ModernUi,
    SymbolIconColors,
    TerminalAnsiColors, WidgetColors, WorkbenchThemeStyles,
};
pub use view::{GpuiElement, View, ViewContext};
pub use wgpu_surface::{
    clamp_corner_radii, linear_light_glyph_coverage, sanitize_scale_factor,
    srgb_channel_to_linear, AtlasInsertResult, AtlasTryInsertResult, ClipStack, DrawCommand,
    GlobalsUniform, GlyphAaMode, GlyphAtlasAllocator, GlyphAtlasRect, GlyphCacheKey,
    GlyphInstance, ImageInstance, PathSegmentInstance, QuadInstance, RenderFrameStats,
    SceneBatchBuilder, ShadowInstance, TransformStack, DEFAULT_ATLAS_SIZE,
    DEFAULT_IMAGE_ATLAS_SIZE, MAX_IMAGE_ATLAS_TILE_DIM,
};
#[cfg(feature = "desktop")]
pub use wgpu_surface::{
    create_configured_font_system, desktop_text_measurer, prewarm_system_fonts, CosmicTextMeasurer,
    ShapedGlyphInfo, ShapedGlyphRun, TextShaper, WgpuRenderSurface,
};
