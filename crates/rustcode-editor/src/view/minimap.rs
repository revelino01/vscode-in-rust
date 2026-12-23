//! Minimap layout calculation and scene rendering for `EditorView`.
//!
//! Supports both block and character-level rendering modes (`editor.minimap.renderCharacters`),
//! git diff / find match / selection / error markers, `MARK:` section headers,
//! configurable `side` (`left`/`right`), and `autohide` (`always`/`mouseover`).

#![forbid(unsafe_code)]

use crate::model::piece_table::PieceTable;
use crate::syntax::SyntaxHighlighter;
use crate::viewmodel::{DiagnosticSeverity, EditorDiagnostic};
use parking_lot::Mutex;
use rustcode_platform::render::{
    Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene, WorkbenchThemeStyles,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MINIMAP_WIDTH: f32 = 84.0;

/// Minimap rendering mode (`editor.minimap.renderCharacters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MinimapRenderMode {
    /// Compact horizontal token blocks (fast fallback / `renderCharacters: false`).
    #[default]
    Blocks,
    /// Miniature character-level rendering (`renderCharacters: true`).
    Characters,
}

/// Which side of the editor viewport the minimap attaches to (`editor.minimap.side`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MinimapSide {
    #[default]
    Right,
    Left,
}

/// Visibility policy for the minimap (`editor.minimap.autohide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MinimapAutohide {
    #[default]
    Always,
    Mouseover,
}

/// Git diff gutter change kind surfaced on the minimap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MinimapGitChangeKind {
    Added,
    Modified,
    Deleted,
}

/// Section header extracted from a `MARK:` comment or `#region` marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinimapSectionHeader {
    pub line: usize,
    pub label: String,
    pub has_separator: bool,
}

/// Aggregated overlay markers rendered on the minimap.
#[derive(Debug, Clone, Default)]
pub struct MinimapMarkers {
    pub diagnostics: Vec<EditorDiagnostic>,
    /// `(line_idx, kind)` git diff change markers.
    pub git_changes: Vec<(usize, MinimapGitChangeKind)>,
    /// `(line_idx, is_current_match)` find match markers.
    pub find_matches: Vec<(usize, bool)>,
    /// `(start_line, end_line)` inclusive active selection line spans.
    pub selections: Vec<(usize, usize)>,
    /// Optional precomputed `MARK:` section headers (recommended on large files to avoid
    /// scanning lines per frame; when `None`, `render_minimap_extended` reuses only the
    /// already-sampled minimap rows in O(minimap_height) with zero extra buffer reads).
    pub section_headers: Option<Vec<MinimapSectionHeader>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MinimapState {
    pub enabled: bool,
    pub width: f32,
    pub dragging: bool,
    pub render_mode: MinimapRenderMode,
    pub side: MinimapSide,
    pub autohide: MinimapAutohide,
    pub hovered: bool,
    pub show_section_headers: bool,
    pub max_column: usize,
}

impl Default for MinimapState {
    fn default() -> Self {
        Self {
            enabled: true,
            width: DEFAULT_MINIMAP_WIDTH,
            dragging: false,
            render_mode: MinimapRenderMode::Blocks,
            side: MinimapSide::Right,
            autohide: MinimapAutohide::Always,
            hovered: false,
            show_section_headers: true,
            max_column: 120,
        }
    }
}

impl MinimapState {
    /// Returns whether the minimap should currently be visible considering `enabled` and `autohide`.
    pub fn is_visible(&self) -> bool {
        if !self.enabled {
            return false;
        }
        match self.autohide {
            MinimapAutohide::Always => true,
            MinimapAutohide::Mouseover => self.hovered || self.dragging,
        }
    }

    /// Computes the minimap rect positioned on the configured `side` inside `editor_bounds`
    /// (respecting `gutter_w` when positioned on the left and `scrollbar_w` on the right).
    pub fn compute_rect(
        &self,
        editor_bounds: Rect,
        gutter_w: f32,
        scrollbar_w: f32,
    ) -> Option<Rect> {
        if !self.is_visible()
            || !editor_bounds.is_finite_positive()
            || !self.width.is_finite()
            || self.width <= 0.0
        {
            return None;
        }
        let avail_w = (editor_bounds.width() - gutter_w - scrollbar_w).max(0.0);
        if avail_w < self.width + 40.0 {
            return None;
        }
        let x = match self.side {
            MinimapSide::Right => editor_bounds.max_x() - scrollbar_w - self.width,
            MinimapSide::Left => editor_bounds.min_x() + gutter_w,
        };
        let rect = Rect::from_xywh(x, editor_bounds.min_y(), self.width, editor_bounds.height());
        is_finite_minimap_rect(rect).then_some(rect)
    }

