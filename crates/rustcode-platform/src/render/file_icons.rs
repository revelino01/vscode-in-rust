//! Full Icon Theme renderer supporting SVG icons (rasterized via `svg.rs` at HiDPI scale),
//! PNG raster icons, custom icon font glyphs (`fonts` + `fontCharacter` + `fontColor`),
//! file/folder/open-folder/root-folder/root-open-folder icons, `light`/`highContrast` overrides,
//! `hidesExplorerArrows`, built-in `vs-seti`, and built-in `vs-minimal`.

use crate::render::codicons::SETI_FONT_FAMILY;
use crate::render::color::Rgba;
use crate::render::geometry::{Point, Rect};
use crate::render::scene::{GlyphRun, ImageData, ImageQuad, Scene};
use crate::render::svg::rasterize_svg_cached;
use crate::theme::{IconDefinition, IconTheme, ThemeKind, ThemeService};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Horizontal space taken by a file or folder icon, including the gap before the label
/// (VS Code: a 16 px icon box plus 6 px padding).
pub const FILE_ICON_ADVANCE: f32 = 22.0;

/// Side of the square box a file or folder icon is drawn in (VS Code's `16px`).
pub const FILE_ICON_BOX: f32 = 16.0;

/// Maximum cached decoded PNG icons or raw SVG file buffers.
const MAX_ASSET_CACHE_ENTRIES: usize = 256;

/// Backwards-compatible type alias for [`IconThemeRenderer`].
pub type FileIcons = IconThemeRenderer;

// ---------------------------------------------------------------------------
// Built-in `vs-minimal` monochrome SVG icon assets
// ---------------------------------------------------------------------------

const MINIMAL_FILE_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#C5C5C5" d="M13.71 4.29l-3-3L10 1H4L3 2v12l1 1h9l1-1V5l-.29-.71zM13 14H4V2h5v4h4v8zm-3-9V2l3 3h-3z"/>
</svg>"##;

const MINIMAL_FILE_LIGHT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#424242" d="M13.71 4.29l-3-3L10 1H4L3 2v12l1 1h9l1-1V5l-.29-.71zM13 14H4V2h5v4h4v8zm-3-9V2l3 3h-3z"/>
</svg>"##;

const MINIMAL_FILE_HC_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#FFFFFF" d="M13.71 4.29l-3-3L10 1H4L3 2v12l1 1h9l1-1V5l-.29-.71zM13 14H4V2h5v4h4v8zm-3-9V2l3 3h-3z"/>
</svg>"##;

const MINIMAL_FOLDER_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#C5C5C5" d="M14.5 3H7.71l-.85-.85L6.51 2h-5l-.5.5v11l.5.5h13l.5-.5v-10L14.5 3zm-.5 10H2V3h4.29l.86.85.35.15H14v9z"/>
</svg>"##;

const MINIMAL_FOLDER_OPEN_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#C5C5C5" d="M1.5 14h12l.48-.37 1.5-5.5-.48-.63H14V4.5l-.5-.5H7.71l-.86-.85L6.5 3h-5l-.5.5v10l.5.5zM2 4h4.29l.86.85.35.15H13v2.5H4.5l-.48.37L2 12.1V4zm1.28 9l1.36-4.5h9.2l-1.23 4.5H3.28z"/>
</svg>"##;

const MINIMAL_FOLDER_LIGHT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#424242" d="M14.5 3H7.71l-.85-.85L6.51 2h-5l-.5.5v11l.5.5h13l.5-.5v-10L14.5 3zm-.5 10H2V3h4.29l.86.85.35.15H14v9z"/>
</svg>"##;

const MINIMAL_FOLDER_OPEN_LIGHT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#424242" d="M1.5 14h12l.48-.37 1.5-5.5-.48-.63H14V4.5l-.5-.5H7.71l-.86-.85L6.5 3h-5l-.5.5v10l.5.5zM2 4h4.29l.86.85.35.15H13v2.5H4.5l-.48.37L2 12.1V4zm1.28 9l1.36-4.5h9.2l-1.23 4.5H3.28z"/>
</svg>"##;

const MINIMAL_ROOT_FOLDER_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#C5C5C5" d="M14.5 3H7.71l-.85-.85L6.51 2h-5l-.5.5v11l.5.5h13l.5-.5v-10L14.5 3zm-.5 10H2V3h4.29l.86.85.35.15H14v9z"/>
  <circle cx="8" cy="8.5" r="2" fill="#C5C5C5"/>
</svg>"##;

