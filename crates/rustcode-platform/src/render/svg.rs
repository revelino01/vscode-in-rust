//! SVG rasterization into RGBA8 [`ImageData`] textures using `resvg` + `tiny-skia`,
//! with HiDPI scaling, `currentColor` theme tinting, and a bounded LRU cache.

use crate::render::color::Rgba;
use crate::render::scene::ImageData;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Maximum physical dimension (width or height in pixels) permitted for SVG rasterization.
pub const MAX_SVG_RASTER_DIM: u32 = 4096;

/// Default maximum cached SVG bitmaps in [`SvgCache`].
pub const DEFAULT_SVG_CACHE_CAPACITY: usize = 512;

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn rgba_to_u32_key(color: Option<Rgba>) -> u32 {
    match color {
        None => 0,
        Some(c) => {
            let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
            let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
            let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
            let a = (c.a.clamp(0.0, 1.0) * 255.0).round() as u32;
            // Distinguish `Some(transparent black)` from `None` via non-zero sentinel mix in cache key.
            (r << 24) | (g << 16) | (b << 8) | a
        }
    }
}

/// Replace standalone case-insensitive `currentColor` tokens in SVG markup with `#rrggbb`.
/// Returns `(processed_svg, replaced_any)`.
fn substitute_current_color(svg_text: &str, color: Rgba) -> (String, bool) {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);

    const NEEDLE: &[u8] = b"currentcolor";
    let bytes = svg_text.as_bytes();
    let mut out = String::with_capacity(svg_text.len() + 32);
    let mut i = 0usize;
    let mut replaced = false;

    while i < bytes.len() {
        if i + NEEDLE.len() <= bytes.len()
            && bytes[i..i + NEEDLE.len()]
                .iter()
                .zip(NEEDLE.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            let prev_is_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_');
            let next_idx = i + NEEDLE.len();
            let next_is_ident = next_idx < bytes.len()
                && (bytes[next_idx].is_ascii_alphanumeric()
                    || bytes[next_idx] == b'-'
                    || bytes[next_idx] == b'_');
            if !prev_is_ident && !next_is_ident {
                out.push_str(&hex);
                i = next_idx;
                replaced = true;
                continue;
            }
        }
        // Advance one UTF-8 char
        let ch = svg_text[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, replaced)
}