    /// Update mouse-hover state (used for `MinimapAutohide::Mouseover`).
    pub fn update_hover(&mut self, pos: Point, hit_rect: Option<Rect>) -> bool {
        let next = pos.x.is_finite()
            && pos.y.is_finite()
            && hit_rect.is_some_and(|r| r.contains(pos));
        let changed = self.hovered != next;
        self.hovered = next;
        changed
    }
}

/// Extracts `MARK:` section headers (e.g. `// MARK: - Section`, `# MARK: Setup`, `/* MARK: API */`)
/// from a buffer line.
pub fn parse_mark_section_header(line: &str) -> Option<(String, bool)> {
    let trimmed = line.trim();
    let comment_body = trimmed
        .strip_prefix("///")
        .or_else(|| trimmed.strip_prefix("//"))
        .or_else(|| trimmed.strip_prefix('#'))
        .or_else(|| trimmed.strip_prefix("--"))
        .or_else(|| {
            trimmed
                .strip_prefix("/*")
                .map(|s| s.strip_suffix("*/").unwrap_or(s))
        })?
        .trim();

    let rest = comment_body
        .strip_prefix("MARK:")
        .or_else(|| comment_body.strip_prefix("mark:"))?;
    let rest = rest.trim();
    if let Some(after_dash) = rest.strip_prefix('-') {
        let label = after_dash.trim();
        if label.is_empty() {
            return None;
        }
        Some((label.to_string(), true))
    } else if !rest.is_empty() {
        Some((rest.to_string(), false))
    } else {
        None
    }
}

#[inline]
fn line_might_contain_mark_header(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 5 {
        return false;
    }
    bytes.windows(5).any(|w| {
        (w[0] == b'M' || w[0] == b'm')
            && (w[1] == b'A' || w[1] == b'a')
            && (w[2] == b'R' || w[2] == b'r')
            && (w[3] == b'K' || w[3] == b'k')
            && w[4] == b':'
    })
}

/// Scans `buf` for all `MARK:` section headers (intended to be called on edit / precomputed into
/// `MinimapMarkers::section_headers`; capped for huge files to stay bounded).
pub fn scan_section_headers(buf: &PieceTable) -> Vec<MinimapSectionHeader> {
    let line_count = buf.line_count();
    if buf.len() >= crate::LARGE_FILE_BYTE_THRESHOLD
        || line_count >= crate::LARGE_FILE_LINE_THRESHOLD
    {
        return Vec::new();
    }
    let mut headers = Vec::new();
    buf.for_each_line(|line_idx, line| {
        if line_might_contain_mark_header(line) {
            if let Some((label, has_separator)) = parse_mark_section_header(line) {
                headers.push(MinimapSectionHeader {
                    line: line_idx,
                    label,
                    has_separator,
                });
            }
        }
    });
    headers
}

/// Scans half-open line range `[start_line, end_line)` in `buf` for `MARK:` section headers.
pub fn scan_section_headers_in_range(
    buf: &PieceTable,
    start_line: usize,
    end_line: usize,
) -> Vec<MinimapSectionHeader> {
    let line_count = buf.line_count();
    let start = start_line.min(line_count);
    let end = end_line.min(line_count);
    if start == 0 && end == line_count {
        let mut headers = Vec::new();
        buf.for_each_line(|line_idx, line| {
            if line_might_contain_mark_header(line) {
                if let Some((label, has_separator)) = parse_mark_section_header(line) {
                    headers.push(MinimapSectionHeader {
                        line: line_idx,
                        label,
                        has_separator,
                    });
                }
            }
        });
        return headers;
    }
    let mut headers = Vec::new();
    let mut line = String::new();
    for line_idx in start..end {
        if buf.copy_line_content_into(line_idx, &mut line) && line_might_contain_mark_header(&line)
        {
            if let Some((label, has_separator)) = parse_mark_section_header(&line) {
                headers.push(MinimapSectionHeader {
                    line: line_idx,
                    label,
                    has_separator,
                });
            }
        }
    }
    headers
}

#[derive(Debug, Clone, PartialEq)]
pub struct MinimapLayout {
    pub rect: Rect,
    pub line_count: usize,
    pub visible_lines: f32,
    pub line_step: f32,
    pub slider_y: f32,
    pub slider_h: f32,
    pub slider_travel: f32,
    pub is_compressed: bool,
}

impl MinimapLayout {
    pub fn compute(
        rect: Rect,
        line_count: usize,
        scroll_top: f32,
        viewport_height: f32,
        line_height: f32,
    ) -> Self {
        let line_count = line_count.max(1);
        let max_scroll = line_count.saturating_sub(1) as f32;
        let safe_line_height = if line_height.is_finite() {
            line_height.max(1.0)
        } else {
            1.0
        };
        let safe_viewport_height = if viewport_height.is_finite() {
            viewport_height.max(0.0)
        } else {
            0.0
        };
        let safe_scroll_top = if scroll_top.is_finite() {
            scroll_top.max(0.0)
        } else {
            0.0
        };
        let visible_lines = (safe_viewport_height / safe_line_height).max(1.0);
        let raw_min_x = if rect.min_x().is_finite() {
            rect.min_x()
        } else {
            0.0
        };
        let raw_w = if rect.width().is_finite() {
            rect.width().max(0.0)
        } else {
            0.0
        };
        let (safe_min_x, safe_w) = if (raw_min_x + raw_w).is_finite() {
            (raw_min_x, raw_w)
        } else {
            (0.0, 0.0)
        };
        let raw_rect_h = if rect.height().is_finite() {
            rect.height().max(1.0)
        } else {
            1.0
        };
        let raw_min_y = if rect.min_y().is_finite() {
            rect.min_y()
        } else {
            0.0
        };
        let (min_y, rect_h) = if (raw_min_y + raw_rect_h).is_finite() {
            (raw_min_y, raw_rect_h)
        } else {
            (0.0, 1.0)
        };
        let max_y = min_y + rect_h;
        let sanitized_rect = Rect::from_xywh(safe_min_x, min_y, safe_w, rect_h);
        let is_compressed = line_count as f32 * 3.0 > rect_h;

        let (line_step, mut slider_h, slider_travel, slider_y) = if !is_compressed {
            let line_step = 3.0;
            let slider_h = (visible_lines * line_step).clamp(12.0_f32.min(rect_h), rect_h);
            let slider_travel = (rect_h - slider_h).max(0.0);
            let raw_y = min_y + safe_scroll_top * line_step;
            let slider_y = if raw_y.is_finite() {
                raw_y.clamp(min_y, (max_y - slider_h).max(min_y))
            } else {
                min_y
            };
            (line_step, slider_h, slider_travel, slider_y)
        } else {
            let line_step = rect_h / line_count as f32;
            let slider_h = ((visible_lines / line_count as f32) * rect_h)
                .clamp(16.0_f32.min(rect_h), rect_h);
            let slider_travel = (rect_h - slider_h).max(0.0);
            let ratio = if max_scroll > 0.0 {
                (safe_scroll_top / max_scroll).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let raw_y = min_y + ratio * slider_travel;
            let slider_y = if raw_y.is_finite() { raw_y } else { min_y };
            (line_step, slider_h, slider_travel, slider_y)
        };
        let mut backoff = 0u8;
        while slider_h > 0.0 && !(slider_y + slider_h).is_finite() && backoff < 8 {
            slider_h = f32::from_bits(slider_h.to_bits() - 1);
            backoff += 1;
        }
        if !(slider_y + slider_h).is_finite() {
            slider_h = 0.0;
        }

        Self {
            rect: sanitized_rect,
            line_count,
            visible_lines,
            line_step,
            slider_y,
            slider_h,
            slider_travel,
            is_compressed,
        }
    }

    pub fn line_y(&self, line_idx: usize) -> f32 {
        let min_y = if self.rect.min_y().is_finite() {
            self.rect.min_y()
        } else {
            0.0
        };
        let step = if self.line_step.is_finite() && self.line_step > 0.0 {
            self.line_step
        } else {
            0.0
        };
        let y = min_y + line_idx as f32 * step;
        if y.is_finite() {
            y
        } else {
            min_y
        }
    }

    pub fn scroll_top_for_y(&self, y: f32) -> f32 {
        if !y.is_finite() {
            return 0.0;
        }
        let min_y = if self.rect.min_y().is_finite() {
            self.rect.min_y()
        } else {
            0.0
        };
        let max_scroll = self.line_count.saturating_sub(1) as f32;
        if !self.is_compressed {
            if !self.line_step.is_finite() || self.line_step <= 0.0 {
                return 0.0;
            }
            let raw = (y - min_y) / self.line_step;
            if raw.is_nan() {
                0.0
            } else {
                raw.clamp(0.0, max_scroll)
            }
        } else if self.slider_travel.is_finite() && self.slider_travel > 0.0 {
            let slider_h = if self.slider_h.is_finite() {
                self.slider_h
            } else {
                0.0
            };
            let ratio = (y - min_y - slider_h * 0.5) / self.slider_travel;
            if ratio.is_nan() {
                0.0
            } else {
                ratio.clamp(0.0, 1.0) * max_scroll
            }
        } else {
            0.0
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_minimap(
    layout: &MinimapLayout,
    buf: &PieceTable,
    syntax_highlighter: &Mutex<Option<SyntaxHighlighter>>,
    diagnostics: &[EditorDiagnostic],
    cursor_line: usize,
    dragging: bool,
    theme: &WorkbenchThemeStyles,
    scene: &mut Scene,
) {
    let markers = MinimapMarkers {
        diagnostics: diagnostics.to_vec(),
        ..MinimapMarkers::default()
    };
    let state = MinimapState {
        dragging,
        show_section_headers: false,
        ..MinimapState::default()
    };
    render_minimap_extended(
        layout,
        buf,
        syntax_highlighter,
        &markers,
        cursor_line,
        &state,
        theme,
        None,
        scene,
    );
}

/// Extended minimap renderer supporting block & character-level rendering modes,
/// git diff / find match / selection / error markers, `MARK:` section headers,
/// `side` (`Left`/`Right`), and `autohide` (`Always`/`Mouseover`).
#[allow(clippy::too_many_arguments)]
pub fn render_minimap_extended(
    layout: &MinimapLayout,
    buf: &PieceTable,
    syntax_highlighter: &Mutex<Option<SyntaxHighlighter>>,
    markers: &MinimapMarkers,
    cursor_line: usize,
    state: &MinimapState,
    theme: &WorkbenchThemeStyles,
    font: Option<&FontMetrics>,
    scene: &mut Scene,
) {
    if !state.is_visible()
        || !is_finite_minimap_rect(layout.rect)
        || layout.rect.width() <= 0.0
        || layout.rect.height() <= 0.0
        || !layout.line_step.is_finite()
        || layout.line_step <= 0.0
        || !layout.slider_y.is_finite()
        || !layout.slider_h.is_finite()
    {
        return;
    }

    scene.push_clip(layout.rect);

    // 1. Background quad with side-appropriate separator border
    let border_edges = match state.side {
        MinimapSide::Right => Edges::new(0.0, 0.0, 0.0, 1.0),
        MinimapSide::Left => Edges::new(0.0, 1.0, 0.0, 0.0),
    };
    push_finite_minimap_quad(
        scene,
        Quad::new(layout.rect)
            .with_background(theme.minimap_background)
            .with_border_edges(theme.editor_gutter_border, border_edges),
    );

    // 2. Proportional viewport slider quad
    let slider_x = match state.side {
        MinimapSide::Right => layout.rect.min_x() + 1.0,
        MinimapSide::Left => layout.rect.min_x(),
    };
    let slider_rect = Rect::from_xywh(
        slider_x,
        layout.slider_y,
        (layout.rect.width() - 1.0).max(0.0),
        layout.slider_h,
    );
    // `editor.minimap.showSlider: "mouseover"`: the slider shows only while hovered or dragged.
    if state.dragging || state.hovered {
        let slider_color = if state.dragging {
            theme.minimap_slider_hover_bg
        } else {
            theme.minimap_slider_bg
        };
        push_finite_minimap_quad(scene, Quad::new(slider_rect).with_background(slider_color));
    }

    // 2b. Selection highlight bands behind code
    for &(sel_start, sel_end) in &markers.selections {
        let s = sel_start.min(layout.line_count.saturating_sub(1));
        let e = sel_end.min(layout.line_count.saturating_sub(1)).max(s);
        let sy = layout.line_y(s);
        let sh = ((e - s + 1) as f32 * layout.line_step).max(2.0);
        push_finite_minimap_quad(
            scene,
            Quad::new(Rect::from_xywh(
                layout.rect.min_x() + 2.0,
                sy,
                (layout.rect.width() - 4.0).max(0.0),
                sh,
            ))
            .with_background(theme.editor_selection.with_alpha(0.55)),
        );
    }

    // 3. Syntax-highlighted micro-blocks OR character-level glyphs per sampled line
    let total_lines = buf.line_count();
    let min_row_px = if state.render_mode == MinimapRenderMode::Characters {
        3.5
    } else {
        2.0
    };
    let max_rows = (layout.rect.height() / min_row_px).ceil().max(1.0) as usize;
    let sample_step = if total_lines > max_rows {
        (total_lines as f32 / max_rows as f32).ceil().max(1.0) as usize
    } else {
        1
    };

    let content_x = layout.rect.min_x() + 5.0;
    let max_content_x = layout.rect.max_x() - 6.0;
    let max_w = (max_content_x - content_x).max(4.0);
    let max_cols = state.max_column.clamp(40, 200) as f32;
    let col_scale = max_w / max_cols.min(80.0);
    let block_h = if layout.is_compressed {
        layout.line_step.clamp(1.0, 2.0)
    } else {
        2.0
    };

    let mut sampled_headers: Vec<MinimapSectionHeader> = Vec::new();
    let collect_sampled_headers = state.show_section_headers
        && markers.section_headers.is_none()
        && font.is_some_and(FontMetrics::is_finite);

    if content_x.is_finite()
        && max_content_x.is_finite()
        && col_scale.is_finite()
        && block_h.is_finite()
    {
        let mut highlighter_guard = syntax_highlighter.lock();
        let mut line_content = String::new();
        if total_lines <= SyntaxHighlighter::MAX_LINE_CACHE_ENTRIES
            && buf.len() < crate::LARGE_FILE_BYTE_THRESHOLD
        {
            if let Some(highlighter) = highlighter_guard.as_mut() {
                if highlighter.requires_sequential_warmup() || total_lines <= 512 {
                    let last_cached = highlighter.cache_len();
                    if last_cached < total_lines {
                        for l in last_cached..total_lines {
                            // Skip lines past `editor.maxTokenizationLineLength`, as the text
                            // area does: tokenizing a 300 KB line here took tens of seconds.
                            if buf.line_len_bytes(l).is_some_and(|len| {
                                len <= super::DEFAULT_MAX_TOKENIZATION_LINE_LENGTH
                            }) && buf.copy_line_content_into(l, &mut line_content)
                            {
                                highlighter.get_line_tokens(l, &line_content);
                            }
                        }
                    }
                }
            }
        }

        for line_idx in (0..total_lines).step_by(sample_step) {
            if !buf.copy_line_content_into(line_idx, &mut line_content) {
                continue;
            }
            // The minimap shows at most a couple of hundred columns. Draw only that much of a
            // very long line, as plain blocks: tokenizing and measuring a 1 MB line on every
            // frame froze the app.
            let is_long_line = line_content.len() > MINIMAP_MAX_LINE_BYTES;
            if is_long_line {
                let mut cut = MINIMAP_MAX_LINE_BYTES;
                while !line_content.is_char_boundary(cut) {
                    cut -= 1;
                }
                line_content.truncate(cut);
            }
            if line_content.trim().is_empty() {
                continue;
            }
            if collect_sampled_headers {
                if let Some((label, has_separator)) = parse_mark_section_header(&line_content) {
                    sampled_headers.push(MinimapSectionHeader {
                        line: line_idx,
                        label,
                        has_separator,
                    });
                }
            }
            let ry = layout.line_y(line_idx);
            if !ry.is_finite() || !(ry + block_h).is_finite() {
                continue;
            }

            if state.render_mode == MinimapRenderMode::Characters {
                if let Some(fm) = font {
                    if fm.is_finite() {
                        render_character_minimap_line(
                            line_idx,
                            &line_content,
                            content_x,
                            max_content_x,
                            ry,
                            layout.line_step.clamp(2.5, 5.0),
                            col_scale,
                            if is_long_line {
                                None
                            } else {
                                highlighter_guard.as_mut()
                            },
                            theme.editor_foreground.with_alpha(0.72),
                            fm,
                            scene,
                        );
                        continue;
                    }
                }
            }

            let mut drew_tokens = false;
            if let Some(highlighter) = highlighter_guard.as_mut().filter(|_| !is_long_line) {
                let tokens = highlighter.get_line_tokens(line_idx, &line_content);
                if !tokens.is_empty() {
                    for span in tokens {
                        let start = span.start.min(line_content.len());
                        let end = span.end.min(line_content.len());
                        if end <= start
                            || !line_content.is_char_boundary(start)
                            || !line_content.is_char_boundary(end)
                        {
                            continue;
                        }
                        let slice = &line_content[start..end];
                        if slice.trim().is_empty() {
                            continue;
                        }
                        let start_col = line_content[..start].chars().count() as f32;
                        let char_len = slice.chars().count() as f32;
                        let rx = content_x + start_col * col_scale;
                        if rx.is_finite() && rx < max_content_x {
                            let mut rw = (char_len * col_scale)
                                .max(2.0)
                                .min((max_content_x - rx).max(0.0));
                            if !rw.is_finite() {
                                rw = f32::MAX;
                            }
                            let mut backoff = 0u8;
                            while rw > 0.0 && !(rx + rw).is_finite() && backoff < 8 {
                                rw = f32::from_bits(rw.to_bits() - 1);
                                backoff += 1;
                            }
                            let quad_rect = Rect::from_xywh(rx, ry, rw, block_h);
                            if rw > 0.0 && is_finite_minimap_rect(quad_rect) {
                                let color =
                                    span.color.unwrap_or(theme.editor_foreground).with_alpha(0.65);
                                scene.push_quad(Quad::new(quad_rect).with_background(color));
                                drew_tokens = true;
                            }
                        }
                    }
                }
            }

            if !drew_tokens {
                render_plaintext_line_blocks(
                    &line_content,
                    content_x,
                    max_content_x,
                    ry,
                    block_h,
                    col_scale,
                    theme.editor_foreground.with_alpha(0.55),
                    scene,
                );
            }
        }
    }

    // 4. `MARK:` Section headers overlay (uses precomputed headers if provided, otherwise
    // reuses only the already-sampled minimap rows — zero full-file per-frame scan).
    if state.show_section_headers {
        if let Some(fm) = font {
            if fm.is_finite() {
                let headers: &[MinimapSectionHeader] = match &markers.section_headers {
                    Some(precomputed) => precomputed.as_slice(),
                    None => sampled_headers.as_slice(),
                };
                let header_font_size = (fm.font_size * 0.65).clamp(7.0, 11.0);
                let header_h = header_font_size + 3.0;
                let mut last_drawn_bottom = f32::NEG_INFINITY;
                for hdr in headers {
                    let hy = layout.line_y(hdr.line.min(layout.line_count.saturating_sub(1)));
                    if !hy.is_finite() || hy < last_drawn_bottom {
                        continue;
                    }
                    if hdr.has_separator {
                        push_finite_minimap_quad(
                            scene,
                            Quad::new(Rect::from_xywh(
                                layout.rect.min_x() + 2.0,
                                hy,
                                (layout.rect.width() - 4.0).max(0.0),
                                1.0,
                            ))
                            .with_background(theme.editor_gutter_border),
                        );
                    }
                    let bg_rect = Rect::from_xywh(
                        layout.rect.min_x() + 2.0,
                        hy + 1.0,
                        (layout.rect.width() - 4.0).max(0.0),
                        header_h,
                    );
                    if is_finite_minimap_rect(bg_rect) {
                        scene.push_quad(
                            Quad::new(bg_rect)
                                .with_background(theme.minimap_background.with_alpha(0.88)),
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                hdr.label.clone(),
                                Point::new(bg_rect.min_x() + 2.0, hy + 1.0),
                                bg_rect,
                                theme.editor_foreground.with_alpha(0.9),
                                header_font_size,
                            )
                            .with_font_metrics(fm)
                            .with_style(true, false, false),
                        );
                        last_drawn_bottom = hy + header_h + 2.0;
                    }
                }
            }
        }
    }

    // 5. Git diff markers on left strip of minimap
    for &(line, kind) in &markers.git_changes {
        let gy = layout.line_y(line.min(layout.line_count.saturating_sub(1)));
        let color = match kind {
            MinimapGitChangeKind::Added => theme.diff.overview_inserted_fg,
            MinimapGitChangeKind::Modified => theme.editor_info_foreground,
            MinimapGitChangeKind::Deleted => theme.diff.overview_removed_fg,
        };
        push_finite_minimap_quad(
            scene,
            Quad::new(Rect::from_xywh(
                layout.rect.min_x() + 1.0,
                gy,
                3.0,
                layout.line_step.max(2.5),
            ))
            .with_background(color),
        );
    }

    // 6. Find match markers across minimap width
    for &(line, is_current) in &markers.find_matches {
        let fy = layout.line_y(line.min(layout.line_count.saturating_sub(1)));
        let color = if is_current {
            theme.editor_cursor
        } else {
            theme.interactive.minimap_find_match_highlight
        };
        push_finite_minimap_quad(
            scene,
            Quad::new(Rect::from_xywh(
                layout.rect.min_x() + 4.0,
                fy,
                (layout.rect.width() - 10.0).max(4.0),
                if is_current { 3.0 } else { 2.0 },
            ))
            .with_background(color),
        );
    }

    // 7. Diagnostic severity ticks on right margin
    for diag in &markers.diagnostics {
        let d_line = diag.range.start.line.min(layout.line_count.saturating_sub(1));
        let dy = layout.line_y(d_line);
        let color = match diag.severity {
            DiagnosticSeverity::Error => theme.interactive.minimap_error_highlight,
            DiagnosticSeverity::Warning => theme.interactive.minimap_warning_highlight,
            DiagnosticSeverity::Information => theme.editor_info_foreground,
            DiagnosticSeverity::Hint => theme.editor_hint_foreground,
        };
        push_finite_minimap_quad(
            scene,
            Quad::new(Rect::from_xywh(layout.rect.max_x() - 6.0, dy, 5.0, 2.5))
                .with_background(color),
        );
    }

    // 8. Cursor line indicator
    let cy = layout.line_y(cursor_line.min(layout.line_count.saturating_sub(1)));
    push_finite_minimap_quad(
        scene,
        Quad::new(Rect::from_xywh(
            layout.rect.min_x() + 1.0,
            cy,
            (layout.rect.width() - 2.0).max(0.0),
            2.0,
        ))
        .with_background(theme.editor_cursor.with_alpha(0.85)),
    );

    scene.pop_clip();
}

/// Bytes of one line the minimap draws; the rest is far past its right edge.
const MINIMAP_MAX_LINE_BYTES: usize = 1_000;

#[allow(clippy::too_many_arguments)]
fn render_character_minimap_line(
    line_idx: usize,
    line_content: &str,
    content_x: f32,
    max_content_x: f32,
    ry: f32,
    row_h: f32,
    col_scale: f32,
    highlighter: Option<&mut SyntaxHighlighter>,
    default_fg: Rgba,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let mini_font_size = (row_h * 0.95).clamp(2.5, 5.5);
    let max_chars = 80usize;
    let clipped: String = line_content.chars().take(max_chars).collect();
    if let Some(hl) = highlighter {
        let tokens = hl.get_line_tokens(line_idx, line_content);
        if !tokens.is_empty() {
            for span in tokens {
                let s = span.start.min(line_content.len());
                let e = span.end.min(line_content.len());
                if e <= s || !line_content.is_char_boundary(s) || !line_content.is_char_boundary(e)
                {
                    continue;
                }
                let slice = &line_content[s..e];
                if slice.trim().is_empty() {
                    continue;
                }
                let start_col = line_content[..s].chars().count();
                if start_col >= max_chars {
                    break;
                }
                let rx = content_x + start_col as f32 * col_scale;
                let rw = (max_content_x - rx).max(0.0);
                let rect = Rect::from_xywh(rx, ry, rw, row_h);
                if rw > 0.0 && is_finite_minimap_rect(rect) {
                    let color = span.color.unwrap_or(default_fg).with_alpha(0.75);
                    scene.push_finite_text(
                        GlyphRun::new(
                            slice.chars().take(max_chars - start_col).collect(),
                            Point::new(rx, ry),
                            rect,
                            color,
                            mini_font_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
            return;
        }
    }

    let rect = Rect::from_xywh(content_x, ry, (max_content_x - content_x).max(0.0), row_h);
    if rect.width() > 0.0 && is_finite_minimap_rect(rect) {
        scene.push_finite_text(
            GlyphRun::new(
                clipped,
                Point::new(content_x, ry),
                rect,
                default_fg,
                mini_font_size,
            )
            .with_font_metrics(font),
        );
    }
}

fn is_finite_minimap_rect(rect: Rect) -> bool {
    rect.min_x().is_finite()
        && rect.min_y().is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.max_x().is_finite()
        && rect.max_y().is_finite()
}

fn push_finite_minimap_quad(scene: &mut Scene, quad: Quad) {
    if is_finite_minimap_rect(quad.bounds) {
        scene.push_quad(quad);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_plaintext_line_blocks(
    line_content: &str,
    content_x: f32,
    max_content_x: f32,
    ry: f32,
    block_h: f32,
    col_scale: f32,
    color: Rgba,
    scene: &mut Scene,
) {
    let mut run_start: Option<usize> = None;
    let mut char_idx = 0usize;
    for ch in line_content.chars() {
        if ch.is_whitespace() {
            if let Some(start) = run_start.take() {
                push_block(
                    start,
                    char_idx - start,
                    content_x,
                    max_content_x,
                    ry,
                    block_h,
                    col_scale,
                    color,
                    scene,
                );
            }
        } else if run_start.is_none() {
            run_start = Some(char_idx);
        }
        char_idx += 1;
    }
    if let Some(start) = run_start {
        push_block(
            start,
            char_idx - start,
            content_x,
            max_content_x,
            ry,
            block_h,
            col_scale,
            color,
            scene,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn push_block(
    start_col: usize,
    char_len: usize,
    content_x: f32,
    max_content_x: f32,
    ry: f32,
    block_h: f32,
    col_scale: f32,
    color: Rgba,
    scene: &mut Scene,
) {
    let rx = content_x + start_col as f32 * col_scale;
    if rx.is_finite() && rx < max_content_x {
        let mut rw = (char_len as f32 * col_scale)
            .max(2.0)
            .min((max_content_x - rx).max(0.0));
        if !rw.is_finite() {
            rw = f32::MAX;
        }
        let mut backoff = 0u8;
        while rw > 0.0 && !(rx + rw).is_finite() && backoff < 8 {
            rw = f32::from_bits(rw.to_bits() - 1);
            backoff += 1;
        }
        let quad_rect = Rect::from_xywh(rx, ry, rw, block_h);
        if rw > 0.0 && is_finite_minimap_rect(quad_rect) {
            scene.push_quad(Quad::new(quad_rect).with_background(color));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_minimap_layout_compute_short_and_non_finite_heights_no_panic() {
        for height in [
            0.0_f32,
            0.5,
            5.0,
            10.0,
            12.0,
            15.9,
            -4.0,
            f32::NAN,
            f32::INFINITY,
        ] {
            let rect = Rect::from_xywh(716.0, 0.0, 84.0, height);
            for line_count in [0, 1, 2, 300] {
                let layout = MinimapLayout::compute(rect, line_count, 0.0, height, 20.0);
                assert!(layout.slider_h.is_finite());
                assert!(layout.slider_y.is_finite());
                assert!(layout.slider_travel.is_finite());
                assert!(layout.slider_h >= 0.0);
                assert!(layout.slider_travel >= 0.0);
                if height.is_finite() && height >= 1.0 {
                    assert!(layout.slider_h <= height);
                }
            }
        }

        let nan_rect = Rect::from_xywh(0.0, f32::NAN, 84.0, 10.0);
        let layout = MinimapLayout::compute(nan_rect, 100, f32::NAN, f32::NAN, f32::NAN);
        assert!(layout.slider_h.is_finite());
        assert!(layout.slider_y.is_finite());
        assert_eq!(layout.scroll_top_for_y(f32::NAN), 0.0);
    }

    #[test]
    fn test_minimap_layout_compute_sanitizes_non_finite_rect_and_outputs() {
        use rustcode_platform::render::{Point, Size};

        let non_finite_rects = [
            Rect::from_xywh(716.0, f32::NAN, 84.0, 200.0),
            Rect::from_xywh(716.0, f32::INFINITY, 84.0, 200.0),
            Rect::from_xywh(716.0, f32::NEG_INFINITY, 84.0, 200.0),
            Rect::from_xywh(f32::NAN, f32::INFINITY, 84.0, 200.0),
            Rect::from_xywh(f32::INFINITY, 0.0, f32::INFINITY, 200.0),
            Rect::new(Point::zero(), Size::new(84.0, f32::NAN)),
            Rect::new(Point::new(f32::MAX, f32::MAX), Size::new(100.0, 100.0)),
        ];

        for rect in non_finite_rects {
            for line_count in [0usize, 1, 300] {
                let layout = MinimapLayout::compute(rect, line_count, 5.0, 200.0, 20.0);
                assert!(layout.rect.min_x().is_finite());
                assert!(layout.rect.min_y().is_finite());
                assert!(layout.rect.width().is_finite());
                assert!(layout.rect.height().is_finite());
                assert!(layout.rect.max_x().is_finite());
                assert!(layout.rect.max_y().is_finite());
                assert!(layout.rect.width() >= 0.0);
                assert!(layout.rect.height() >= 1.0);

                let ly0 = layout.line_y(0);
                let ly10 = layout.line_y(10);
                assert!(ly0.is_finite() && ly0 >= 0.0);
                assert!(ly10.is_finite() && ly10 >= 0.0);

                for y in [
                    0.0_f32,
                    50.0,
                    -25.0,
                    f32::NAN,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                ] {
                    let st = layout.scroll_top_for_y(y);
                    assert!(
                        st.is_finite() && st >= 0.0,
                        "expected finite >= 0.0 scroll_top_for_y({}), got {} for rect={:?}",
                        y,
                        st,
                        rect
                    );
                }
            }
        }

        let bad_layout = MinimapLayout {
            rect: Rect::new(Point::zero(), Size::new(84.0, f32::NAN)),
            line_count: 10,
            visible_lines: 10.0,
            line_step: 3.0,
            slider_y: 0.0,
            slider_h: 20.0,
            slider_travel: 0.0,
            is_compressed: false,
        };
        let buf = PieceTable::from_str("fn main() {}");
        let sh = Mutex::new(None);
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        render_minimap(&bad_layout, &buf, &sh, &[], 0, false, &theme, &mut scene);
        assert!(scene.is_empty());
    }

    #[test]
    fn test_render_minimap_f32_max_width_no_non_finite_quads() {
        use crate::syntax::GrammarRegistry;
        use rustcode_platform::render::{Point, SceneNode, Size};
        use rustcode_platform::theme::ThemeService;

        let lines: String = (0..300)
            .map(|i| format!("let variable_name_{} = \"value_{}\";\n", i, i))
            .collect();
        let buf = PieceTable::from_str(&lines);
        let registry = GrammarRegistry::default();
        let theme_svc = ThemeService::default_dark_theme();
        let sh_rust = Mutex::new(
            registry
                .get_by_id("rust")
                .map(|g| SyntaxHighlighter::new(g, theme_svc)),
        );
        let sh_plain = Mutex::new(None);
        let theme = WorkbenchThemeStyles::dark_default();
        let diags = vec![EditorDiagnostic::error(
            crate::cursor::Range::new(
                crate::cursor::Position::new(10, 0),
                crate::cursor::Position::new(10, 5),
            ),
            "err",
        )];

        for rect in [
            Rect::new(Point::new(716.0, 0.0), Size::new(f32::MAX, 200.0)),
            Rect::from_xywh(716.0, 0.0, f32::MAX, f32::MAX),
            Rect::new(Point::new(0.0, 0.0), Size::new(f32::MAX, 1e38)),
        ] {
            let layout = MinimapLayout::compute(rect, buf.line_count(), 0.0, rect.height(), 20.0);
            for sh in [&sh_plain, &sh_rust] {
                let mut scene = Scene::new();
                render_minimap(&layout, &buf, sh, &diags, 5, false, &theme, &mut scene);
                let mut clip_depth = 0isize;
                for node in scene.nodes() {
                    match node {
                        SceneNode::PushClip(r) => {
                            clip_depth += 1;
                            assert!(is_finite_minimap_rect(*r), "non-finite clip: {:?}", r);
                        }
                        SceneNode::PopClip => {
                            clip_depth -= 1;
                            assert!(clip_depth >= 0);
                        }
                        SceneNode::Quad(q) => {
                            assert!(
                                is_finite_minimap_rect(q.bounds),
                                "non-finite Quad bounds in minimap: {:?}",
                                q.bounds
                            );
                        }
                        _ => {}
                    }
                }
                assert_eq!(clip_depth, 0);
            }
        }
    }

    #[test]
    fn test_minimap_characters_markers_mark_headers_side_and_autohide() {
        let src = "// MARK: - Initialization\nfn init() {\n    let a = 1;\n}\n// MARK: Helpers\nfn run() {}\n";
        let buf = PieceTable::from_str(src);
        let headers = scan_section_headers(&buf);
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[0].label, "Initialization");
        assert!(headers[0].has_separator);
        assert_eq!(headers[1].label, "Helpers");
        assert!(!headers[1].has_separator);

        let mut state = MinimapState {
            render_mode: MinimapRenderMode::Characters,
            side: MinimapSide::Left,
            autohide: MinimapAutohide::Mouseover,
            hovered: false,
            ..MinimapState::default()
        };
        assert!(!state.is_visible());
        let editor_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        assert!(state.compute_rect(editor_bounds, 48.0, 12.0).is_none());

        state.hovered = true;
        assert!(state.is_visible());
        let left_rect = state.compute_rect(editor_bounds, 48.0, 12.0).unwrap();
        assert_eq!(left_rect.min_x(), 48.0);

        let layout = MinimapLayout::compute(left_rect, buf.line_count(), 0.0, 400.0, 20.0);
        let sh = Mutex::new(None);
        let markers = MinimapMarkers {
            diagnostics: vec![EditorDiagnostic::error(
                crate::cursor::Range::new(
                    crate::cursor::Position::new(2, 0),
                    crate::cursor::Position::new(2, 4),
                ),
                "boom",
            )],
            git_changes: vec![(1, MinimapGitChangeKind::Added), (5, MinimapGitChangeKind::Modified)],
            find_matches: vec![(2, true), (5, false)],
            selections: vec![(1, 3)],
            section_headers: None,
        };
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        render_minimap_extended(
            &layout,
            &buf,
            &sh,
            &markers,
            1,
            &state,
            &theme,
            Some(&font),
            &mut scene,
        );
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("Initialization")));
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("fn init")));
        assert!(scene.quads().len() >= 6);
    }

    #[test]
    fn test_minimap_precomputed_and_bounded_section_headers() {
        // Large 5,000-line file with a MARK header deep in the file
        let mut text = String::with_capacity(5000 * 24);
        for i in 0..5000 {
            if i == 4500 {
                text.push_str("// MARK: - Deep Section\n");
            } else {
                text.push_str("let v = 42;\n");
            }
        }
        let buf = PieceTable::from_str(&text);
        let state = MinimapState {
            enabled: true,
            show_section_headers: true,
            ..MinimapState::default()
        };
        let rect = Rect::from_xywh(700.0, 0.0, 84.0, 400.0);
        let layout = MinimapLayout::compute(rect, buf.line_count(), 0.0, 400.0, 20.0);
        let sh = Mutex::new(None);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Precomputed headers render the exact deep header with zero per-frame full-file scan
        let precomputed = scan_section_headers(&buf);
        assert_eq!(precomputed.len(), 1);
        assert_eq!(precomputed[0].line, 4500);
        let markers_cached = MinimapMarkers {
            section_headers: Some(precomputed),
            ..MinimapMarkers::default()
        };
        let mut scene_cached = Scene::new();
        render_minimap_extended(
            &layout,
            &buf,
            &sh,
            &markers_cached,
            0,
            &state,
            &theme,
            Some(&font),
            &mut scene_cached,
        );
        assert!(scene_cached
            .glyph_runs()
            .iter()
            .any(|r| r.text == "Deep Section"));

        // Without precomputed headers, rendering stays strictly O(minimap_height) bounded & safe
        let markers_none = MinimapMarkers::default();
        let mut scene_bounded = Scene::new();
        render_minimap_extended(
            &layout,
            &buf,
            &sh,
            &markers_none,
            0,
            &state,
            &theme,
            Some(&font),
            &mut scene_bounded,
        );
        assert!(!scene_bounded.quads().is_empty());
    }
}
