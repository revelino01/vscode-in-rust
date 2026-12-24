//! Shared Rich Markdown parser, word-wrapping layout engine, and GPU [`Scene`] renderer.
//!
//! Used across Editor Hover popovers, Extensions Detail READMEs, Notebook Markdown cells,
//! Release Notes / Markdown Previews, and Welcome / Walkthroughs.

use crate::render::codicons::push_label_glyph_runs;
use crate::render::color::Rgba;
use crate::render::event::CursorShape;
use crate::render::file_icons::{decode_png_bytes, load_png_cached};
use crate::render::font::FontMetrics;
use crate::render::geometry::{Edges, Point, Rect};
use crate::render::scene::{GlyphRun, ImageData, ImageQuad, Quad, Scene};
use crate::render::svg::rasterize_svg_cached;
use crate::render::theme_style::WorkbenchThemeStyles;
use crate::theme::{ColorTheme, FontStyle, TextMateThemeMatcher, ThemeService};
use std::path::{Component, Path, PathBuf};

// ---------------------------------------------------------------------------
// AST types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdInline {
    Text {
        text: String,
        style: InlineStyle,
    },
    Code(String),
    Link {
        label: String,
        url: String,
        style: InlineStyle,
    },
    Image {
        alt: String,
        src: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdListItem {
    pub depth: usize,
    pub ordered_index: Option<usize>,
    pub checked: Option<bool>,
    pub inlines: Vec<MdInline>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading {
        level: u8,
        inlines: Vec<MdInline>,
    },
    Paragraph(Vec<MdInline>),
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    Table {
        headers: Vec<Vec<MdInline>>,
        alignments: Vec<TableAlign>,
        rows: Vec<Vec<Vec<MdInline>>>,
    },
    Blockquote(Vec<MdBlock>),
    List(Vec<MdListItem>),
    HorizontalRule,
    Image {
        alt: String,
        src: String,
    },
}

/// A web image a view downloaded for its Markdown (an extension README, for instance).
#[derive(Debug, Clone)]
pub enum RemoteImage {
    Raster(ImageData),
    /// Kept as bytes and drawn at the size the layout asks for.
    Svg(std::sync::Arc<Vec<u8>>),
}

/// Downloaded web images by the address written in the Markdown.
pub type RemoteImages = std::collections::HashMap<String, RemoteImage>;

/// Largest side, in pixels, a downloaded raster image is kept at. Bigger ones are scaled down
/// (README pages draw them at most a page wide).
pub const REMOTE_IMAGE_MAX_SIDE: u32 = 1600;

/// Decode a downloaded image. PNG, JPEG, GIF (its first frame) and SVG are drawn; other
/// formats return `None`, and the Markdown keeps showing the image's alt text as a link to it.
pub fn decode_remote_image(bytes: &[u8], content_type: Option<&str>) -> Option<RemoteImage> {
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG_SIGNATURE) {
        return decode_png_bytes(bytes)
            .ok()
            .and_then(fit_remote_raster)
            .map(RemoteImage::Raster);
    }
    let format = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(image::ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(image::ImageFormat::Gif)
    } else {
        None
    };
    if let Some(format) = format {
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode().ok()?.into_rgba8();
        let (width, height) = rgba.dimensions();
        return ImageData::from_rgba8(width, height, rgba.into_raw())
            .and_then(fit_remote_raster)
            .map(RemoteImage::Raster);
    }
    let declared_svg = content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("svg"));
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    let looks_svg =
        head.contains("<svg") || (head.trim_start().starts_with("<?xml") && head.contains("svg"));
    if declared_svg || looks_svg {
        // Reject markup that can't be drawn now, so the alt text link stays.
        rasterize_svg_cached(bytes, 32.0, 32.0, 1.0, None).ok()?;
        return Some(RemoteImage::Svg(std::sync::Arc::new(bytes.to_vec())));
    }
    None
}

/// Scale a straight-alpha image down so neither side is over [`REMOTE_IMAGE_MAX_SIDE`].
fn fit_remote_raster(image: ImageData) -> Option<ImageData> {
    let longest = image.width.max(image.height);
    if longest <= REMOTE_IMAGE_MAX_SIDE || image.premultiplied {
        return Some(image);
    }
    let scale = REMOTE_IMAGE_MAX_SIDE as f64 / longest as f64;
    let width = ((image.width as f64 * scale).round() as u32).max(1);
    let height = ((image.height as f64 * scale).round() as u32).max(1);
    let source =
        image::RgbaImage::from_raw(image.width, image.height, image.pixels.as_ref().clone())?;
    let scaled = image::imageops::thumbnail(&source, width, height);
    ImageData::from_rgba8(width, height, scaled.into_raw())
}

/// Whether a Markdown image address is one a view downloads (https only, as VS Code's
/// extension page allows).
pub fn is_remote_image_url(src: &str) -> bool {
    let lower = src.trim().to_ascii_lowercase();
    lower.starts_with("https://") && lower.len() > "https://".len()
}

/// The https image addresses in `markdown`, in order of appearance, without repeats.
pub fn remote_image_urls(markdown: &str) -> Vec<String> {
    fn push(src: &str, out: &mut Vec<String>) {
        let src = src.trim();
        if is_remote_image_url(src) && !out.iter().any(|u| u == src) {
            out.push(src.to_string());
        }
    }
    fn from_inlines(inlines: &[MdInline], out: &mut Vec<String>) {
        for inline in inlines {
            if let MdInline::Image { src, .. } = inline {
                push(src, out);
            }
        }
    }
    fn from_blocks(blocks: &[MdBlock], out: &mut Vec<String>) {
        for block in blocks {
            match block {
                MdBlock::Heading { inlines, .. } | MdBlock::Paragraph(inlines) => {
                    from_inlines(inlines, out)
                }
                MdBlock::Table { headers, rows, .. } => {
                    for cell in headers.iter().chain(rows.iter().flatten()) {
                        from_inlines(cell, out);
                    }
                }
                MdBlock::Blockquote(inner) => from_blocks(inner, out),
                MdBlock::List(items) => {
                    for item in items {
                        from_inlines(&item.inlines, out);
                    }
                }
                MdBlock::Image { src, .. } => push(src, out),
                MdBlock::CodeBlock { .. } | MdBlock::HorizontalRule => {}
            }
        }
    }
    let mut out = Vec::new();
    from_blocks(&parse_markdown(markdown), &mut out);
    out
}

// ---------------------------------------------------------------------------
// Render options, hit-testing results, and reusable surface state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MarkdownRenderOptions<'a> {
    pub scroll_top: f32,
    pub padding: f32,
    pub scale_factor: f32,
    pub base_dir: Option<&'a Path>,
    pub color_theme: Option<&'a ColorTheme>,
    pub monospace_font: Option<&'a FontMetrics>,
    pub hovered_point: Option<Point>,
    pub default_foreground: Option<Rgba>,
    pub draw_scrollbar: bool,
    pub clip_to_bounds: bool,
    /// Downloaded web images; an address missing here shows its alt text as a link.
    pub remote_images: Option<&'a RemoteImages>,
}

impl Default for MarkdownRenderOptions<'_> {
    fn default() -> Self {
        Self {
            scroll_top: 0.0,
            padding: 8.0,
            scale_factor: 1.0,
            base_dir: None,
            color_theme: None,
            monospace_font: None,
            hovered_point: None,
            default_foreground: None,
            draw_scrollbar: false,
            clip_to_bounds: true,
            remote_images: None,
        }
    }
}

/// Viewport-space hit rectangle for a clickable Markdown link (or wrapped segment of one).
#[derive(Debug, Clone, PartialEq)]
pub struct MarkdownLinkHit {
    pub rect: Rect,
    pub url: String,
    pub label: String,
}

/// Layout and interaction metadata produced by [`render_markdown`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkdownRenderResult {
    pub content_height: f32,
    pub max_scroll: f32,
    pub effective_scroll: f32,
    pub link_hits: Vec<MarkdownLinkHit>,
    pub hovered_link: Option<String>,
}

/// Reusable scroll and link-hit state for views embedding a rich Markdown surface.
#[derive(Debug, Clone, Default)]
pub struct MarkdownSurfaceState {
    pub scroll_top: f32,
    pub last_result: MarkdownRenderResult,
    pub last_bounds: Option<Rect>,
    pub hovered_point: Option<Point>,
}

impl MarkdownSurfaceState {
    pub fn scroll_by(&mut self, delta_y: f32) -> bool {
        if !delta_y.is_finite() {
            return false;
        }
        let max_scroll = self.last_result.max_scroll.max(0.0);
        if max_scroll <= 0.0 {
            self.scroll_top = 0.0;
            return false;
        }
        let prev = self.scroll_top;
        let next = (prev + delta_y).clamp(0.0, max_scroll);
        self.scroll_top = next;
        (next - prev).abs() > f32::EPSILON
    }

    pub fn link_at(&self, pos: Point) -> Option<&MarkdownLinkHit> {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return None;
        }
        self.last_result
            .link_hits
            .iter()
            .find(|hit| hit.rect.contains(pos))
    }

    pub fn cursor_shape_at(&self, pos: Point) -> CursorShape {
        if self.link_at(pos).is_some() {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    pub fn record_render(&mut self, bounds: Rect, result: MarkdownRenderResult) {
        self.scroll_top = result.effective_scroll;
        self.last_bounds = Some(bounds);
        self.last_result = result;
    }
}

// ---------------------------------------------------------------------------
// Parser (CommonMark + GFM tables / strikethrough / task lists / images)
// ---------------------------------------------------------------------------

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = compact.as_bytes()[0];
    matches!(first, b'-' | b'*' | b'_') && compact.bytes().all(|b| b == first)
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim_end();
    Some((hashes as u8, text))
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, Option<String>)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if first == '`' && info.contains('`') {
        return None;
    }
    let lang = info
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((first, count, lang))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_count: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_count && trimmed[count..].trim().is_empty()
}

fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    let mut in_code = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '`' {
            in_code = !in_code;
            cur.push(ch);
            continue;
        }
        if ch == '|' && !in_code {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_table_separator(line: &str) -> Option<Vec<TableAlign>> {
    if !line.contains('|') && !line.contains('-') {
        return None;
    }
    let cells = split_table_cells(line);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in &cells {
        let c = cell.trim();
        if c.len() < 2 {
            return None;
        }
        let left = c.starts_with(':');
        let right = c.ends_with(':');
        let middle = c.trim_start_matches(':').trim_end_matches(':');
        if middle.is_empty() || !middle.bytes().all(|b| b == b'-') {
            return None;
        }
        let align = match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            _ => TableAlign::Left,
        };
        aligns.push(align);
    }
    Some(aligns)
}