const MINIMAL_ROOT_FOLDER_OPEN_DARK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#C5C5C5" d="M1.5 14h12l.48-.37 1.5-5.5-.48-.63H14V4.5l-.5-.5H7.71l-.86-.85L6.5 3h-5l-.5.5v10l.5.5zM2 4h4.29l.86.85.35.15H13v2.5H4.5l-.48.37L2 12.1V4zm1.28 9l1.36-4.5h9.2l-1.23 4.5H3.28z"/>
  <circle cx="8.5" cy="10.75" r="1.4" fill="#C5C5C5"/>
</svg>"##;

const MINIMAL_ROOT_FOLDER_LIGHT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#424242" d="M14.5 3H7.71l-.85-.85L6.51 2h-5l-.5.5v11l.5.5h13l.5-.5v-10L14.5 3zm-.5 10H2V3h4.29l.86.85.35.15H14v9z"/>
  <circle cx="8" cy="8.5" r="2" fill="#424242"/>
</svg>"##;

const MINIMAL_ROOT_FOLDER_OPEN_LIGHT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <path fill="#424242" d="M1.5 14h12l.48-.37 1.5-5.5-.48-.63H14V4.5l-.5-.5H7.71l-.86-.85L6.5 3h-5l-.5.5v10l.5.5zM2 4h4.29l.86.85.35.15H13v2.5H4.5l-.48.37L2 12.1V4zm1.28 9l1.36-4.5h9.2l-1.23 4.5H3.28z"/>
  <circle cx="8.5" cy="10.75" r="1.4" fill="#424242"/>
</svg>"##;

fn embedded_minimal_svg(uri: &str) -> Option<&'static [u8]> {
    match uri {
        "minimal://file-dark.svg" => Some(MINIMAL_FILE_DARK_SVG),
        "minimal://file-light.svg" => Some(MINIMAL_FILE_LIGHT_SVG),
        "minimal://file-hc.svg" => Some(MINIMAL_FILE_HC_SVG),
        "minimal://folder-dark.svg" => Some(MINIMAL_FOLDER_DARK_SVG),
        "minimal://folder-open-dark.svg" => Some(MINIMAL_FOLDER_OPEN_DARK_SVG),
        "minimal://folder-light.svg" => Some(MINIMAL_FOLDER_LIGHT_SVG),
        "minimal://folder-open-light.svg" => Some(MINIMAL_FOLDER_OPEN_LIGHT_SVG),
        "minimal://root-folder-dark.svg" => Some(MINIMAL_ROOT_FOLDER_DARK_SVG),
        "minimal://root-folder-open-dark.svg" => Some(MINIMAL_ROOT_FOLDER_OPEN_DARK_SVG),
        "minimal://root-folder-light.svg" => Some(MINIMAL_ROOT_FOLDER_LIGHT_SVG),
        "minimal://root-folder-open-light.svg" => Some(MINIMAL_ROOT_FOLDER_OPEN_LIGHT_SVG),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust PNG decoder + bounded caches for PNG and SVG files
// ---------------------------------------------------------------------------

/// Decode raw PNG bytes into a straight-alpha RGBA8 [`ImageData`] suitable for [`ImageQuad`].
pub fn decode_png_bytes(bytes: &[u8]) -> Result<ImageData, String> {
    if bytes.is_empty() {
        return Err("PNG payload is empty".to_string());
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("Failed to read PNG header: {e}"))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output buffer size overflow".to_string())?;
    let mut raw = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("Failed to decode PNG frame: {e}"))?;
    let data = &raw[..info.buffer_size()];
    let pixel_count = (info.width as usize)
        .checked_mul(info.height as usize)
        .ok_or_else(|| "PNG dimensions overflow".to_string())?;

    let rgba = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for chunk in data.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for chunk in data.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Indexed => {
            return Err("Unexpected unexpanded Indexed PNG color type".to_string());
        }
    };

    ImageData::from_rgba8(info.width, info.height, rgba)
        .ok_or_else(|| format!("Invalid decoded PNG dimensions {}x{}", info.width, info.height))
}

#[derive(Debug)]
struct BoundedAssetCache<V> {
    clock: u64,
    max_entries: usize,
    entries: HashMap<PathBuf, (u64, V)>,
}