/// Rasterize raw SVG bytes at `(logical_width, logical_height)` multiplied by `scale_factor`
/// into a premultiplied RGBA8 [`ImageData`] suitable for [`crate::render::scene::ImageQuad`].
///
/// When `current_color` is `Some(color)`, occurrences of `currentColor` in the SVG are resolved
/// to `color` (supporting theme-driven monochrome SVG icons).
pub fn rasterize_svg(
    svg_bytes: &[u8],
    logical_width: f32,
    logical_height: f32,
    scale_factor: f32,
    current_color: Option<Rgba>,
) -> Result<ImageData, String> {
    if svg_bytes.is_empty() {
        return Err("SVG payload is empty".to_string());
    }
    if !logical_width.is_finite()
        || !logical_height.is_finite()
        || logical_width <= 0.0
        || logical_height <= 0.0
    {
        return Err(format!(
            "Invalid SVG logical dimensions: {}x{}",
            logical_width, logical_height
        ));
    }
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let phys_w = (logical_width * scale)
        .round()
        .clamp(1.0, MAX_SVG_RASTER_DIM as f32) as u32;
    let phys_h = (logical_height * scale)
        .round()
        .clamp(1.0, MAX_SVG_RASTER_DIM as f32) as u32;

    let (owned_svg, used_current_color) = match (current_color, std::str::from_utf8(svg_bytes)) {
        (Some(color), Ok(text)) => {
            let (replaced_text, did_replace) = substitute_current_color(text, color);
            (Some(replaced_text), did_replace)
        }
        _ => (None, false),
    };
    let parse_bytes = owned_svg.as_deref().map_or(svg_bytes, str::as_bytes);

    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(parse_bytes, &options)
        .map_err(|e| format!("Failed to parse SVG: {e}"))?;

    let tree_size = tree.size();
    let src_w = tree_size.width();
    let src_h = tree_size.height();
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return Err(format!("SVG has invalid intrinsic size: {src_w}x{src_h}"));
    }

    let mut pixmap = tiny_skia::Pixmap::new(phys_w, phys_h)
        .ok_or_else(|| format!("Failed to allocate {phys_w}x{phys_h} pixmap"))?;

    // Uniform aspect-ratio-preserving fit centered inside the target pixel box.
    let fit_scale = (phys_w as f32 / src_w).min(phys_h as f32 / src_h);
    let draw_w = src_w * fit_scale;
    let draw_h = src_h * fit_scale;
    let offset_x = (phys_w as f32 - draw_w) * 0.5;
    let offset_y = (phys_h as f32 - draw_h) * 0.5;

    let transform =
        tiny_skia::Transform::from_scale(fit_scale, fit_scale).post_translate(offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut pixels = pixmap.take();
    if used_current_color {
        if let Some(color) = current_color {
            if color.a < 1.0 - f32::EPSILON {
                let alpha_scale = color.a.clamp(0.0, 1.0);
                for px in pixels.as_chunks_mut::<4>().0 {
                    px[0] = (px[0] as f32 * alpha_scale).round().clamp(0.0, 255.0) as u8;
                    px[1] = (px[1] as f32 * alpha_scale).round().clamp(0.0, 255.0) as u8;
                    px[2] = (px[2] as f32 * alpha_scale).round().clamp(0.0, 255.0) as u8;
                    px[3] = (px[3] as f32 * alpha_scale).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    // Derive deterministic cache key from SVG content, physical dimensions, and currentColor.
    let svg_hash = fnv1a_bytes(svg_bytes);
    let color_key = rgba_to_u32_key(current_color);
    let has_color = u8::from(current_color.is_some());
    let mut key_buf = [0u8; 21];
    key_buf[0..8].copy_from_slice(&svg_hash.to_le_bytes());
    key_buf[8..12].copy_from_slice(&phys_w.to_le_bytes());
    key_buf[12..16].copy_from_slice(&phys_h.to_le_bytes());
    key_buf[16..20].copy_from_slice(&color_key.to_le_bytes());
    key_buf[20] = has_color;
    let cache_key = fnv1a_bytes(&key_buf);

    ImageData::from_premultiplied_rgba8(phys_w, phys_h, pixels)
        .map(|img| img.with_cache_key(cache_key))
        .ok_or_else(|| "Failed to package rasterized SVG pixmap into ImageData".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SvgCacheKey {
    svg_hash: u64,
    svg_len: usize,
    phys_w: u32,
    phys_h: u32,
    has_color: bool,
    color_rgba8: u32,
}

#[derive(Debug, Clone)]
struct SvgCacheEntry {
    last_used: u64,
    image: ImageData,
}

/// Bounded LRU cache of rasterized SVG [`ImageData`] textures keyed by content hash,
/// physical pixel size, and `currentColor`.
#[derive(Debug)]
pub struct SvgCache {
    max_entries: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    entries: HashMap<SvgCacheKey, SvgCacheEntry>,
}

impl Default for SvgCache {
    fn default() -> Self {
        Self::new(DEFAULT_SVG_CACHE_CAPACITY)
    }
}

impl SvgCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(16),
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: HashMap::new(),
        }
    }

    pub fn rasterize_cached(
        &mut self,
        svg_bytes: &[u8],
        logical_width: f32,
        logical_height: f32,
        scale_factor: f32,
        current_color: Option<Rgba>,
    ) -> Result<ImageData, String> {
        if svg_bytes.is_empty()
            || !logical_width.is_finite()
            || !logical_height.is_finite()
            || logical_width <= 0.0
            || logical_height <= 0.0
        {
            return rasterize_svg(
                svg_bytes,
                logical_width,
                logical_height,
                scale_factor,
                current_color,
            );
        }
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let phys_w = (logical_width * scale)
            .round()
            .clamp(1.0, MAX_SVG_RASTER_DIM as f32) as u32;
        let phys_h = (logical_height * scale)
            .round()
            .clamp(1.0, MAX_SVG_RASTER_DIM as f32) as u32;

        let key = SvgCacheKey {
            svg_hash: fnv1a_bytes(svg_bytes),
            svg_len: svg_bytes.len(),
            phys_w,
            phys_h,
            has_color: current_color.is_some(),
            color_rgba8: rgba_to_u32_key(current_color),
        };

        if let Some(entry) = self.entries.get_mut(&key) {
            self.clock = self.clock.saturating_add(1);
            entry.last_used = self.clock;
            self.hits = self.hits.saturating_add(1);
            return Ok(entry.image.clone());
        }

        self.misses = self.misses.saturating_add(1);
        let image = rasterize_svg(
            svg_bytes,
            logical_width,
            logical_height,
            scale_factor,
            current_color,
        )?;
        if self.entries.len() >= self.max_entries {
            self.evict_oldest_quarter();
        }
        self.clock = self.clock.saturating_add(1);
        self.entries.insert(
            key,
            SvgCacheEntry {
                last_used: self.clock,
                image: image.clone(),
            },
        );
        Ok(image)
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

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `(entries, hits, misses, evictions)`.
    pub fn stats(&self) -> (usize, u64, u64, u64) {
        (self.entries.len(), self.hits, self.misses, self.evictions)
    }
}

/// Process-wide shared SVG rasterization cache for file/folder icons and inline SVG images.
pub fn global_svg_cache() -> &'static Mutex<SvgCache> {
    static CACHE: OnceLock<Mutex<SvgCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(SvgCache::default()))
}

/// Convenience helper rasterizing an SVG through [`global_svg_cache`].
pub fn rasterize_svg_cached(
    svg_bytes: &[u8],
    logical_width: f32,
    logical_height: f32,
    scale_factor: f32,
    current_color: Option<Rgba>,
) -> Result<ImageData, String> {
    let mut cache = global_svg_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    cache.rasterize_cached(
        svg_bytes,
        logical_width,
        logical_height,
        scale_factor,
        current_color,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CURRENT_COLOR_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
        <rect x="2" y="2" width="12" height="12" fill="currentColor"/>
    </svg>"##;

    #[test]
    fn test_rasterize_svg_hidpi_and_current_color_tinting() {
        // 16x16 logical at 2x HiDPI -> 32x32 physical RGBA8
        let red = Rgba::from_hex("#ff0000").unwrap();
        let img_red =
            rasterize_svg(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 2.0, Some(red)).expect("red svg");
        assert_eq!((img_red.width, img_red.height), (32, 32));
        assert!(img_red.premultiplied);
        assert_eq!(img_red.pixels.len(), 32 * 32 * 4);

        // Center pixel (16, 16) must be pure red
        let center = (16 * 32 + 16) * 4;
        assert_eq!(img_red.pixels[center], 255);
        assert_eq!(img_red.pixels[center + 1], 0);
        assert_eq!(img_red.pixels[center + 2], 0);
        assert_eq!(img_red.pixels[center + 3], 255);

        // Corner pixel (0, 0) outside the rect must be transparent
        assert_eq!(&img_red.pixels[0..4], &[0, 0, 0, 0]);

        // Re-rasterizing with blue produces blue pixels and a distinct cache key
        let blue = Rgba::from_hex("#0000ff").unwrap();
        let img_blue =
            rasterize_svg(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 2.0, Some(blue)).expect("blue svg");
        assert_ne!(img_red.cache_key, img_blue.cache_key);
        assert_eq!(img_blue.pixels[center], 0);
        assert_eq!(img_blue.pixels[center + 2], 255);
        assert_eq!(img_blue.pixels[center + 3], 255);

        // Translucent currentColor scales alpha properly
        let half_green = Rgba::new(0.0, 1.0, 0.0, 0.5);
        let img_half =
            rasterize_svg(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 1.0, Some(half_green)).unwrap();
        let c16 = (8 * 16 + 8) * 4;
        assert!((img_half.pixels[c16 + 1] as i32 - 128).abs() <= 2);
        assert!((img_half.pixels[c16 + 3] as i32 - 128).abs() <= 2);
    }

    #[test]
    fn test_svg_cache_hit_miss_and_eviction() {
        let mut cache = SvgCache::new(16);
        let white = Some(Rgba::white());
        let first = cache
            .rasterize_cached(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 1.0, white)
            .unwrap();
        let second = cache
            .rasterize_cached(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 1.0, white)
            .unwrap();
        assert_eq!(first.cache_key, second.cache_key);
        let (len, hits, misses, _) = cache.stats();
        assert_eq!((len, hits, misses), (1, 1, 1));

        // Different HiDPI scale misses cache and produces larger texture
        let hidpi = cache
            .rasterize_cached(SAMPLE_CURRENT_COLOR_SVG, 16.0, 16.0, 2.0, white)
            .unwrap();
        assert_eq!((hidpi.width, hidpi.height), (32, 32));
        assert_eq!(cache.stats().2, 2);

        // Invalid SVG / dimensions return clean Err
        assert!(cache.rasterize_cached(b"", 16.0, 16.0, 1.0, None).is_err());
        assert!(cache
            .rasterize_cached(b"<not-svg", 16.0, 16.0, 1.0, None)
            .is_err());
        assert!(cache
            .rasterize_cached(SAMPLE_CURRENT_COLOR_SVG, 0.0, 16.0, 1.0, None)
            .is_err());

        // Churn beyond capacity triggers bounded eviction
        for sz in 10..40 {
            let _ = cache
                .rasterize_cached(SAMPLE_CURRENT_COLOR_SVG, sz as f32, sz as f32, 1.0, None)
                .unwrap();
        }
        assert!(cache.len() <= 16);
        assert!(cache.stats().3 > 0);
    }
}