fn parse_list_line(raw_line: &str) -> Option<(usize, Option<usize>, Option<bool>, &str)> {
    let mut indent_cols = 0usize;
    let mut byte_idx = 0usize;
    for ch in raw_line.chars() {
        match ch {
            ' ' => {
                indent_cols += 1;
                byte_idx += 1;
            }
            '\t' => {
                indent_cols += 4;
                byte_idx += 1;
            }
            _ => break,
        }
    }
    let rest = &raw_line[byte_idx..];
    let depth = indent_cols / 2;

    // Unordered list: `- `, `* `, `+ `
    let (ordered_index, after_marker) = if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        (None, after)
    } else {
        // Ordered list: `1. ` or `1) `
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || digits > 6 {
            return None;
        }
        let num = rest[..digits].parse::<usize>().ok()?;
        let after_num = &rest[digits..];
        let after = after_num
            .strip_prefix(". ")
            .or_else(|| after_num.strip_prefix(") "))?;
        (Some(num), after)
    };

    let (checked, content) = if let Some(after_box) = after_marker
        .strip_prefix("[ ] ")
    {
        (Some(false), after_box)
    } else if let Some(after_box) = after_marker
        .strip_prefix("[x] ")
        .or_else(|| after_marker.strip_prefix("[X] "))
    {
        (Some(true), after_box)
    } else {
        (None, after_marker)
    };

    Some((depth, ordered_index, checked, content))
}

fn is_block_starter(lines: &[&str], idx: usize) -> bool {
    let raw = lines[idx];
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || parse_fence_open(trimmed).is_some()
        || parse_heading(trimmed).is_some()
        || is_horizontal_rule(trimmed)
        || trimmed.starts_with('>')
        || parse_list_line(raw).is_some()
    {
        return true;
    }
    if idx + 1 < lines.len() && trimmed.contains('|') && parse_table_separator(lines[idx + 1]).is_some()
    {
        return true;
    }
    false
}

/// Parse Markdown into structured blocks (headings, paragraphs, fenced code blocks, GFM tables,
/// blockquotes, nested ordered/unordered/task lists, horizontal rules, and images).
pub fn parse_markdown(markdown: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = markdown.lines().collect();
    parse_blocks_from_lines(&lines)
}

fn parse_blocks_from_lines(lines: &[&str]) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i].trim(), fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // 2. ATX Heading (#..######)
        if let Some((level, content)) = parse_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level,
                inlines: parse_inlines(content, InlineStyle::default()),
            });
            i += 1;
            continue;
        }

        // 3. Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::HorizontalRule);
            i += 1;
            continue;
        }

        // 4. Blockquote (`> ...`)
        if trimmed.starts_with('>') {
            let mut inner_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(after) = t.strip_prefix('>') {
                    let stripped = after.strip_prefix(' ').unwrap_or(after);
                    inner_lines.push(stripped);
                    i += 1;
                } else {
                    break;
                }
            }
            let inner_blocks = parse_blocks_from_lines(&inner_lines);
            blocks.push(MdBlock::Blockquote(inner_blocks));
            continue;
        }

        // 5. GFM Table
        if i + 1 < lines.len() && trimmed.contains('|') {
            if let Some(alignments) = parse_table_separator(lines[i + 1]) {
                let header_cells = split_table_cells(trimmed);
                let col_count = alignments.len().max(header_cells.len());
                let mut norm_aligns = alignments;
                norm_aligns.resize(col_count, TableAlign::Left);
                let mut headers: Vec<Vec<MdInline>> = header_cells
                    .into_iter()
                    .map(|c| parse_inlines(&c, InlineStyle { bold: true, ..Default::default() }))
                    .collect();
                while headers.len() < col_count {
                    headers.push(Vec::new());
                }
                i += 2;
                let mut rows = Vec::new();
                while i < lines.len() {
                    let row_trimmed = lines[i].trim();
                    if row_trimmed.is_empty() || !row_trimmed.contains('|') {
                        break;
                    }
                    let mut row_cells: Vec<Vec<MdInline>> = split_table_cells(row_trimmed)
                        .into_iter()
                        .take(col_count)
                        .map(|c| parse_inlines(&c, InlineStyle::default()))
                        .collect();
                    while row_cells.len() < col_count {
                        row_cells.push(Vec::new());
                    }
                    rows.push(row_cells);
                    i += 1;
                }
                blocks.push(MdBlock::Table {
                    headers,
                    alignments: norm_aligns,
                    rows,
                });
                continue;
            }
        }

        // 6. Ordered / unordered / task list (with nesting)
        if parse_list_line(raw).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some((depth, ordered_index, checked, content)) = parse_list_line(lines[i]) {
                    let mut text = content.trim().to_string();
                    i += 1;
                    // Join soft-wrapped continuation lines indented beneath the item
                    while i < lines.len() {
                        let next_raw = lines[i];
                        let next_trimmed = next_raw.trim();
                        if next_trimmed.is_empty() || is_block_starter(lines, i) {
                            break;
                        }
                        if next_raw.starts_with("  ") || next_raw.starts_with('\t') {
                            text.push(' ');
                            text.push_str(next_trimmed);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    items.push(MdListItem {
                        depth,
                        ordered_index,
                        checked,
                        inlines: parse_inlines(&text, InlineStyle::default()),
                    });
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::List(items));
            continue;
        }

        // 7. Paragraph (possibly collapsing to a standalone block image if the paragraph is a single image)
        let mut para_lines = vec![trimmed];
        i += 1;
        while i < lines.len() && !is_block_starter(lines, i) {
            para_lines.push(lines[i].trim());
            i += 1;
        }
        let combined = para_lines.join(" ");
        let inlines = parse_inlines(&combined, InlineStyle::default());
        if inlines.len() == 1 {
            if let MdInline::Image { alt, src } = &inlines[0] {
                blocks.push(MdBlock::Image {
                    alt: alt.clone(),
                    src: src.clone(),
                });
                continue;
            }
        }
        blocks.push(MdBlock::Paragraph(inlines));
    }

    blocks
}

/// Byte index of the `]` that closes a link label starting right after `[`, when it is directly
/// followed by `(`.
fn matching_link_label_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' if depth == 0 => {
                return text[idx + 1..].starts_with('(').then_some(idx);
            }
            ']' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The alt text of a label that is a single image `![alt](src)` (or `"image"` without alt).
fn linked_image_alt(label: &str) -> Option<&str> {
    let inner = label.trim().strip_prefix("![")?;
    let (alt, after) = inner.split_once("](")?;
    after.ends_with(')').then_some(if alt.trim().is_empty() { "image" } else { alt })
}

fn find_closing_delimiter(text: &str, delim: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(pos) = text[offset..].find(delim) {
        let abs = offset + pos;
        if abs > 0 && text.as_bytes()[abs - 1] == b'\\' {
            offset = abs + delim.len();
            continue;
        }
        return Some(abs);
    }
    None
}