impl<V: Clone> BoundedAssetCache<V> {
    fn new(max_entries: usize) -> Self {
        Self {
            clock: 0,
            max_entries: max_entries.max(16),
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, path: &Path) -> Option<V> {
        if let Some((stamp, val)) = self.entries.get_mut(path) {
            self.clock = self.clock.saturating_add(1);
            *stamp = self.clock;
            return Some(val.clone());
        }
        None
    }

    fn insert(&mut self, path: PathBuf, val: V) {
        if self.entries.len() >= self.max_entries {
            let drop_count = (self.entries.len() / 4).max(1);
            let mut stamps: Vec<u64> = self.entries.values().map(|(s, _)| *s).collect();
            let nth = drop_count.min(stamps.len().saturating_sub(1));
            let (_, threshold, _) = stamps.select_nth_unstable(nth);
            let cutoff = *threshold;
            let mut remaining = drop_count;
            self.entries.retain(|_, (s, _)| {
                if remaining > 0 && *s <= cutoff {
                    remaining -= 1;
                    false
                } else {
                    true
                }
            });
        }
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(path, (self.clock, val));
    }
}

fn global_png_cache() -> &'static Mutex<BoundedAssetCache<ImageData>> {
    static CACHE: OnceLock<Mutex<BoundedAssetCache<ImageData>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedAssetCache::new(MAX_ASSET_CACHE_ENTRIES)))
}

fn global_svg_file_cache() -> &'static Mutex<BoundedAssetCache<Arc<Vec<u8>>>> {
    static CACHE: OnceLock<Mutex<BoundedAssetCache<Arc<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BoundedAssetCache::new(MAX_ASSET_CACHE_ENTRIES)))
}

/// Load and decode a PNG file from disk into a cached [`ImageData`].
pub fn load_png_cached(path: &Path) -> Result<ImageData, String> {
    {
        let mut cache = global_png_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(img) = cache.get(path) {
            return Ok(img);
        }
    }
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read PNG icon '{}': {e}", path.display()))?;
    let image = decode_png_bytes(&bytes)?;
    let mut cache = global_png_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    cache.insert(path.to_path_buf(), image.clone());
    Ok(image)
}

fn read_svg_file_cached(path: &Path) -> Result<Arc<Vec<u8>>, String> {
    {
        let mut cache = global_svg_file_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(bytes) = cache.get(path) {
            return Ok(bytes);
        }
    }
    let bytes = Arc::new(
        std::fs::read(path)
            .map_err(|e| format!("Failed to read SVG icon '{}': {e}", path.display()))?,
    );
    let mut cache = global_svg_file_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    cache.insert(path.to_path_buf(), bytes.clone());
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// Built-in icon themes + IconThemeRenderer
// ---------------------------------------------------------------------------

fn builtin_seti() -> Arc<IconTheme> {
    static SETI: OnceLock<Arc<IconTheme>> = OnceLock::new();
    SETI.get_or_init(|| Arc::new(IconTheme::builtin_seti()))
        .clone()
}

fn builtin_minimal() -> Arc<IconTheme> {
    static MINIMAL: OnceLock<Arc<IconTheme>> = OnceLock::new();
    MINIMAL
        .get_or_init(|| Arc::new(IconTheme::builtin_minimal()))
        .clone()
}

/// Resolved icon representation emitted by [`IconThemeRenderer`].
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedIcon {
    /// Glyph from a bundled or custom icon theme font (`fonts` + `fontCharacter` + `fontColor`).
    FontGlyph {
        glyph: char,
        font_family: String,
        color: Option<Rgba>,
        size_scale: f32,
    },
    /// Embedded SVG byte payload (e.g. `vs-minimal`).
    SvgBytes {
        svg_bytes: &'static [u8],
        tint: Option<Rgba>,
    },
    /// On-disk SVG icon file (Material Icon Theme, VSCode Icons, Modern Icons, etc.).
    SvgPath {
        path: PathBuf,
        tint: Option<Rgba>,
    },
    /// On-disk PNG raster icon file.
    PngPath { path: PathBuf },
}

fn parse_font_size_scale(raw: Option<&str>, fallback: f32) -> f32 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    if let Some(pct) = s.strip_suffix('%') {
        if let Ok(v) = pct.trim().parse::<f32>() {
            if v.is_finite() && v > 0.0 {
                // VS Code icon themes commonly declare "150%" for 16px-grid icon fonts;
                // clamp to a readable multiplier relative to UI font size.
                return (v / 100.0).clamp(0.75, 1.65);
            }
        }
    }
    if let Some(px) = s.strip_suffix("px") {
        if let Ok(v) = px.trim().parse::<f32>() {
            if v.is_finite() && v > 0.0 {
                return (v / 13.0).clamp(0.75, 1.65);
            }
        }
    }
    fallback
}

/// Full VS Code Icon Theme renderer supporting SVG icons, PNG raster icons, custom icon fonts,
/// file/folder/open-folder/root-folder icons, `light`/`highContrast` overrides, and
/// `hidesExplorerArrows`.
#[derive(Debug, Clone)]
pub struct IconThemeRenderer {
    theme: Option<Arc<IconTheme>>,
    theme_kind: ThemeKind,
    scale_factor: f32,
}