fn parse_inlines(text: &str, style: InlineStyle) -> Vec<MdInline> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut plain_buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<MdInline>, style: InlineStyle| {
        if !buf.is_empty() {
            out.push(MdInline::Text {
                text: std::mem::take(buf),
                style,
            });
        }
    };

    while !rest.is_empty() {
        // Backslash escape for Markdown punctuation
        if rest.starts_with('\\') && rest.len() >= 2 {
            let next_ch = rest[1..].chars().next().unwrap();
            if matches!(
                next_ch,
                '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.' | '!' | '~' | '|'
            ) {
                plain_buf.push(next_ch);
                rest = &rest[1 + next_ch.len_utf8()..];
                continue;
            }
        }

        // Inline code: `code` (or ``code``)
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            let delim = &rest[..ticks];
            let after = &rest[ticks..];
            if let Some(end_idx) = after.find(delim) {
                flush_plain(&mut plain_buf, &mut out, style);
                let code = after[..end_idx].trim();
                out.push(MdInline::Code(code.to_string()));
                rest = &after[end_idx + ticks..];
                continue;
            }
        }

        // Inline image: ![alt](src)
        if let Some(after) = rest.strip_prefix("![") {
            if let Some(close_bracket) = after.find("](") {
                let alt = &after[..close_bracket];
                let after_paren = &after[close_bracket + 2..];
                if let Some(close_paren) = after_paren.find(')') {
                    let src = after_paren[..close_paren]
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    flush_plain(&mut plain_buf, &mut out, style);
                    out.push(MdInline::Image {
                        alt: alt.to_string(),
                        src: src.to_string(),
                    });
                    rest = &after_paren[close_paren + 1..];
                    continue;
                }
            }
        }

        // Link: [label](url). The label may hold brackets, such as an image badge
        // `[![alt](img)](url)`, so match the closing `]` by nesting depth.
        if let Some(after) = rest.strip_prefix('[') {
            if let Some(close_bracket) = matching_link_label_end(after) {
                let label = &after[..close_bracket];
                let after_paren = &after[close_bracket + 2..];
                if let Some(close_paren) = after_paren.find(')') {
                    let raw_target = after_paren[..close_paren].trim();
                    let url = raw_target
                        .split_whitespace()
                        .next()
                        .unwrap_or(raw_target)
                        .trim_matches(|c| c == '<' || c == '>');
                    flush_plain(&mut plain_buf, &mut out, style);
                    // A linked image shows its alt text as the link (remote images aren't loaded).
                    let label = linked_image_alt(label).unwrap_or(label);
                    let clean_label = strip_inline_markers(label);
                    out.push(MdInline::Link {
                        label: if clean_label.is_empty() {
                            url.to_string()
                        } else {
                            clean_label
                        },
                        url: url.to_string(),
                        style: InlineStyle {
                            underline: true,
                            ..style
                        },
                    });
                    rest = &after_paren[close_paren + 1..];
                    continue;
                }
            }
        }

        // Autolink: <https://...> or <http://...> or <command:...>
        if let Some(after) = rest.strip_prefix('<') {
            if let Some(close) = after.find('>') {
                let candidate = &after[..close];
                if (candidate.starts_with("https://")
                    || candidate.starts_with("http://")
                    || candidate.starts_with("command:")
                    || candidate.starts_with("mailto:"))
                    && !candidate.chars().any(char::is_whitespace)
                {
                    flush_plain(&mut plain_buf, &mut out, style);
                    out.push(MdInline::Link {
                        label: candidate.to_string(),
                        url: candidate.to_string(),
                        style: InlineStyle {
                            underline: true,
                            ..style
                        },
                    });
                    rest = &after[close + 1..];
                    continue;
                }
            }
        }

        // Bold + Italic: ***text***
        if let Some(after) = rest.strip_prefix("***") {
            if let Some(end_idx) = find_closing_delimiter(after, "***") {
                if end_idx > 0 {
                    flush_plain(&mut plain_buf, &mut out, style);
                    let next_style = InlineStyle {
                        bold: true,
                        italic: true,
                        ..style
                    };
                    out.extend(parse_inlines(&after[..end_idx], next_style));
                    rest = &after[end_idx + 3..];
                    continue;
                }
            }
        }

        // Bold: **text** or __text__
        if let Some((delim, after)) = rest
            .strip_prefix("**")
            .map(|a| ("**", a))
            .or_else(|| rest.strip_prefix("__").map(|a| ("__", a)))
        {
            if let Some(end_idx) = find_closing_delimiter(after, delim) {
                if end_idx > 0 {
                    flush_plain(&mut plain_buf, &mut out, style);
                    let next_style = InlineStyle { bold: true, ..style };
                    out.extend(parse_inlines(&after[..end_idx], next_style));
                    rest = &after[end_idx + 2..];
                    continue;
                }
            }
        }

        // Strikethrough: ~~text~~
        if let Some(after) = rest.strip_prefix("~~") {
            if let Some(end_idx) = find_closing_delimiter(after, "~~") {
                if end_idx > 0 {
                    flush_plain(&mut plain_buf, &mut out, style);
                    let next_style = InlineStyle {
                        strikethrough: true,
                        ..style
                    };
                    out.extend(parse_inlines(&after[..end_idx], next_style));
                    rest = &after[end_idx + 2..];
                    continue;
                }
            }
        }

        // Italic: *text* or _text_ (avoid splitting snake_case identifiers on `_`)
        if let Some(after) = rest.strip_prefix('*') {
            if !after.starts_with('*') && !after.starts_with(' ') {
                if let Some(end_idx) = find_closing_delimiter(after, "*") {
                    if end_idx > 0 && !after[..end_idx].ends_with(' ') {
                        flush_plain(&mut plain_buf, &mut out, style);
                        let next_style = InlineStyle {
                            italic: true,
                            ..style
                        };
                        out.extend(parse_inlines(&after[..end_idx], next_style));
                        rest = &after[end_idx + 1..];
                        continue;
                    }
                }
            }
        }
        if let Some(after) = rest.strip_prefix('_') {
            let prev_is_alnum = plain_buf
                .chars()
                .last()
                .is_some_and(char::is_alphanumeric);
            if !prev_is_alnum && !after.starts_with('_') && !after.starts_with(' ') {
                if let Some(end_idx) = find_closing_delimiter(after, "_") {
                    let after_close = &after[end_idx + 1..];
                    let next_is_alnum = after_close
                        .chars()
                        .next()
                        .is_some_and(char::is_alphanumeric);
                    if end_idx > 0 && !after[..end_idx].ends_with(' ') && !next_is_alnum {
                        flush_plain(&mut plain_buf, &mut out, style);
                        let next_style = InlineStyle {
                            italic: true,
                            ..style
                        };
                        out.extend(parse_inlines(&after[..end_idx], next_style));
                        rest = after_close;
                        continue;
                    }
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        plain_buf.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    flush_plain(&mut plain_buf, &mut out, style);
    out
}

fn strip_inline_markers(raw: &str) -> String {
    let mut out = String::new();
    for seg in parse_inlines(raw, InlineStyle::default()) {
        match seg {
            MdInline::Text { text, .. } | MdInline::Code(text) => out.push_str(&text),
            MdInline::Link { label, .. } => out.push_str(&label),
            MdInline::Image { alt, .. } => out.push_str(&alt),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Image resolution (data URIs + safe relative SVG/PNG paths)
// ---------------------------------------------------------------------------

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut pad = 0usize;

    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            buf[count] = 0;
            count += 1;
            pad += 1;
        } else {
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return Err(format!("Invalid base64 byte: 0x{b:02x}")),
            };
            buf[count] = val;
            count += 1;
        }
        if count == 4 {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            if pad < 2 {
                out.push((buf[1] << 4) | (buf[2] >> 2));
            }
            if pad < 1 {
                out.push((buf[2] << 6) | buf[3]);
            }
            count = 0;
            pad = 0;
        }
    }
    if count >= 2 {
        out.push((buf[0] << 2) | (buf[1] >> 4));
        if count == 3 {
            out.push((buf[1] << 4) | (buf[2] >> 2));
        }
    }
    Ok(out)
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                decode_hex_nibble(bytes[i + 1]),
                decode_hex_nibble(bytes[i + 2]),
            ) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn resolve_safe_relative_image_path(base_dir: &Path, src: &str) -> Option<PathBuf> {
    let clean = src.split('?').next().unwrap_or(src).split('#').next().unwrap_or(src);
    if clean.is_empty()
        || clean.contains("://")
        || clean.starts_with('/')
        || clean.starts_with('\\')
    {
        return None;
    }
    let rel = Path::new(clean);
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Some(base_dir.join(rel))
}

/// Where a click on an image that can't be drawn goes: a web address as it is, or the image
/// file under `base_dir`. `None` when it leads nowhere (a data URI, a missing file).
fn image_link_target(src: &str, base_dir: Option<&Path>) -> Option<String> {
    let trimmed = src.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(trimmed.to_string());
    }
    let path = resolve_safe_relative_image_path(base_dir?, trimmed)?;
    path.is_file().then(|| crate::path_to_file_uri(&path))
}

fn resolve_markdown_image(
    src: &str,
    max_w: f32,
    max_h: f32,
    scale_factor: f32,
    current_color: Rgba,
    base_dir: Option<&Path>,
    remote_images: Option<&RemoteImages>,
) -> Option<ImageData> {
    let trimmed = src.trim();
    if trimmed.is_empty() || !max_w.is_finite() || !max_h.is_finite() || max_w <= 1.0 || max_h <= 1.0 {
        return None;
    }

    // 1. Data URI (`data:image/svg+xml;base64,...`, `data:image/svg+xml;utf8,...`, `data:image/png;base64,...`)
    if let Some(after_scheme) = trimmed.strip_prefix("data:") {
        let (meta, payload) = after_scheme.split_once(',')?;
        let meta_lower = meta.to_ascii_lowercase();
        let is_base64 = meta_lower.contains(";base64");
        if meta_lower.starts_with("image/svg+xml") {
            let svg_bytes = if is_base64 {
                decode_base64(payload).ok()?
            } else {
                percent_decode(payload)
            };
            let target_w = max_w.clamp(16.0, 480.0);
            let target_h = max_h.clamp(16.0, 320.0);
            return rasterize_svg_cached(
                &svg_bytes,
                target_w,
                target_h,
                scale_factor,
                Some(current_color),
            )
            .ok();
        }
        if meta_lower.starts_with("image/png") && is_base64 {
            let png_bytes = decode_base64(payload).ok()?;
            return decode_png_bytes(&png_bytes).ok();
        }
        return None;
    }

    // 2. A web image the view has downloaded
    if is_remote_image_url(trimmed) {
        return match remote_images?.get(trimmed)? {
            RemoteImage::Raster(image) => Some(image.clone()),
            RemoteImage::Svg(bytes) => rasterize_svg_cached(
                bytes,
                max_w.clamp(16.0, 960.0),
                max_h.clamp(16.0, 640.0),
                scale_factor,
                Some(current_color),
            )
            .ok(),
        };
    }

    // 3. Safe relative path under `base_dir`
    let base = base_dir?;
    let path = resolve_safe_relative_image_path(base, trimmed)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("svg") => {
            let bytes = std::fs::read(&path).ok()?;
            let target_w = max_w.clamp(16.0, 480.0);
            let target_h = max_h.clamp(16.0, 320.0);
            rasterize_svg_cached(&bytes, target_w, target_h, scale_factor, Some(current_color))
                .ok()
        }
        Some("png") => load_png_cached(&path).ok(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Theme-colored syntax highlighter for fenced code blocks
// ---------------------------------------------------------------------------

struct CodeToken<'a> {
    text: &'a str,
    scope: &'static str,
}

fn is_control_keyword(word: &str, lang: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "return"
            | "yield"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "await"
            | "import"
            | "export"
            | "from"
            | "use"
            | "as"
            | "in"
            | "where"
            | "elif"
            | "except"
            | "raise"
            | "with"
            | "defer"
            | "select"
            | "go"
    ) || (lang == "sql"
        && matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT" | "FROM" | "WHERE" | "JOIN" | "ORDER" | "GROUP" | "BY" | "INSERT" | "UPDATE" | "DELETE"
        ))
}

fn is_storage_or_keyword(word: &str, lang: &str) -> Option<&'static str> {
    if matches!(
        word,
        "true" | "false" | "null" | "nil" | "None" | "Some" | "Ok" | "Err" | "True" | "False" | "undefined" | "NaN"
    ) {
        return Some("constant.language");
    }
    if is_control_keyword(word, lang) {
        return Some("keyword.control");
    }
    if matches!(
        word,
        "fn" | "let"
            | "mut"
            | "const"
            | "static"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "type"
            | "mod"
            | "pub"
            | "crate"
            | "super"
            | "self"
            | "Self"
            | "async"
            | "unsafe"
            | "extern"
            | "ref"
            | "move"
            | "dyn"
            | "function"
            | "var"
            | "class"
            | "interface"
            | "extends"
            | "implements"
            | "new"
            | "this"
            | "readonly"
            | "private"
            | "public"
            | "protected"
            | "def"
            | "lambda"
            | "pass"
            | "global"
            | "nonlocal"
            | "func"
            | "package"
            | "chan"
            | "map"
            | "int"
            | "void"
            | "auto"
            | "bool"
            | "char"
            | "float"
            | "double"
            | "template"
            | "typename"
            | "namespace"
            | "virtual"
            | "override"
            | "final"
    ) {
        return Some("storage.type");
    }
    if matches!(
        word,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "str"
            | "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Box"
            | "Arc"
            | "Rc"
            | "HashMap"
            | "number"
            | "string"
            | "boolean"
            | "any"
            | "unknown"
            | "never"
    ) {
        return Some("support.type");
    }
    None
}

fn tokenize_code_line<'a>(line: &'a str, lang: &str) -> Vec<CodeToken<'a>> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let hash_comments = matches!(
        lang,
        "python" | "py" | "sh" | "bash" | "zsh" | "shell" | "yaml" | "yml" | "toml" | "ruby" | "rb" | "dockerfile"
    );
    let dash_comments = matches!(lang, "sql" | "lua" | "haskell" | "hs");

    while i < len {
        let b = bytes[i];

        // Whitespace run
        if b.is_ascii_whitespace() {
            let start = i;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                scope: "source",
            });
            continue;
        }

        // Line comments: `//`, `#`, `--`
        if (b == b'/' && i + 1 < len && bytes[i + 1] == b'/')
            || (hash_comments && b == b'#')
            || (dash_comments && b == b'-' && i + 1 < len && bytes[i + 1] == b'-')
        {
            tokens.push(CodeToken {
                text: &line[i..],
                scope: "comment.line",
            });
            break;
        }

        // Inline block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                scope: "comment.block",
            });
            continue;
        }

        // String / char / template literals
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < len {
                let c = bytes[i];
                if escaped {
                    escaped = false;
                } else if c == b'\\' {
                    escaped = true;
                } else if c == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let scope = if lang == "json" && line[i..].trim_start().starts_with(':') {
                "support.type.property-name.json"
            } else {
                "string.quoted"
            };
            tokens.push(CodeToken {
                text: &line[start..i],
                scope,
            });
            continue;
        }

        // Numeric literal
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                scope: "constant.numeric",
            });
            continue;
        }

        // Identifiers, keywords, types, functions, macros
        if b.is_ascii_alphabetic() || b == b'_' || b == b'@' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let next_non_ws = bytes[i..].iter().find(|c| !c.is_ascii_whitespace()).copied();
            let scope = if word.starts_with('@') {
                "entity.name.decorator"
            } else if let Some(kw) = is_storage_or_keyword(word, lang) {
                kw
            } else if i < len && bytes[i] == b'!' {
                i += 1;
                "entity.name.function.macro"
            } else if next_non_ws == Some(b'(') {
                "entity.name.function"
            } else if word.chars().next().is_some_and(char::is_uppercase)
                && word.chars().any(char::is_lowercase)
            {
                "entity.name.type"
            } else if word.len() > 1 && word.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()) {
                "variable.other.constant"
            } else {
                "variable.other"
            };
            tokens.push(CodeToken {
                text: &line[start..i],
                scope,
            });
            continue;
        }

        // Operators and punctuation (UTF-8 safe advance)
        let ch = line[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        let scope = if matches!(
            ch,
            '+' | '-' | '*' | '/' | '%' | '=' | '!' | '<' | '>' | '&' | '|' | '^' | '~' | '?' | ':'
        ) {
            "keyword.operator"
        } else {
            "punctuation"
        };
        tokens.push(CodeToken {
            text: &line[i..next],
            scope,
        });
        i = next;
    }

    tokens
}

fn fallback_token_color(scope: &str, default_fg: Rgba, is_light: bool) -> Rgba {
    if scope.starts_with("comment") {
        return if is_light {
            Rgba::from_hex("#008000").unwrap()
        } else {
            Rgba::from_hex("#6A9955").unwrap()
        };
    }
    if scope.starts_with("string") {
        return if is_light {
            Rgba::from_hex("#A31515").unwrap()
        } else {
            Rgba::from_hex("#CE9178").unwrap()
        };
    }
    if scope.starts_with("keyword.control") {
        return if is_light {
            Rgba::from_hex("#AF00DB").unwrap()
        } else {
            Rgba::from_hex("#C586C0").unwrap()
        };
    }
    if scope.starts_with("storage") || scope.starts_with("keyword") {
        return if is_light {
            Rgba::from_hex("#0000FF").unwrap()
        } else {
            Rgba::from_hex("#569CD6").unwrap()
        };
    }
    if scope.starts_with("constant.numeric") {
        return if is_light {
            Rgba::from_hex("#098658").unwrap()
        } else {
            Rgba::from_hex("#B5CEA8").unwrap()
        };
    }
    if scope.starts_with("constant.language") || scope.starts_with("variable.other.constant") {
        return if is_light {
            Rgba::from_hex("#0070C1").unwrap()
        } else {
            Rgba::from_hex("#4FC1FF").unwrap()
        };
    }
    if scope.starts_with("entity.name.type") || scope.starts_with("support.type") {
        return if is_light {
            Rgba::from_hex("#267F99").unwrap()
        } else {
            Rgba::from_hex("#4EC9B0").unwrap()
        };
    }
    if scope.starts_with("entity.name.function") || scope.starts_with("support.function") {
        return if is_light {
            Rgba::from_hex("#795E26").unwrap()
        } else {
            Rgba::from_hex("#DCDCAA").unwrap()
        };
    }
    if scope.starts_with("variable") {
        return if is_light {
            Rgba::from_hex("#001080").unwrap()
        } else {
            Rgba::from_hex("#9CDCFE").unwrap()
        };
    }
    default_fg
}

fn resolve_code_token_style(
    matcher: &TextMateThemeMatcher,
    lang: &str,
    scope: &str,
    default_fg: Rgba,
    is_light: bool,
) -> (Rgba, Option<Rgba>, FontStyle) {
    let root_scope = if lang.is_empty() {
        "source".to_string()
    } else {
        format!("source.{lang}")
    };
    let res = matcher.match_scope_stack_without_defaults(&[root_scope.as_str(), scope]);
    let fg = res
        .foreground
        .as_deref()
        .and_then(Rgba::from_hex)
        .unwrap_or_else(|| fallback_token_color(scope, default_fg, is_light));
    let bg = res.background.as_deref().and_then(Rgba::from_hex);
    let fs = res.font_style.unwrap_or(FontStyle::NONE);
    (fg, bg, fs)
}

// ---------------------------------------------------------------------------
// Inline wrapping & layout engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum WrappedAtom {
    Text {
        text: String,
        width: f32,
        style: InlineStyle,
        is_code: bool,
        link_url: Option<String>,
        link_label: Option<String>,
    },
    InlineImage {
        image: ImageData,
        width: f32,
        height: f32,
    },
}

#[derive(Debug, Clone)]
struct WrappedLine {
    atoms: Vec<WrappedAtom>,
    width: f32,
    height: f32,
}