impl Default for IconThemeRenderer {
    fn default() -> Self {
        Self {
            theme: Some(builtin_seti()),
            theme_kind: ThemeKind::Dark,
            scale_factor: 1.0,
        }
    }
}

impl IconThemeRenderer {
    /// Icons for a built-in `workbench.iconTheme` id (`"vs-seti"`, `"vs-minimal"`, or `None` to disable).
    pub fn for_theme(id: Option<&str>, light: bool) -> Self {
        let theme = match id {
            Some("vs-seti") => Some(builtin_seti()),
            Some("vs-minimal") => Some(builtin_minimal()),
            _ => None,
        };
        Self {
            theme,
            theme_kind: if light {
                ThemeKind::Light
            } else {
                ThemeKind::Dark
            },
            scale_factor: 1.0,
        }
    }

    /// Construct a renderer directly from a loaded [`IconTheme`] (including extension-contributed
    /// SVG/PNG/font icon themes such as Material Icon Theme, VSCode Icons, or Modern Icons).
    pub fn from_icon_theme(
        theme: Option<Arc<IconTheme>>,
        theme_kind: ThemeKind,
        scale_factor: f32,
    ) -> Self {
        let safe_scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            theme,
            theme_kind,
            scale_factor: safe_scale,
        }
    }

    /// Construct a renderer synced to the active icon theme and color theme kind in [`ThemeService`].
    pub fn from_theme_service(service: &ThemeService, scale_factor: f32) -> Self {
        let theme = service.active_icon_theme().cloned().map(Arc::new);
        let kind = service.current().kind;
        Self::from_icon_theme(theme, kind, scale_factor)
    }

    pub fn enabled(&self) -> bool {
        self.theme.is_some()
    }

    pub fn theme_id(&self) -> Option<&str> {
        self.theme.as_deref().map(|t| t.id.as_str())
    }

    pub fn theme_kind(&self) -> ThemeKind {
        self.theme_kind
    }

    pub fn set_theme_kind(&mut self, kind: ThemeKind) {
        self.theme_kind = kind;
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        if scale_factor.is_finite() && scale_factor > 0.0 {
            self.scale_factor = scale_factor;
        }
    }

    /// Returns `true` when the active icon theme sets `"hidesExplorerArrows": true`.
    pub fn hides_explorer_arrows(&self) -> bool {
        self.theme
            .as_deref()
            .is_some_and(|t| t.hides_explorer_arrows)
    }

    /// Returns `true` when the active icon theme provides folder or root-folder icons.
    pub fn has_folder_icons(&self) -> bool {
        self.theme
            .as_deref()
            .is_some_and(IconTheme::has_folder_icons)
    }

    /// Return `(font_id, resolved_disk_path)` for custom icon fonts declared in `"fonts"`.
    pub fn custom_font_paths(&self) -> Vec<(String, PathBuf)> {
        let Some(theme) = self.theme.as_deref() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for font in &theme.fonts {
            for src in &font.src {
                if let Some(path) = theme.resolve_asset_path(&src.path) {
                    out.push((font.id.clone(), path));
                    break;
                }
            }
        }
        out
    }

    fn resolve_definition(&self, theme: &IconTheme, def: &IconDefinition) -> Option<ResolvedIcon> {
        // 1. Image path (`iconPath` -> embedded minimal:// SVG, on-disk SVG, or on-disk PNG)
        if let Some(icon_path) = def.icon_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let tint = def.font_color.as_deref().and_then(Rgba::from_hex);
            if let Some(svg_bytes) = embedded_minimal_svg(icon_path) {
                return Some(ResolvedIcon::SvgBytes { svg_bytes, tint });
            }
            if let Some(resolved_path) = theme.resolve_asset_path(icon_path) {
                let ext = resolved_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase());
                match ext.as_deref() {
                    Some("svg") | Some("svgz") => {
                        return Some(ResolvedIcon::SvgPath {
                            path: resolved_path,
                            tint,
                        });
                    }
                    Some("png") => {
                        return Some(ResolvedIcon::PngPath {
                            path: resolved_path,
                        });
                    }
                    _ => {}
                }
            }
        }

        // 2. Font glyph (`fontCharacter` + optional `fontId`, `fontColor`, `fontSize`)
        if let Some(glyph) = def.glyph() {
            let font_def = theme.font_definition(def.font_id.as_deref());
            let font_family = def
                .font_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| font_def.map(|f| f.id.as_str()).filter(|s| !s.is_empty()))
                .unwrap_or(SETI_FONT_FAMILY)
                .to_string();
            let color = def.font_color.as_deref().and_then(Rgba::from_hex);
            // `vs-seti` declares its font at 150% of the label size.
            let default_scale = if font_family.eq_ignore_ascii_case(SETI_FONT_FAMILY) {
                1.5
            } else {
                parse_font_size_scale(font_def.and_then(|f| f.size.as_deref()), 1.2)
            };
            let size_scale = parse_font_size_scale(def.font_size.as_deref(), default_scale);
            return Some(ResolvedIcon::FontGlyph {
                glyph,
                font_family,
                color,
                size_scale,
            });
        }

        None
    }

    /// Backwards-compatible glyph+color lookup for font-based file icons (such as `vs-seti`).
    pub fn resolve(&self, file_name: &str) -> Option<(char, Option<Rgba>)> {
        match self.resolve_file_icon(file_name, None)? {
            ResolvedIcon::FontGlyph { glyph, color, .. } => Some((glyph, color)),
            _ => None,
        }
    }

    /// Resolve a file icon honoring `fileNames`, longest `fileExtensions`, `languageIds`,
    /// default `file`, and `light`/`highContrast` overrides.
    pub fn resolve_file_icon(
        &self,
        file_name: &str,
        language_id: Option<&str>,
    ) -> Option<ResolvedIcon> {
        let theme = self.theme.as_deref()?;
        let (_, def) = theme.resolve_file_for_kind(file_name, language_id, self.theme_kind)?;
        self.resolve_definition(theme, def?)
    }

    /// Resolve a folder icon (`folder`, `folderExpanded`, `rootFolder`, `rootFolderExpanded`,
    /// `folderNames`, `folderNamesExpanded`) honoring `light`/`highContrast` overrides.
    pub fn resolve_folder_icon(
        &self,
        folder_name: &str,
        expanded: bool,
        is_root: bool,
    ) -> Option<ResolvedIcon> {
        let theme = self.theme.as_deref()?;
        let (_, def) =
            theme.resolve_folder_for_kind(folder_name, expanded, is_root, self.theme_kind)?;
        self.resolve_definition(theme, def?)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_resolved(
        &self,
        scene: &mut Scene,
        icon: ResolvedIcon,
        origin: Point,
        row_height: f32,
        font_size: f32,
        fallback: Rgba,
    ) -> f32 {
        if !origin.x.is_finite()
            || !origin.y.is_finite()
            || !row_height.is_finite()
            || !font_size.is_finite()
            || font_size <= 0.0
        {
            return 0.0;
        }
        let safe_row_h = row_height.max(1.0);
        // Image icons fill a 16 px box; the box is centred on the row's real pixel centre.
        let icon_dim = FILE_ICON_BOX.min(safe_row_h.max(12.0));
        let iy = origin.y + (safe_row_h - icon_dim) * 0.5;

        match icon {
            ResolvedIcon::FontGlyph {
                glyph,
                font_family,
                color,
                size_scale,
            } => {
                let size = font_size * size_scale;
                if !size.is_finite() || size <= 0.0 {
                    return 0.0;
                }
                // The glyph's line box is the whole row, so its em box sits on the row's
                // centre (not on the label's baseline), and its em box is centred on the
                // 16 px icon box.
                let gx = origin.x + (FILE_ICON_BOX - size) * 0.5;
                let rect = Rect::from_xywh(gx, origin.y, size.max(FILE_ICON_ADVANCE), safe_row_h);
                scene.push_finite_text(
                    GlyphRun::new(
                        glyph.to_string(),
                        Point::new(gx, origin.y),
                        rect,
                        color.unwrap_or(fallback),
                        size,
                    )
                    .with_font_family(&font_family)
                    .with_line_height(safe_row_h),
                );
                FILE_ICON_ADVANCE
            }
            ResolvedIcon::SvgBytes { svg_bytes, tint } => {
                match rasterize_svg_cached(
                    svg_bytes,
                    icon_dim,
                    icon_dim,
                    self.scale_factor,
                    tint,
                ) {
                    Ok(image) => {
                        let rect = Rect::from_xywh(origin.x, iy, icon_dim, icon_dim);
                        scene.push_finite_image(ImageQuad::new(rect, image));
                        FILE_ICON_ADVANCE
                    }
                    Err(_) => 0.0,
                }
            }
            ResolvedIcon::SvgPath { path, tint } => {
                let Ok(svg_bytes) = read_svg_file_cached(&path) else {
                    return 0.0;
                };
                match rasterize_svg_cached(
                    &svg_bytes,
                    icon_dim,
                    icon_dim,
                    self.scale_factor,
                    tint,
                ) {
                    Ok(image) => {
                        let rect = Rect::from_xywh(origin.x, iy, icon_dim, icon_dim);
                        scene.push_finite_image(ImageQuad::new(rect, image));
                        FILE_ICON_ADVANCE
                    }
                    Err(_) => 0.0,
                }
            }
            ResolvedIcon::PngPath { path } => {
                let Ok(image) = load_png_cached(&path) else {
                    return 0.0;
                };
                let src_w = image.width.max(1) as f32;
                let src_h = image.height.max(1) as f32;
                let fit = (icon_dim / src_w).min(icon_dim / src_h);
                let draw_w = (src_w * fit).max(1.0);
                let draw_h = (src_h * fit).max(1.0);
                let dx = origin.x + (icon_dim - draw_w) * 0.5;
                let dy = iy + (icon_dim - draw_h) * 0.5;
                let rect = Rect::from_xywh(dx, dy, draw_w, draw_h);
                scene.push_finite_image(ImageQuad::new(rect, image));
                FILE_ICON_ADVANCE
            }
        }
    }

    /// Draw the icon for `file_name` with its box starting at `origin`. Returns the advance
    /// (`FILE_ICON_ADVANCE`, or `0.0` when nothing was drawn).
    pub fn push(
        &self,
        scene: &mut Scene,
        file_name: &str,
        origin: Point,
        row_height: f32,
        font_size: f32,
        fallback: Rgba,
    ) -> f32 {
        self.push_file(scene, file_name, None, origin, row_height, font_size, fallback)
    }

    /// Draw the icon for `file_name` (with optional explicit `language_id`) into `scene`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_file(
        &self,
        scene: &mut Scene,
        file_name: &str,
        language_id: Option<&str>,
        origin: Point,
        row_height: f32,
        font_size: f32,
        fallback: Rgba,
    ) -> f32 {
        let Some(icon) = self.resolve_file_icon(file_name, language_id) else {
            return 0.0;
        };
        self.push_resolved(scene, icon, origin, row_height, font_size, fallback)
    }

    /// Draw the icon for a folder (regular or root, collapsed or expanded) into `scene`.
    #[allow(clippy::too_many_arguments)]
    pub fn push_folder(
        &self,
        scene: &mut Scene,
        folder_name: &str,
        expanded: bool,
        is_root: bool,
        origin: Point,
        row_height: f32,
        font_size: f32,
        fallback: Rgba,
    ) -> f32 {
        let Some(icon) = self.resolve_folder_icon(folder_name, expanded, is_root) else {
            return 0.0;
        };
        self.push_resolved(scene, icon, origin, row_height, font_size, fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_test_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            writer.write_image_data(rgba).expect("png data");
        }
        buf
    }

    #[test]
    fn test_file_icons_sit_in_a_16px_box_on_the_row_centre() {
        let icons = FileIcons::default();
        let mut scene = Scene::new();
        let advance = icons.push(
            &mut scene,
            "app.py",
            Point::new(40.0, 100.0),
            22.0,
            13.0,
            Rgba::white(),
        );
        assert_eq!(advance, FILE_ICON_ADVANCE);
        let run = scene.glyph_runs()[0].clone();
        // vs-seti glyphs are 150% of the label size, with the row as their line box.
        assert!((run.font_size - 19.5).abs() < 0.01);
        assert_eq!(run.origin.y, 100.0);
        assert_eq!(run.line_height, Some(22.0));
        let em_centre_x = run.origin.x + run.font_size * 0.5;
        assert!((em_centre_x - (40.0 + FILE_ICON_BOX * 0.5)).abs() < 0.01);

        let minimal = FileIcons::for_theme(Some("vs-minimal"), false);
        let mut img_scene = Scene::new();
        minimal.push(&mut img_scene, "app.py", Point::new(0.0, 100.0), 22.0, 13.0, Rgba::white());
        let img = img_scene.images()[0];
        assert_eq!((img.bounds.width(), img.bounds.height()), (16.0, 16.0));
        assert_eq!(img.bounds.min_y(), 103.0);
    }

    #[test]
    fn test_file_icons_draw_seti_glyph_and_can_be_disabled() {
        let icons = FileIcons::default();
        let mut scene = Scene::new();
        let advance = icons.push(
            &mut scene,
            "main.rs",
            Point::new(0.0, 0.0),
            22.0,
            13.0,
            Rgba::new(1.0, 1.0, 1.0, 1.0),
        );
        assert_eq!(advance, FILE_ICON_ADVANCE);
        assert_eq!(scene.glyph_runs()[0].font_family, SETI_FONT_FAMILY);

        assert!(!FileIcons::for_theme(None, false).enabled());
        assert!(FileIcons::for_theme(Some("vs-seti"), true)
            .resolve("a.json")
            .is_some());
    }

    #[test]
    fn test_vs_minimal_renders_svg_file_and_folder_icons_with_light_and_hc_overrides() {
        let mut dark = IconThemeRenderer::for_theme(Some("vs-minimal"), false);
        dark.set_scale_factor(2.0);
        assert!(dark.enabled());
        assert!(dark.has_folder_icons());
        assert!(!dark.hides_explorer_arrows());

        let mut scene = Scene::new();
        let adv_file = dark.push(&mut scene, "app.rs", Point::new(4.0, 2.0), 22.0, 13.0, Rgba::white());
        let adv_folder = dark.push_folder(
            &mut scene,
            "src",
            false,
            false,
            Point::new(4.0, 24.0),
            22.0,
            13.0,
            Rgba::white(),
        );
        let adv_root_open = dark.push_folder(
            &mut scene,
            "workspace",
            true,
            true,
            Point::new(4.0, 46.0),
            22.0,
            13.0,
            Rgba::white(),
        );
        assert_eq!(adv_file, FILE_ICON_ADVANCE);
        assert_eq!(adv_folder, FILE_ICON_ADVANCE);
        assert_eq!(adv_root_open, FILE_ICON_ADVANCE);
        let images = scene.images();
        assert_eq!(images.len(), 3);
        // Rasterized at 2x HiDPI (~16*2 = 32px)
        assert!(images[0].image.width >= 30 && images[0].image.height >= 30);
        assert_ne!(images[1].image.cache_key, images[2].image.cache_key);

        // Light & High Contrast switch icon payloads
        let light = IconThemeRenderer::for_theme(Some("vs-minimal"), true);
        let mut light_scene = Scene::new();
        light.push(&mut light_scene, "app.rs", Point::new(0.0, 0.0), 22.0, 13.0, Rgba::black());
        assert_ne!(
            light_scene.images()[0].image.cache_key,
            images[0].image.cache_key
        );

        let hc = IconThemeRenderer::from_icon_theme(
            Some(Arc::new(IconTheme::builtin_minimal())),
            ThemeKind::HighContrast,
            1.0,
        );
        let mut hc_scene = Scene::new();
        hc.push(&mut hc_scene, "app.rs", Point::new(0.0, 0.0), 22.0, 13.0, Rgba::white());
        assert_ne!(
            hc_scene.images()[0].image.cache_key,
            light_scene.images()[0].image.cache_key
        );
    }

    #[test]
    fn test_material_icon_theme_svg_png_custom_font_folders_overrides_and_hides_arrows() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let icons_dir = tmp.path().join("icons");
        std::fs::create_dir_all(&icons_dir).unwrap();

        let svg_rust = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="#DEA584"/></svg>"##;
        let svg_rust_light = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="#8A4B2A"/></svg>"##;
        let svg_rust_hc = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="#FFFFFF"/></svg>"##;
        let svg_folder_src = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="1" y="3" width="14" height="10" fill="#4CAF50"/></svg>"##;
        let svg_folder_src_open = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="1" y="5" width="14" height="8" fill="#81C784"/></svg>"##;
        let svg_root = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" fill="#2196F3"/></svg>"##;
        let svg_root_open = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="4" width="12" height="10" fill="#64B5F6"/></svg>"##;

        std::fs::write(icons_dir.join("rust.svg"), svg_rust).unwrap();
        std::fs::write(icons_dir.join("rust-light.svg"), svg_rust_light).unwrap();
        std::fs::write(icons_dir.join("rust-hc.svg"), svg_rust_hc).unwrap();
        std::fs::write(icons_dir.join("folder-src.svg"), svg_folder_src).unwrap();
        std::fs::write(icons_dir.join("folder-src-open.svg"), svg_folder_src_open).unwrap();
        std::fs::write(icons_dir.join("root.svg"), svg_root).unwrap();
        std::fs::write(icons_dir.join("root-open.svg"), svg_root_open).unwrap();

        // 4x4 bright green PNG icon for `.pngicon` files
        let mut green_pixels = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            green_pixels.extend_from_slice(&[0, 220, 40, 255]);
        }
        let png_bytes = encode_test_png(4, 4, &green_pixels);
        std::fs::write(icons_dir.join("badge.png"), &png_bytes).unwrap();

        let json_path = tmp.path().join("material-icons.json");
        std::fs::write(
            &json_path,
            r##"{
                "hidesExplorerArrows": true,
                "fonts": [
                    {
                        "id": "material-glyphs",
                        "src": [{ "path": "./icons/material.woff", "format": "woff" }],
                        "size": "140%"
                    }
                ],
                "iconDefinitions": {
                    "rust": { "iconPath": "./icons/rust.svg" },
                    "rust_light": { "iconPath": "./icons/rust-light.svg" },
                    "rust_hc": { "iconPath": "./icons/rust-hc.svg" },
                    "badge": { "iconPath": "./icons/badge.png" },
                    "custom_glyph": { "fontCharacter": "\\E901", "fontColor": "#FF8800", "fontId": "material-glyphs" },
                    "folder_src": { "iconPath": "./icons/folder-src.svg" },
                    "folder_src_open": { "iconPath": "./icons/folder-src-open.svg" },
                    "root": { "iconPath": "./icons/root.svg" },
                    "root_open": { "iconPath": "./icons/root-open.svg" }
                },
                "file": "rust",
                "folder": "folder_src",
                "folderExpanded": "folder_src_open",
                "rootFolder": "root",
                "rootFolderExpanded": "root_open",
                "fileExtensions": {
                    "rs": "rust",
                    "pngicon": "badge",
                    "glyph": "custom_glyph"
                },
                "folderNames": { "src": "folder_src" },
                "folderNamesExpanded": { "src": "folder_src_open" },
                "light": {
                    "fileExtensions": { "rs": "rust_light" }
                },
                "highContrast": {
                    "fileExtensions": { "rs": "rust_hc" }
                }
            }"##,
        )
        .unwrap();

        let mut svc = ThemeService::new();
        svc.load_icon_theme_from_disk("material-icon-theme", "Material Icon Theme", &json_path)
            .expect("load material icon theme");
        svc.set_icon_theme("material-icon-theme")
            .expect("activate material icon theme");

        let renderer = IconThemeRenderer::from_theme_service(&svc, 2.0);
        assert!(renderer.enabled());
        assert!(renderer.hides_explorer_arrows());
        assert!(renderer.has_folder_icons());
        assert_eq!(renderer.custom_font_paths().len(), 1);

        let mut scene = Scene::new();
        // 1. SVG file icon rasterized at 2x HiDPI -> ImageQuad
        assert_eq!(
            renderer.push(&mut scene, "lib.rs", Point::new(0.0, 0.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        // 2. PNG raster file icon decoded -> ImageQuad with green pixels
        assert_eq!(
            renderer.push(&mut scene, "logo.pngicon", Point::new(0.0, 22.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        // 3. Custom font glyph file icon -> GlyphRun with custom font family & color
        assert_eq!(
            renderer.push(&mut scene, "foo.glyph", Point::new(0.0, 44.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        // 4. Folder, expanded folder, root folder, expanded root folder -> ImageQuads
        assert_eq!(
            renderer.push_folder(&mut scene, "src", false, false, Point::new(0.0, 66.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        assert_eq!(
            renderer.push_folder(&mut scene, "src", true, false, Point::new(0.0, 88.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        assert_eq!(
            renderer.push_folder(&mut scene, "my-app", false, true, Point::new(0.0, 110.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );
        assert_eq!(
            renderer.push_folder(&mut scene, "my-app", true, true, Point::new(0.0, 132.0), 22.0, 13.0, Rgba::white()),
            FILE_ICON_ADVANCE
        );

        let imgs = scene.images();
        assert_eq!(imgs.len(), 6); // rust.svg, badge.png, folder_src, folder_src_open, root, root_open
        // PNG icon decoded exact 4x4 green pixels
        assert_eq!((imgs[1].image.width, imgs[1].image.height), (4, 4));
        assert_eq!(&imgs[1].image.pixels[0..4], &[0, 220, 40, 255]);
        // Distinct textures for collapsed vs expanded folders & root folders
        assert_ne!(imgs[2].image.cache_key, imgs[3].image.cache_key);
        assert_ne!(imgs[4].image.cache_key, imgs[5].image.cache_key);

        let runs = scene.glyph_runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].font_family, "material-glyphs");
        assert_eq!(runs[0].text, "\u{e901}");
        assert_eq!(runs[0].color, Rgba::from_hex("#FF8800").unwrap());

        // 5. Light and High Contrast overrides resolve different SVGs
        let mut light_renderer = renderer.clone();
        light_renderer.set_theme_kind(ThemeKind::Light);
        let mut light_scene = Scene::new();
        light_renderer.push(&mut light_scene, "lib.rs", Point::new(0.0, 0.0), 22.0, 13.0, Rgba::black());
        assert_ne!(
            light_scene.images()[0].image.cache_key,
            imgs[0].image.cache_key
        );

        let mut hc_renderer = renderer;
        hc_renderer.set_theme_kind(ThemeKind::HighContrast);
        let mut hc_scene = Scene::new();
        hc_renderer.push(&mut hc_scene, "lib.rs", Point::new(0.0, 0.0), 22.0, 13.0, Rgba::white());
        assert_ne!(
            hc_scene.images()[0].image.cache_key,
            imgs[0].image.cache_key
        );
        assert_ne!(
            hc_scene.images()[0].image.cache_key,
            light_scene.images()[0].image.cache_key
        );
    }
}