fn split_words_preserving_spaces(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_ws: Option<bool> = None;
    for (idx, ch) in text.char_indices() {
        let ws = ch.is_whitespace();
        match in_ws {
            Some(prev) if prev != ws => {
                parts.push(&text[start..idx]);
                start = idx;
                in_ws = Some(ws);
            }
            None => {
                in_ws = Some(ws);
            }
            _ => {}
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

#[allow(clippy::too_many_arguments)]
fn measure_text_piece(
    text: &str,
    font: &FontMetrics,
    mono_font: &FontMetrics,
    font_size: f32,
    style: InlineStyle,
    is_code: bool,
) -> f32 {
    if is_code {
        mono_font.measure_styled_text(
            text,
            &mono_font.font_family,
            font_size * 0.92,
            style.bold,
            style.italic,
        ) + 8.0
    } else {
        font.measure_styled_text(text, &font.font_family, font_size, style.bold, style.italic)
    }
}

#[allow(clippy::too_many_arguments)]
fn wrap_inlines(
    inlines: &[MdInline],
    max_width: f32,
    font: &FontMetrics,
    mono_font: &FontMetrics,
    font_size: f32,
    line_height: f32,
    scale_factor: f32,
    default_fg: Rgba,
    base_dir: Option<&Path>,
    remote_images: Option<&RemoteImages>,
) -> Vec<WrappedLine> {
    let limit = max_width.max(font_size.max(12.0));
    let mut lines: Vec<WrappedLine> = Vec::new();
    let mut cur_atoms: Vec<WrappedAtom> = Vec::new();
    let mut cur_w = 0.0_f32;
    let mut cur_h = line_height;

    let flush_line = |lines: &mut Vec<WrappedLine>,
                      cur_atoms: &mut Vec<WrappedAtom>,
                      cur_w: &mut f32,
                      cur_h: &mut f32| {
        if !cur_atoms.is_empty() {
            lines.push(WrappedLine {
                atoms: std::mem::take(cur_atoms),
                width: *cur_w,
                height: *cur_h,
            });
            *cur_w = 0.0;
            *cur_h = line_height;
        }
    };

    #[allow(clippy::too_many_arguments)]
    let push_text_token = |piece: &str,
                           style: InlineStyle,
                           is_code: bool,
                           link_url: Option<&str>,
                           link_label: Option<&str>,
                           lines: &mut Vec<WrappedLine>,
                           cur_atoms: &mut Vec<WrappedAtom>,
                           cur_w: &mut f32,
                           cur_h: &mut f32| {
        if piece.is_empty() {
            return;
        }
        // Skip leading whitespace at the beginning of a wrapped line
        if cur_atoms.is_empty() && !is_code && piece.chars().all(char::is_whitespace) {
            return;
        }
        let w = measure_text_piece(piece, font, mono_font, font_size, style, is_code);
        if *cur_w + w <= limit + 0.5 {
            cur_atoms.push(WrappedAtom::Text {
                text: piece.to_string(),
                width: w,
                style,
                is_code,
                link_url: link_url.map(str::to_string),
                link_label: link_label.map(str::to_string),
            });
            *cur_w += w;
            return;
        }
        // Wrap to next line if current line already has content
        if !cur_atoms.is_empty() {
            flush_line(lines, cur_atoms, cur_w, cur_h);
            if !is_code && piece.chars().all(char::is_whitespace) {
                return;
            }
        }
        // Fits on the fresh line?
        if w <= limit + 0.5 || is_code {
            cur_atoms.push(WrappedAtom::Text {
                text: piece.to_string(),
                width: w.min(limit),
                style,
                is_code,
                link_url: link_url.map(str::to_string),
                link_label: link_label.map(str::to_string),
            });
            *cur_w += w.min(limit);
            return;
        }
        // Hard character-level split for oversized single words / URLs
        let mut chunk = String::new();
        let mut chunk_w = 0.0_f32;
        for ch in piece.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            let cw = font.measure_styled_text(s, &font.font_family, font_size, style.bold, style.italic);
            if !chunk.is_empty() && chunk_w + cw > limit {
                cur_atoms.push(WrappedAtom::Text {
                    text: std::mem::take(&mut chunk),
                    width: chunk_w,
                    style,
                    is_code: false,
                    link_url: link_url.map(str::to_string),
                    link_label: link_label.map(str::to_string),
                });
                *cur_w += chunk_w;
                flush_line(lines, cur_atoms, cur_w, cur_h);
                chunk_w = 0.0;
            }
            chunk.push(ch);
            chunk_w += cw;
        }
        if !chunk.is_empty() {
            cur_atoms.push(WrappedAtom::Text {
                text: chunk,
                width: chunk_w,
                style,
                is_code: false,
                link_url: link_url.map(str::to_string),
                link_label: link_label.map(str::to_string),
            });
            *cur_w += chunk_w;
        }
    };

    for inline in inlines {
        match inline {
            MdInline::Text { text, style } => {
                for piece in split_words_preserving_spaces(text) {
                    push_text_token(
                        piece,
                        *style,
                        false,
                        None,
                        None,
                        &mut lines,
                        &mut cur_atoms,
                        &mut cur_w,
                        &mut cur_h,
                    );
                }
            }
            MdInline::Code(code) => {
                push_text_token(
                    code,
                    InlineStyle::default(),
                    true,
                    None,
                    None,
                    &mut lines,
                    &mut cur_atoms,
                    &mut cur_w,
                    &mut cur_h,
                );
            }
            MdInline::Link { label, url, style } => {
                for piece in split_words_preserving_spaces(label) {
                    push_text_token(
                        piece,
                        *style,
                        false,
                        Some(url.as_str()),
                        Some(label.as_str()),
                        &mut lines,
                        &mut cur_atoms,
                        &mut cur_w,
                        &mut cur_h,
                    );
                }
            }
            MdInline::Image { alt, src } => {
                let target_h = (line_height * 1.1).clamp(14.0, 28.0);
                if let Some(image) = resolve_markdown_image(
                    src,
                    limit.min(target_h * 4.0),
                    target_h,
                    scale_factor,
                    default_fg,
                    base_dir,
                    remote_images,
                ) {
                    let aspect = image.width.max(1) as f32 / image.height.max(1) as f32;
                    let draw_h = target_h;
                    let draw_w = (draw_h * aspect).clamp(12.0, limit);
                    if !cur_atoms.is_empty() && cur_w + draw_w > limit {
                        flush_line(&mut lines, &mut cur_atoms, &mut cur_w, &mut cur_h);
                    }
                    cur_atoms.push(WrappedAtom::InlineImage {
                        image,
                        width: draw_w,
                        height: draw_h,
                    });
                    cur_w += draw_w + 3.0;
                    cur_h = cur_h.max(draw_h);
                } else {
                    // An image that can't be drawn (a web address, or a format not decoded
                    // here) shows its alt text as a link that opens it.
                    let link = image_link_target(src, base_dir);
                    let fallback = match (&link, alt.is_empty()) {
                        (Some(_), true) => "image".to_string(),
                        (Some(_), false) => alt.clone(),
                        (None, true) => "[image]".to_string(),
                        (None, false) => format!("[{alt}]"),
                    };
                    push_text_token(
                        &fallback,
                        InlineStyle {
                            italic: link.is_none(),
                            ..Default::default()
                        },
                        false,
                        link.as_deref(),
                        None,
                        &mut lines,
                        &mut cur_atoms,
                        &mut cur_w,
                        &mut cur_h,
                    );
                }
            }
        }
    }

    flush_line(&mut lines, &mut cur_atoms, &mut cur_w, &mut cur_h);
    if lines.is_empty() {
        lines.push(WrappedLine {
            atoms: Vec::new(),
            width: 0.0,
            height: line_height,
        });
    }
    lines
}

// ---------------------------------------------------------------------------
// Core recursive block layout + Scene emission
// ---------------------------------------------------------------------------

struct RenderCtx<'a> {
    bounds: Rect,
    theme: &'a WorkbenchThemeStyles,
    font: &'a FontMetrics,
    mono_font: FontMetrics,
    matcher: TextMateThemeMatcher,
    is_light: bool,
    default_fg: Rgba,
    scale_factor: f32,
    base_dir: Option<&'a Path>,
    remote_images: Option<&'a RemoteImages>,
    hovered_point: Option<Point>,
    emit_scene: bool,
    link_hits: Vec<MarkdownLinkHit>,
    hovered_link: Option<String>,
}

impl<'a> RenderCtx<'a> {
    fn new(
        bounds: Rect,
        theme: &'a WorkbenchThemeStyles,
        font: &'a FontMetrics,
        options: &MarkdownRenderOptions<'a>,
        emit_scene: bool,
    ) -> Self {
        let is_light = (theme.editor_background.r * 0.299
            + theme.editor_background.g * 0.587
            + theme.editor_background.b * 0.114)
            > 0.5;
        let fallback_theme = if is_light {
            ThemeService::default_light_theme()
        } else {
            ThemeService::default_dark_theme()
        };
        let matcher = options
            .color_theme
            .map(ColorTheme::build_textmate_matcher)
            .unwrap_or_else(|| fallback_theme.build_textmate_matcher());
        let mono_font = options
            .monospace_font
            .cloned()
            .unwrap_or_else(|| {
                let mut m = FontMetrics::default_monospace();
                m.font_size = font.font_size;
                m.line_height = font.line_height;
                m.char_width = (font.font_size * 0.6).max(6.0);
                m
            });
        let scale_factor = if options.scale_factor.is_finite() && options.scale_factor > 0.0 {
            options.scale_factor
        } else {
            1.0
        };
        let default_fg = options.default_foreground.unwrap_or(theme.editor_foreground);
        Self {
            bounds,
            theme,
            font,
            mono_font,
            matcher,
            is_light,
            default_fg,
            scale_factor,
            base_dir: options.base_dir,
            remote_images: options.remote_images,
            hovered_point: options.hovered_point,
            emit_scene,
            link_hits: Vec::new(),
            hovered_link: None,
        }
    }

    fn visible(&self, y: f32, h: f32) -> bool {
        self.emit_scene && y + h >= self.bounds.min_y() && y <= self.bounds.max_y()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_wrapped_lines(
        &mut self,
        lines: &[WrappedLine],
        x: f32,
        mut y: f32,
        max_w: f32,
        align: TableAlign,
        font_size: f32,
        base_fg: Rgba,
        scene: &mut Scene,
    ) -> f32 {
        for line in lines {
            let line_h = line.height.max(self.font.line_height * 0.9);
            if self.visible(y, line_h) {
                let offset_x = match align {
                    TableAlign::Left => 0.0,
                    TableAlign::Center => ((max_w - line.width) * 0.5).max(0.0),
                    TableAlign::Right => (max_w - line.width).max(0.0),
                };
                let mut cur_x = x + offset_x;
                for atom in &line.atoms {
                    match atom {
                        WrappedAtom::Text {
                            text,
                            width,
                            style,
                            is_code,
                            link_url,
                            link_label,
                        } => {
                            let atom_rect = Rect::from_xywh(cur_x, y, *width, line_h);
                            if *is_code {
                                let pill_y = y + ((line_h - font_size * 1.2) * 0.5).max(0.0);
                                let pill_h = (font_size * 1.2).min(line_h);
                                let pill_rect = Rect::from_xywh(cur_x, pill_y, *width, pill_h);
                                scene.push_finite_quad(
                                    Quad::new(pill_rect)
                                        .with_background(self.theme.interactive.text_preformat_bg)
                                        .with_corner_radius(3.0),
                                );
                                let code_size = font_size * 0.92;
                                let text_rect = Rect::from_xywh(
                                    cur_x + 4.0,
                                    y,
                                    (*width - 8.0).max(1.0),
                                    line_h,
                                );
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        text.clone(),
                                        Point::new(cur_x + 4.0, y),
                                        text_rect,
                                        self.theme.interactive.text_preformat_fg,
                                        code_size,
                                    )
                                    .with_font_metrics(&self.mono_font)
                                    .with_style(style.bold, style.italic, style.underline)
                                    .with_strikethrough(style.strikethrough),
                                );
                            } else {
                                let mut fg = base_fg;
                                let mut underline = style.underline;
                                if let Some(url) = link_url {
                                    let is_hovered = self
                                        .hovered_point
                                        .is_some_and(|p| atom_rect.contains(p));
                                    fg = if is_hovered {
                                        self.hovered_link = Some(url.clone());
                                        self.theme.interactive.text_link_active_fg
                                    } else {
                                        self.theme.chrome.link_fg
                                    };
                                    underline = true;
                                    // Record clickable hit rect clipped to viewport bounds
                                    let clipped = atom_rect.clamp_to_bounds(self.bounds);
                                    if clipped.is_finite_positive() {
                                        self.link_hits.push(MarkdownLinkHit {
                                            rect: clipped,
                                            url: url.clone(),
                                            label: link_label
                                                .clone()
                                                .unwrap_or_else(|| text.clone()),
                                        });
                                    }
                                }
                                if text.contains("$(") && !style.strikethrough {
                                    let _ = push_label_glyph_runs(
                                        scene,
                                        text,
                                        Point::new(cur_x, y),
                                        atom_rect,
                                        self.font,
                                        font_size,
                                        fg,
                                        style.bold,
                                        style.italic,
                                        underline,
                                    );
                                } else {
                                    scene.push_finite_text(
                                        GlyphRun::new(
                                            text.clone(),
                                            Point::new(cur_x, y),
                                            atom_rect,
                                            fg,
                                            font_size,
                                        )
                                        .with_font_metrics(self.font)
                                        .with_line_height(line_h)
                                        .with_style(style.bold, style.italic, underline)
                                        .with_strikethrough(style.strikethrough),
                                    );
                                }
                            }
                            cur_x += *width;
                        }
                        WrappedAtom::InlineImage {
                            image,
                            width,
                            height,
                        } => {
                            let iy = y + ((line_h - *height) * 0.5).max(0.0);
                            scene.push_finite_image(ImageQuad::new(
                                Rect::from_xywh(cur_x, iy, *width, *height),
                                image.clone(),
                            ));
                            cur_x += *width + 3.0;
                        }
                    }
                }
            }
            y += line_h;
        }
        y
    }

    fn render_blocks(
        &mut self,
        blocks: &[MdBlock],
        x: f32,
        mut y: f32,
        width: f32,
        scene: &mut Scene,
    ) -> f32 {
        let base_fs = self.font.font_size;
        let base_lh = self.font.line_height.max(base_fs * 1.25);

        for (idx, block) in blocks.iter().enumerate() {
            match block {
                MdBlock::Heading { level, inlines } => {
                    let scale = match level {
                        1 => 1.65,
                        2 => 1.38,
                        3 => 1.2,
                        4 => 1.08,
                        5 => 1.0,
                        _ => 0.92,
                    };
                    let fs = base_fs * scale;
                    let lh = (base_lh * scale).max(fs * 1.25);
                    if idx > 0 {
                        y += (base_lh * 0.35).round();
                    }
                    let styled: Vec<MdInline> = inlines
                        .iter()
                        .cloned()
                        .map(|inl| match inl {
                            MdInline::Text { text, mut style } => {
                                style.bold = true;
                                MdInline::Text { text, style }
                            }
                            MdInline::Link {
                                label,
                                url,
                                mut style,
                            } => {
                                style.bold = true;
                                MdInline::Link { label, url, style }
                            }
                            other => other,
                        })
                        .collect();
                    let wrapped = wrap_inlines(
                        &styled,
                        width,
                        self.font,
                        &self.mono_font,
                        fs,
                        lh,
                        self.scale_factor,
                        self.default_fg,
                        self.base_dir,
                        self.remote_images,
                    );
                    let heading_fg = if *level <= 2 {
                        self.theme.chrome.settings_header_fg
                    } else {
                        self.default_fg
                    };
                    y = self.render_wrapped_lines(
                        &wrapped,
                        x,
                        y,
                        width,
                        TableAlign::Left,
                        fs,
                        heading_fg,
                        scene,
                    );
                    if *level <= 2 {
                        y += 3.0;
                        if self.visible(y, 1.0) {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(x, y, width, 1.0))
                                    .with_background(self.theme.interactive.text_separator_fg),
                            );
                        }
                        y += 5.0;
                    } else {
                        y += 4.0;
                    }
                }
                MdBlock::Paragraph(inlines) => {
                    let wrapped = wrap_inlines(
                        inlines,
                        width,
                        self.font,
                        &self.mono_font,
                        base_fs,
                        base_lh,
                        self.scale_factor,
                        self.default_fg,
                        self.base_dir,
                        self.remote_images,
                    );
                    y = self.render_wrapped_lines(
                        &wrapped,
                        x,
                        y,
                        width,
                        TableAlign::Left,
                        base_fs,
                        self.default_fg,
                        scene,
                    );
                    y += 6.0;
                }
                MdBlock::HorizontalRule => {
                    y += 4.0;
                    if self.visible(y, 1.0) {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(x, y, width, 1.0))
                                .with_background(self.theme.interactive.text_separator_fg),
                        );
                    }
                    y += 8.0;
                }
                MdBlock::CodeBlock { lang, code } => {
                    let code_fs = base_fs * 0.92;
                    let code_lh = (base_lh * 0.96).max(code_fs * 1.25);
                    let code_lines: Vec<&str> = if code.is_empty() {
                        vec![""]
                    } else {
                        code.lines().collect()
                    };
                    let has_lang_badge = lang.as_deref().is_some_and(|l| !l.trim().is_empty());
                    let top_pad = if has_lang_badge { 20.0 } else { 8.0 };
                    let block_h = top_pad + code_lines.len() as f32 * code_lh + 8.0;

                    if self.visible(y, block_h) {
                        let block_rect = Rect::from_xywh(x, y, width, block_h);
                        scene.push_finite_quad(
                            Quad::new(block_rect)
                                .with_background(self.theme.interactive.text_code_block_bg)
                                .with_border_edges(self.theme.panel_border, Edges::all(1.0))
                                .with_corner_radius(4.0),
                        );
                        if let Some(lang_str) = lang.as_deref().filter(|l| !l.trim().is_empty()) {
                            let badge_fs = base_fs * 0.78;
                            let badge_w = self.font.text_width_sized(lang_str, badge_fs);
                            let badge_x = (x + width - badge_w - 8.0).max(x + 8.0);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    lang_str.to_string(),
                                    Point::new(badge_x, y + 3.0),
                                    Rect::from_xywh(badge_x, y + 3.0, badge_w + 4.0, 14.0),
                                    self.theme.chrome.description_fg,
                                    badge_fs,
                                )
                                .with_font_metrics(self.font),
                            );
                        }

                        let lang_norm = lang
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase();
                        let inner_x = x + 10.0;
                        let inner_right = x + width - 10.0;
                        let mut line_y = y + top_pad;

                        for raw_line in &code_lines {
                            if self.visible(line_y, code_lh) {
                                let mut cur_x = inner_x;
                                for tok in tokenize_code_line(raw_line, &lang_norm) {
                                    if cur_x >= inner_right {
                                        break;
                                    }
                                    let (fg, bg, fs) = resolve_code_token_style(
                                        &self.matcher,
                                        &lang_norm,
                                        tok.scope,
                                        self.default_fg,
                                        self.is_light,
                                    );
                                    let w = self.mono_font.measure_styled_text(
                                        tok.text,
                                        &self.mono_font.font_family,
                                        code_fs,
                                        fs.bold,
                                        fs.italic,
                                    );
                                    let avail = (inner_right - cur_x).max(0.0);
                                    if avail <= 0.0 {
                                        break;
                                    }
                                    let draw_w = w.min(avail);
                                    if let Some(bg_col) = bg {
                                        scene.push_finite_quad(
                                            Quad::new(Rect::from_xywh(cur_x, line_y, draw_w, code_lh))
                                                .with_background(bg_col),
                                        );
                                    }
                                    if !tok.text.trim().is_empty() {
                                        scene.push_finite_text(
                                            GlyphRun::new(
                                                tok.text.to_string(),
                                                Point::new(cur_x, line_y),
                                                Rect::from_xywh(cur_x, line_y, avail, code_lh),
                                                fg,
                                                code_fs,
                                            )
                                            .with_font_metrics(&self.mono_font)
                                            .with_line_height(code_lh)
                                            .with_style(fs.bold, fs.italic, fs.underline)
                                            .with_strikethrough(fs.strikethrough),
                                        );
                                    }
                                    cur_x += w;
                                }
                            }
                            line_y += code_lh;
                        }
                    }

                    y += block_h + 8.0;
                }
                MdBlock::Blockquote(inner_blocks) => {
                    let quote_pad_l = 12.0;
                    let quote_pad_v = 6.0;
                    let inner_w = (width - quote_pad_l - 8.0).max(20.0);

                    // Measure inner height first so we can paint background & left accent bar behind content
                    let saved_emit = self.emit_scene;
                    self.emit_scene = false;
                    let mut dummy = Scene::new();
                    let measured_end = self.render_blocks(
                        inner_blocks,
                        x + quote_pad_l,
                        y + quote_pad_v,
                        inner_w,
                        &mut dummy,
                    );
                    self.emit_scene = saved_emit;
                    let quote_h = ((measured_end - y) + quote_pad_v - 4.0).max(base_lh + 8.0);

                    if self.visible(y, quote_h) {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(x, y, width, quote_h))
                                .with_background(self.theme.interactive.text_blockquote_bg)
                                .with_corner_radius(2.0),
                        );
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(x, y, 3.0, quote_h))
                                .with_background(self.theme.interactive.text_blockquote_border),
                        );
                    }
                    let prev_fg = self.default_fg;
                    let _ = self.render_blocks(
                        inner_blocks,
                        x + quote_pad_l,
                        y + quote_pad_v,
                        inner_w,
                        scene,
                    );
                    self.default_fg = prev_fg;
                    y += quote_h + 8.0;
                }
                MdBlock::List(items) => {
                    for item in items {
                        let indent = (item.depth as f32 * 16.0).min((width * 0.4).max(0.0));
                        let marker_x = x + indent;
                        let marker_text = match (item.checked, item.ordered_index) {
                            (Some(true), _) => "☑".to_string(),
                            (Some(false), _) => "☐".to_string(),
                            (None, Some(n)) => format!("{n}."),
                            (None, None) => match item.depth % 3 {
                                0 => "•".to_string(),
                                1 => "◦".to_string(),
                                _ => "▪".to_string(),
                            },
                        };
                        let marker_w = (self.font.text_width_sized(&marker_text, base_fs) + 6.0).max(16.0);
                        let content_x = marker_x + marker_w;
                        let content_w = (x + width - content_x).max(20.0);

                        let wrapped = wrap_inlines(
                            &item.inlines,
                            content_w,
                            self.font,
                            &self.mono_font,
                            base_fs,
                            base_lh,
                            self.scale_factor,
                            self.default_fg,
                            self.base_dir,
                            self.remote_images,
                        );
                        let first_h = wrapped.first().map_or(base_lh, |l| l.height);
                        if self.visible(y, first_h) {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    marker_text,
                                    Point::new(marker_x, y),
                                    Rect::from_xywh(marker_x, y, marker_w, first_h),
                                    self.theme.chrome.description_fg,
                                    base_fs,
                                )
                                .with_font_metrics(self.font),
                            );
                        }
                        y = self.render_wrapped_lines(
                            &wrapped,
                            content_x,
                            y,
                            content_w,
                            TableAlign::Left,
                            base_fs,
                            self.default_fg,
                            scene,
                        );
                        y += 3.0;
                    }
                    y += 4.0;
                }
                MdBlock::Table {
                    headers,
                    alignments,
                    rows,
                } => {
                    let col_count = headers.len().max(1);
                    let col_w = (width / col_count as f32).max(24.0);
                    let cell_pad_x = 6.0;
                    let cell_pad_y = 4.0;
                    let cell_inner_w = (col_w - cell_pad_x * 2.0).max(12.0);
                    let table_start_y = y;

                    // Pre-wrap header cells
                    let wrapped_headers: Vec<Vec<WrappedLine>> = headers
                        .iter()
                        .map(|cell| {
                            wrap_inlines(
                                cell,
                                cell_inner_w,
                                self.font,
                                &self.mono_font,
                                base_fs,
                                base_lh,
                                self.scale_factor,
                                self.default_fg,
                                self.base_dir,
                                self.remote_images,
                            )
                        })
                        .collect();
                    let header_h = wrapped_headers
                        .iter()
                        .map(|ls| ls.iter().map(|l| l.height).sum::<f32>())
                        .fold(base_lh, f32::max)
                        + cell_pad_y * 2.0;

                    if self.visible(y, header_h) {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(x, y, width, header_h))
                                .with_background(self.theme.interactive.text_blockquote_bg)
                                .with_border_edges(
                                    self.theme.panel_border,
                                    Edges::new(1.0, 1.0, 1.0, 1.0),
                                ),
                        );
                    }
                    for (c_idx, cell_lines) in wrapped_headers.iter().enumerate() {
                        let cx = x + c_idx as f32 * col_w;
                        let align = alignments
                            .get(c_idx)
                            .copied()
                            .unwrap_or(TableAlign::Left);
                        if c_idx > 0 && self.visible(y, header_h) {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(cx, y, 1.0, header_h))
                                    .with_background(self.theme.panel_border),
                            );
                        }
                        self.render_wrapped_lines(
                            cell_lines,
                            cx + cell_pad_x,
                            y + cell_pad_y,
                            cell_inner_w,
                            align,
                            base_fs,
                            self.default_fg,
                            scene,
                        );
                    }
                    y += header_h;

                    // Data rows with alternating subtle shading
                    let alt_row_bg = if self.is_light {
                        Rgba::new(0.0, 0.0, 0.0, 0.03)
                    } else {
                        Rgba::new(1.0, 1.0, 1.0, 0.03)
                    };
                    for (r_idx, row) in rows.iter().enumerate() {
                        let wrapped_row: Vec<Vec<WrappedLine>> = row
                            .iter()
                            .map(|cell| {
                                wrap_inlines(
                                    cell,
                                    cell_inner_w,
                                    self.font,
                                    &self.mono_font,
                                    base_fs,
                                    base_lh,
                                    self.scale_factor,
                                    self.default_fg,
                                    self.base_dir,
                                    self.remote_images,
                                )
                            })
                            .collect();
                        let row_h = wrapped_row
                            .iter()
                            .map(|ls| ls.iter().map(|l| l.height).sum::<f32>())
                            .fold(base_lh, f32::max)
                            + cell_pad_y * 2.0;

                        if self.visible(y, row_h) {
                            let mut q = Quad::new(Rect::from_xywh(x, y, width, row_h))
                                .with_border_edges(
                                    self.theme.panel_border,
                                    Edges::new(0.0, 1.0, 1.0, 1.0),
                                );
                            if r_idx % 2 == 1 {
                                q = q.with_background(alt_row_bg);
                            }
                            scene.push_finite_quad(q);
                        }

                        for (c_idx, cell_lines) in wrapped_row.iter().enumerate() {
                            let cx = x + c_idx as f32 * col_w;
                            let align = alignments
                                .get(c_idx)
                                .copied()
                                .unwrap_or(TableAlign::Left);
                            if c_idx > 0 && self.visible(y, row_h) {
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(cx, y, 1.0, row_h))
                                        .with_background(self.theme.panel_border),
                                );
                            }
                            self.render_wrapped_lines(
                                cell_lines,
                                cx + cell_pad_x,
                                y + cell_pad_y,
                                cell_inner_w,
                                align,
                                base_fs,
                                self.default_fg,
                                scene,
                            );
                        }
                        y += row_h;
                    }

                    let _ = table_start_y;
                    y += 8.0;
                }
                MdBlock::Image { alt, src } => {
                    let max_img_h = 220.0_f32;
                    if let Some(image) = resolve_markdown_image(
                        src,
                        width,
                        max_img_h,
                        self.scale_factor,
                        self.default_fg,
                        self.base_dir,
                        self.remote_images,
                    ) {
                        let scale_div = self.scale_factor.max(1.0);
                        let natural_w = (image.width as f32 / scale_div).max(16.0);
                        let natural_h = (image.height as f32 / scale_div).max(16.0);
                        let fit = (width / natural_w).min(max_img_h / natural_h).min(1.0);
                        let draw_w = (natural_w * fit).max(16.0);
                        let draw_h = (natural_h * fit).max(16.0);
                        if self.visible(y, draw_h) {
                            scene.push_finite_image(ImageQuad::new(
                                Rect::from_xywh(x, y, draw_w, draw_h),
                                image,
                            ));
                        }
                        y += draw_h + 8.0;
                    } else if let Some(url) = image_link_target(src, self.base_dir) {
                        // An image that can't be drawn here: its alt text links to it.
                        let label = if alt.is_empty() {
                            src.trim().to_string()
                        } else {
                            alt.clone()
                        };
                        if self.visible(y, base_lh) {
                            let w = self.font.text_width_sized(&label, base_fs).min(width);
                            let rect = Rect::from_xywh(x, y, w, base_lh);
                            let hovered = self.hovered_point.is_some_and(|p| rect.contains(p));
                            let fg = if hovered {
                                self.hovered_link = Some(url.clone());
                                self.theme.interactive.text_link_active_fg
                            } else {
                                self.theme.chrome.link_fg
                            };
                            let clipped = rect.clamp_to_bounds(self.bounds);
                            if clipped.is_finite_positive() {
                                self.link_hits.push(MarkdownLinkHit {
                                    rect: clipped,
                                    url,
                                    label: label.clone(),
                                });
                            }
                            scene.push_finite_text(
                                GlyphRun::new(label, Point::new(x, y), rect, fg, base_fs)
                                    .with_font_metrics(self.font)
                                    .with_style(false, false, true),
                            );
                        }
                        y += base_lh + 6.0;
                    } else {
                        let label = if alt.is_empty() {
                            format!("[image: {src}]")
                        } else {
                            format!("[{alt}]")
                        };
                        if self.visible(y, base_lh) {
                            let w = self.font.text_width_sized(&label, base_fs).min(width);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    label,
                                    Point::new(x, y),
                                    Rect::from_xywh(x, y, w, base_lh),
                                    self.theme.chrome.description_fg,
                                    base_fs,
                                )
                                .with_font_metrics(self.font)
                                .with_style(false, true, false),
                            );
                        }
                        y += base_lh + 6.0;
                    }
                }
            }
        }
        y
    }
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Measure total rendered content height of `markdown` wrapped inside `max_width`.
pub fn measure_markdown(
    markdown: &str,
    max_width: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    options: &MarkdownRenderOptions<'_>,
) -> f32 {
    if !max_width.is_finite() || max_width <= 0.0 || !font.is_finite() {
        return 0.0;
    }
    let blocks = parse_markdown(markdown);
    if blocks.is_empty() {
        return 0.0;
    }
    let pad = if options.padding.is_finite() && options.padding >= 0.0 {
        options.padding
    } else {
        0.0
    };
    let inner_w = (max_width - pad * 2.0).max(20.0);
    let bounds = Rect::from_xywh(0.0, 0.0, max_width, 100_000.0);
    let mut ctx = RenderCtx::new(bounds, theme, font, options, false);
    let mut dummy = Scene::new();
    let end_y = ctx.render_blocks(&blocks, pad, pad, inner_w, &mut dummy);
    (end_y + pad).max(0.0)
}

/// Render `markdown` into `scene` within `bounds`, supporting word wrapping, vertical scroll,
/// theme-highlighted code blocks, GFM tables, blockquotes, lists, strikethrough, inline code
/// pills, clickable link hit rects, and inline/block SVG & PNG images.
pub fn render_markdown(
    markdown: &str,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    options: &MarkdownRenderOptions<'_>,
    scene: &mut Scene,
) -> MarkdownRenderResult {
    if !bounds.is_finite_positive() || !font.is_finite() {
        return MarkdownRenderResult::default();
    }
    let blocks = parse_markdown(markdown);
    if blocks.is_empty() {
        return MarkdownRenderResult::default();
    }
    let pad = if options.padding.is_finite() && options.padding >= 0.0 {
        options.padding
    } else {
        0.0
    };
    let scrollbar_gutter = if options.draw_scrollbar { 8.0 } else { 0.0 };
    let inner_w = (bounds.width() - pad * 2.0 - scrollbar_gutter).max(20.0);

    // Pass 1: measure total content height to clamp scroll_top accurately
    let mut measure_ctx = RenderCtx::new(bounds, theme, font, options, false);
    let mut dummy = Scene::new();
    let measured_end = measure_ctx.render_blocks(&blocks, bounds.min_x() + pad, pad, inner_w, &mut dummy);
    let content_height = (measured_end + pad).max(0.0);
    let max_scroll = (content_height - bounds.height()).max(0.0);
    let effective_scroll = if options.scroll_top.is_finite() {
        options.scroll_top.clamp(0.0, max_scroll)
    } else {
        0.0
    };

    // Pass 2: emit visible nodes into `scene` clipped to `bounds`
    if options.clip_to_bounds {
        scene.push_clip(bounds);
    }
    let mut ctx = RenderCtx::new(bounds, theme, font, options, true);
    let start_y = bounds.min_y() + pad - effective_scroll;
    let _ = ctx.render_blocks(&blocks, bounds.min_x() + pad, start_y, inner_w, scene);

    let slider_opacity = if options.draw_scrollbar {
        super::scrollbar_fade::scrollbar_opacity(
            bounds,
            max_scroll > 0.0,
            (effective_scroll, 0.0),
            std::time::Instant::now(),
        )
    } else {
        0.0
    };
    if slider_opacity > 0.0 && max_scroll > 0.0 && bounds.height() > 24.0 {
        let slider = theme.widgets.scrollbar_slider;
        let thumb_h = ((bounds.height() / content_height.max(1.0)) * bounds.height())
            .clamp(24.0, bounds.height());
        let thumb_y =
            bounds.min_y() + (effective_scroll / max_scroll) * (bounds.height() - thumb_h);
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(bounds.max_x() - 6.0, thumb_y, 4.0, thumb_h))
                .with_background(slider.with_alpha(slider.a * slider_opacity))
                .with_corner_radius(2.0),
        );
    }

    if options.clip_to_bounds {
        scene.pop_clip();
    }

    MarkdownRenderResult {
        content_height,
        max_scroll,
        effective_scroll,
        link_hits: ctx.link_hits,
        hovered_link: ctx.hovered_link,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_test_png_2x2(rgba: [u8; 4]) -> Vec<u8> {
        let mut pixels = Vec::with_capacity(16);
        for _ in 0..4 {
            pixels.extend_from_slice(&rgba);
        }
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&pixels).unwrap();
        }
        buf
    }

    #[test]
    fn linked_image_badge_reads_as_one_link() {
        let inlines = parse_inlines(
            "[![Dracula PRO](https://draculatheme.com/pro.png)](https://draculatheme.com/pro) and [b](c)",
            InlineStyle::default(),
        );
        let links: Vec<(&str, &str)> = inlines
            .iter()
            .filter_map(|i| match i {
                MdInline::Link { label, url, .. } => Some((label.as_str(), url.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            links,
            vec![("Dracula PRO", "https://draculatheme.com/pro"), ("b", "c")]
        );
        let plain: String = inlines
            .iter()
            .filter_map(|i| match i {
                MdInline::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(!plain.contains("]("), "no raw markdown left: {plain:?}");

        // A bracket that doesn't start a link doesn't swallow the next link.
        let inlines = parse_inlines("[note] see [docs](https://x.dev)", InlineStyle::default());
        assert!(inlines.iter().any(|i| matches!(
            i,
            MdInline::Link { label, url, .. } if label == "docs" && url == "https://x.dev"
        )));
    }

    #[test]
    fn test_markdown_parses_and_renders_all_rich_blocks_and_inline_styles() {
        let md = r##"# Main Title

Paragraph with **bold**, *italic*, ~~deprecated~~, `inline_code()`, and a [RustCode Docs](https://rustcode.dev/docs).

> Quoted note with **emphasis** and `code`.

- First item
  - Nested child
- [x] Completed task

1. Step one
2. Step two

| Column A | Center | Right |
| :--- | :---: | ---: |
| Alpha | **Beta** | `42` |
| Gamma | ~~Old~~ | 99 |

```rust
// Rust sample
pub fn answer() -> i32 {
    let value = "hello";
    42
}
```

---
"##;

        let blocks = parse_markdown(md);
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::Heading { level: 1, .. })));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::Blockquote(_))));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::List(_))));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::Table { .. })));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::CodeBlock { lang: Some(l), .. } if l == "rust")));
        assert!(blocks.iter().any(|b| matches!(b, MdBlock::HorizontalRule)));

        let theme = WorkbenchThemeStyles::dark_default();
        let color_theme = ThemeService::default_dark_theme();
        let font = FontMetrics::default_ui();
        let bounds = Rect::from_xywh(0.0, 0.0, 420.0, 900.0);
        let opts = MarkdownRenderOptions {
            color_theme: Some(&color_theme),
            draw_scrollbar: true,
            ..Default::default()
        };

        let mut scene = Scene::new();
        let res = render_markdown(md, bounds, &theme, &font, &opts, &mut scene);
        assert!(res.content_height > 200.0);

        let runs = scene.glyph_runs();
        assert!(runs.iter().any(|r| r.text.contains("Main") && r.bold));
        assert!(runs.iter().any(|r| r.text.contains("bold") && r.bold));
        assert!(runs.iter().any(|r| r.text.contains("italic") && r.italic));
        assert!(runs.iter().any(|r| r.text.contains("deprecated") && r.strikethrough));
        assert!(runs.iter().any(|r| r.text.contains("inline_code()")));

        // Clickable link hit-testing returns exact URL
        assert!(!res.link_hits.is_empty());
        assert!(res
            .link_hits
            .iter()
            .all(|h| h.url == "https://rustcode.dev/docs"));

        // Syntax-highlighted code block emits distinct token colors for comment, keyword, string, number
        let comment_run = runs.iter().find(|r| r.text.contains("// Rust sample")).unwrap();
        let string_run = runs.iter().find(|r| r.text.contains("\"hello\"")).unwrap();
        assert_ne!(comment_run.color, string_run.color);

        // Hovering a link hit sets `hovered_link`
        let link_pt = Point::new(
            res.link_hits[0].rect.min_x() + 2.0,
            res.link_hits[0].rect.min_y() + 2.0,
        );
        let hover_opts = MarkdownRenderOptions {
            hovered_point: Some(link_pt),
            color_theme: Some(&color_theme),
            ..Default::default()
        };
        let mut hover_scene = Scene::new();
        let hover_res = render_markdown(md, bounds, &theme, &font, &hover_opts, &mut hover_scene);
        assert_eq!(
            hover_res.hovered_link.as_deref(),
            Some("https://rustcode.dev/docs")
        );
    }

    #[test]
    fn test_markdown_wrapping_scrolling_and_inline_svg_png_images() {
        let tmp = tempfile::tempdir().unwrap();
        let svg_bytes = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" fill="#00AAFF"/></svg>"##;
        std::fs::write(tmp.path().join("diagram.svg"), svg_bytes).unwrap();
        let png_bytes = encode_test_png_2x2([255, 80, 0, 255]);
        std::fs::write(tmp.path().join("badge.png"), &png_bytes).unwrap();

        let md = "This is a long wrapping paragraph designed to wrap across multiple visual lines when rendered inside a narrow container width.\n\n![Diagram](diagram.svg)\n\nInline ![Badge](badge.png) and data URI ![Dot](data:image/svg+xml;utf8,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20viewBox%3D%220%200%2016%2016%22%3E%3Ccircle%20cx%3D%228%22%20cy%3D%228%22%20r%3D%226%22%20fill%3D%22currentColor%22%2F%3E%3C%2Fsvg%3E).\n";

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let narrow_opts = MarkdownRenderOptions {
            base_dir: Some(tmp.path()),
            scale_factor: 2.0,
            ..Default::default()
        };
        let wide_h = measure_markdown(md, 600.0, &theme, &font, &narrow_opts);
        let narrow_h = measure_markdown(md, 160.0, &theme, &font, &narrow_opts);
        assert!(narrow_h > wide_h, "narrow container must wrap into taller height");

        // Render full viewport to confirm all 3 images emit ImageQuad
        let mut full_scene = Scene::new();
        let full_res = render_markdown(
            md,
            Rect::from_xywh(0.0, 0.0, 320.0, 600.0),
            &theme,
            &font,
            &narrow_opts,
            &mut full_scene,
        );
        assert_eq!(full_scene.images().len(), 3);
        assert_eq!(full_res.max_scroll, 0.0);

        // Render short scrolled viewport and verify scrollbar + clamped scroll offset
        let mut state = MarkdownSurfaceState::default();
        let short_bounds = Rect::from_xywh(0.0, 0.0, 240.0, 80.0);
        let scroll_opts = MarkdownRenderOptions {
            scroll_top: 9999.0,
            base_dir: Some(tmp.path()),
            draw_scrollbar: true,
            ..Default::default()
        };
        let mut scroll_scene = Scene::new();
        let scroll_res = render_markdown(md, short_bounds, &theme, &font, &scroll_opts, &mut scroll_scene);
        assert!(scroll_res.max_scroll > 0.0);
        assert!((scroll_res.effective_scroll - scroll_res.max_scroll).abs() < 0.01);
        state.record_render(short_bounds, scroll_res);
        assert!(state.scroll_by(-20.0));
        assert!(state.scroll_top < state.last_result.max_scroll);
    }

    #[test]
    fn test_percent_decode_handles_utf8_after_percent_without_panic() {
        // Multi-byte UTF-8 immediately after '%' must not panic on non-char boundaries.
        assert_eq!(
            String::from_utf8(percent_decode("100%—ok")).unwrap(),
            "100%—ok"
        );
        assert_eq!(
            String::from_utf8(percent_decode("%aé%20%2F")).unwrap(),
            "%aé /"
        );
        // SVG data URI containing `width="100%"` followed by UTF-8 em-dash inside `<text>` renders safely.
        let md = "![Utf8Svg](data:image/svg+xml;utf8,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20viewBox%3D%220%200%2016%2016%22%3E%3Crect%20width%3D%22100%25%22%20height%3D%22100%25%22%20fill%3D%22%2300AAFF%22%2F%3E%3Ctitle%3E100%—%aé%3C%2Ftitle%3E%3C%2Fsvg%3E)";
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        let _ = render_markdown(
            md,
            Rect::from_xywh(0.0, 0.0, 200.0, 100.0),
            &theme,
            &font,
            &MarkdownRenderOptions::default(),
            &mut scene,
        );
        assert_eq!(scene.images().len(), 1);
    }

    #[test]
    fn images_that_cannot_be_drawn_link_to_the_image() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("demo.gif"), b"GIF89a").unwrap();
        let md = "![Screenshot](https://example.com/shot.png)\n\nSee ![Demo](demo.gif) here.\n\n![Missing](nothere.gif)\n";
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        let opts = MarkdownRenderOptions {
            base_dir: Some(tmp.path()),
            ..Default::default()
        };
        let mut scene = Scene::new();
        let res = render_markdown(md, bounds, &theme, &font, &opts, &mut scene);
        let urls: Vec<&str> = res.link_hits.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(urls[0], "https://example.com/shot.png");
        assert_eq!(urls[1], crate::path_to_file_uri(&tmp.path().join("demo.gif")));
        assert_eq!(urls.len(), 2, "a missing file links nowhere: {urls:?}");
        let runs = scene.glyph_runs();
        assert!(runs.iter().any(|r| r.text == "Screenshot" && r.underline));
        assert!(!runs.iter().any(|r| r.text.contains("[Screenshot]")));
        assert!(runs.iter().any(|r| r.text.contains("[Missing]")));
    }

    #[test]
    fn downloaded_web_images_are_drawn() {
        let md = "# Shots\n\n![Screenshot](https://example.com/shot.png)\n\n\
                  Built ![badge](https://img.example.com/badge.svg) today.\n\n\
                  ![Video](https://example.com/demo.gif)\n";
        assert_eq!(
            remote_image_urls(md),
            vec![
                "https://example.com/shot.png".to_string(),
                "https://img.example.com/badge.svg".to_string(),
                "https://example.com/demo.gif".to_string(),
            ]
        );
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="90" height="20"><rect width="90" height="20" fill="#4c1"/></svg>"##;
        let mut images = RemoteImages::new();
        images.insert(
            "https://example.com/shot.png".to_string(),
            decode_remote_image(&encode_test_png_2x2([255, 0, 0, 255]), Some("image/png")).unwrap(),
        );
        images.insert(
            "https://img.example.com/badge.svg".to_string(),
            decode_remote_image(svg, None).unwrap(),
        );
        // A broken download keeps the alt-text link.
        assert!(decode_remote_image(b"GIF89a....", Some("image/gif")).is_none());
        assert!(decode_remote_image(b"<html>not found</html>", Some("text/html")).is_none());

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 600.0);
        let opts = MarkdownRenderOptions {
            remote_images: Some(&images),
            ..Default::default()
        };
        let mut scene = Scene::new();
        let res = render_markdown(md, bounds, &theme, &font, &opts, &mut scene);
        assert_eq!(scene.images().len(), 2, "the PNG and the SVG badge are drawn");
        let urls: Vec<&str> = res.link_hits.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(urls, vec!["https://example.com/demo.gif"]);

        // Without downloads every image is still a link.
        let mut plain = Scene::new();
        let res = render_markdown(md, bounds, &theme, &font, &MarkdownRenderOptions::default(), &mut plain);
        assert!(plain.images().is_empty());
        assert_eq!(res.link_hits.len(), 3);
    }

    #[test]
    fn only_https_images_are_downloaded() {
        assert!(is_remote_image_url("https://example.com/a.png"));
        assert!(!is_remote_image_url("http://example.com/a.png"));
        assert!(!is_remote_image_url("images/a.png"));
        assert!(!is_remote_image_url("data:image/png;base64,AAAA"));
        assert!(remote_image_urls("![a](http://example.com/a.png)").is_empty());
    }

    #[test]
    fn downloaded_jpeg_and_gif_images_decode() {
        let rgb: Vec<u8> = (0..4 * 2).flat_map(|i| [i as u8 * 30, 120, 200]).collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&rgb, 4, 2, image::ExtendedColorType::Rgb8)
            .unwrap();
        match decode_remote_image(&jpeg, Some("image/jpeg")) {
            Some(RemoteImage::Raster(img)) => assert_eq!((img.width, img.height), (4, 2)),
            other => panic!("JPEG did not decode: {other:?}"),
        }

        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            let frame = image::RgbaImage::from_pixel(3, 5, image::Rgba([10, 200, 30, 255]));
            encoder.encode_frame(image::Frame::new(frame.clone())).unwrap();
            encoder.encode_frame(image::Frame::new(frame)).unwrap();
        }
        // No content type: the signature decides, and an animation shows its first frame.
        match decode_remote_image(&gif, None) {
            Some(RemoteImage::Raster(img)) => assert_eq!((img.width, img.height), (3, 5)),
            other => panic!("GIF did not decode: {other:?}"),
        }
    }

    #[test]
    fn large_downloaded_images_are_scaled_down() {
        let big = ImageData::from_rgba8(3200, 40, vec![255; 3200 * 40 * 4]).unwrap();
        let fitted = fit_remote_raster(big).unwrap();
        assert_eq!((fitted.width, fitted.height), (REMOTE_IMAGE_MAX_SIDE, 20));
        let small = ImageData::from_rgba8(8, 8, vec![0; 8 * 8 * 4]).unwrap();
        assert_eq!(fit_remote_raster(small).unwrap().width, 8);
    }
}
