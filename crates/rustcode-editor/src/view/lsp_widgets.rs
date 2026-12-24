//! Advanced LSP editor widgets: Rich Markdown Hover, Signature Help (with overload cycling),
//! Inlay Hints (non-overlapping line layout metrics), ViewZone CodeLens (above target lines),
//! Document Links, Editable inline ViewZone Peek View, and TextInputState Inline Rename with
//! error banner display.

#![forbid(unsafe_code)]

use crate::cursor::{CursorState, Position, Range, Selection};
use crate::find_replace::FindInputState;
use crate::model::piece_table::PieceTable;
use crate::model::undo_redo::{TextEdit, UndoRedoStack};
use crate::model::{byte_offset_to_utf16_col, utf16_col_to_byte_offset};
use crate::syntax::GrammarRegistry;
use parking_lot::Mutex;
use rustcode_platform::render::{
    measure_label_width, measure_markdown, push_label_glyph_runs, render_markdown, Edges,
    FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent, MarkdownRenderOptions,
    MarkdownRenderResult, MarkdownSurfaceState, MouseButton, Point, Quad, Rect, Rgba, Scene,
    Shadow, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Rich Markdown Hover Popover
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownSpan {
    Plain(String),
    Bold(String),
    Italic(String),
    InlineCode(String),
    Link { label: String, url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading { level: u8, spans: Vec<MarkdownSpan> },
    Paragraph(Vec<MarkdownSpan>),
    CodeBlock { lang: Option<String>, code: String },
    ListItem(Vec<MarkdownSpan>),
    HorizontalRule,
}

fn parse_inline_markdown(text: &str) -> Vec<MarkdownSpan> {
    let mut spans = Vec::new();
    let mut rest = text;
    let mut plain_buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<MarkdownSpan>| {
        if !buf.is_empty() {
            out.push(MarkdownSpan::Plain(std::mem::take(buf)));
        }
    };

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end_idx) = after.find('`') {
                flush_plain(&mut plain_buf, &mut spans);
                spans.push(MarkdownSpan::InlineCode(after[..end_idx].to_string()));
                rest = &after[end_idx + 1..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end_idx) = after.find("**") {
                flush_plain(&mut plain_buf, &mut spans);
                spans.push(MarkdownSpan::Bold(after[..end_idx].to_string()));
                rest = &after[end_idx + 2..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('*') {
            if let Some(end_idx) = after.find('*') {
                if end_idx > 0 {
                    flush_plain(&mut plain_buf, &mut spans);
                    spans.push(MarkdownSpan::Italic(after[..end_idx].to_string()));
                    rest = &after[end_idx + 1..];
                    continue;
                }
            }
        }
        if let Some(after) = rest.strip_prefix('[') {
            if let Some(close_bracket) = after.find("](") {
                let label = &after[..close_bracket];
                let after_paren = &after[close_bracket + 2..];
                if let Some(close_paren) = after_paren.find(')') {
                    let url = &after_paren[..close_paren];
                    flush_plain(&mut plain_buf, &mut spans);
                    spans.push(MarkdownSpan::Link {
                        label: label.to_string(),
                        url: url.to_string(),
                    });
                    rest = &after_paren[close_paren + 1..];
                    continue;
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            plain_buf.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    flush_plain(&mut plain_buf, &mut spans);
    spans
}

pub fn parse_markdown_hover(markdown: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut in_code = false;
    let mut code_lang: Option<String> = None;
    let mut code_lines: Vec<String> = Vec::new();

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            if in_code {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang: code_lang.take(),
                    code: code_lines.join("\n"),
                });
                code_lines.clear();
                in_code = false;
            } else {
                let lang_trimmed = fence.trim();
                code_lang = (!lang_trimmed.is_empty()).then(|| lang_trimmed.to_string());
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_lines.push(raw_line.to_string());
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            blocks.push(MarkdownBlock::HorizontalRule);
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            blocks.push(MarkdownBlock::Heading {
                level: 3,
                spans: parse_inline_markdown(h),
            });
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("## ") {
            blocks.push(MarkdownBlock::Heading {
                level: 2,
                spans: parse_inline_markdown(h),
            });
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("# ") {
            blocks.push(MarkdownBlock::Heading {
                level: 1,
                spans: parse_inline_markdown(h),
            });
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(MarkdownBlock::ListItem(parse_inline_markdown(item)));
            continue;
        }
        blocks.push(MarkdownBlock::Paragraph(parse_inline_markdown(trimmed)));
    }

    if in_code && !code_lines.is_empty() {
        blocks.push(MarkdownBlock::CodeBlock {
            lang: code_lang,
            code: code_lines.join("\n"),
        });
    }

    blocks
}

#[allow(clippy::too_many_arguments)]
pub fn render_markdown_hover_popover(
    markdown: &str,
    anchor_pos: Position,
    scroll_left: f32,
    scroll_top: f32,
    gutter_w: f32,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    registry: &GrammarRegistry,
    color_theme: &ColorTheme,
    scene: &mut Scene,
) {
    render_markdown_hover_popover_on_line(
        markdown,
        anchor_pos,
        None,
        scroll_left,
        scroll_top,
        gutter_w,
        bounds,
        theme,
        font,
        registry,
        color_theme,
        4,
        scene,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn render_markdown_hover_popover_on_line(
    markdown: &str,
    anchor_pos: Position,
    anchor_line: Option<&str>,
    scroll_left: f32,
    scroll_top: f32,
    gutter_w: f32,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    _registry: &GrammarRegistry,
    color_theme: &ColorTheme,
    tab_size: usize,
    scene: &mut Scene,
) {
    let mut scratch = MarkdownSurfaceState::default();
    let _ = render_markdown_hover_popover_interactive(
        markdown,
        anchor_pos,
        anchor_line,
        scroll_left,
        scroll_top,
        gutter_w,
        bounds,
        theme,
        font,
        color_theme,
        tab_size,
        None,
        &mut scratch,
        scene,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn render_markdown_hover_popover_interactive(
    markdown: &str,
    anchor_pos: Position,
    anchor_line: Option<&str>,
    scroll_left: f32,
    scroll_top: f32,
    gutter_w: f32,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    color_theme: &ColorTheme,
    tab_size: usize,
    base_dir: Option<&std::path::Path>,
    surface_state: &mut MarkdownSurfaceState,
    scene: &mut Scene,
) -> Option<(Rect, MarkdownRenderResult)> {
    if markdown.trim().is_empty() || !bounds.is_finite_positive() || !font.is_finite() {
        return None;
    }

    let max_card_w = (bounds.width() - 24.0).clamp(160.0, 560.0);
    let longest_line_w = markdown
        .lines()
        .map(|l| measure_label_width(l, font, font.font_size))
        .fold(0.0_f32, f32::max);
    let card_w = (longest_line_w + 36.0).clamp(200.0, max_card_w);

    let measure_opts = MarkdownRenderOptions {
        scroll_top: 0.0,
        padding: 10.0,
        scale_factor: 1.0,
        base_dir,
        color_theme: Some(color_theme),
        monospace_font: Some(font),
        hovered_point: surface_state.hovered_point,
        default_foreground: Some(theme.interactive.hover_widget_fg),
        draw_scrollbar: true,
        clip_to_bounds: true,
        remote_images: None,
    };
    let content_h = measure_markdown(markdown, card_w, theme, font, &measure_opts);
    if content_h <= 0.0 {
        return None;
    }

    let max_card_h = ((bounds.height() - 16.0).min(340.0)).max(font.line_height + 24.0);
    let card_h = content_h.clamp(font.line_height + 20.0, max_card_h);

    let anchor_col_x = match anchor_line {
        Some(line) => font.line_utf16_col_x(line, anchor_pos.column, tab_size),
        None => anchor_pos.column as f32 * font.char_width,
    };
    let anchor_x = bounds.min_x() + gutter_w + 8.0 + anchor_col_x - scroll_left * font.char_width;
    let anchor_y = bounds.min_y() + (anchor_pos.line as f32 - scroll_top + 1.0) * font.line_height;
    let card_x = anchor_x.clamp(
        bounds.min_x() + 4.0,
        (bounds.max_x() - card_w - 4.0).max(bounds.min_x() + 4.0),
    );
    let card_y = if anchor_y + card_h <= bounds.max_y() - 4.0 {
        anchor_y
    } else {
        (anchor_y - card_h - font.line_height).max(bounds.min_y() + 4.0)
    };
    let card_rect = Rect::from_xywh(card_x, card_y, card_w, card_h);
    if !card_rect.is_finite_positive() {
        return None;
    }

    scene.push_rounded_shadow(
        Shadow {
            bounds: card_rect,
            offset: Point::new(0.0, 4.0),
            blur: 10.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        }
        .with_corner_radius(4.0),
    );
    scene.push_finite_quad(
        Quad::new(card_rect)
            .with_background(theme.widgets.hover_bg)
            .with_border_edges(theme.widgets.hover_border, Edges::all(1.0))
            .with_corner_radius(4.0),
    );

    let render_opts = MarkdownRenderOptions {
        scroll_top: surface_state.scroll_top,
        padding: 10.0,
        scale_factor: 1.0,
        base_dir,
        color_theme: Some(color_theme),
        monospace_font: Some(font),
        hovered_point: surface_state.hovered_point,
        default_foreground: Some(theme.interactive.hover_widget_fg),
        draw_scrollbar: content_h > card_h,
        clip_to_bounds: true,
        remote_images: None,
    };
    let result = render_markdown(markdown, card_rect, theme, font, &render_opts, scene);
    surface_state.record_render(card_rect, result.clone());
    Some((card_rect, result))
}

// ---------------------------------------------------------------------------
// Signature Help Popover (`Ctrl+Shift+Space`) with Overload Cycling
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureParamInfo {
    pub label: String,
    pub label_offsets: Option<(usize, usize)>,
    pub documentation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureEntry {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<SignatureParamInfo>,
    pub active_parameter: Option<usize>,
}

pub struct SignatureHelpWidget {
    pub is_visible: bool,
    pub signatures: Vec<SignatureEntry>,
    pub active_signature: usize,
    pub active_parameter: usize,
    pub trigger_position: Position,
    pub last_bounds: Mutex<Option<Rect>>,
    prev_arrow_bounds: Mutex<Option<Rect>>,
    next_arrow_bounds: Mutex<Option<Rect>>,
}

impl Default for SignatureHelpWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl SignatureHelpWidget {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            signatures: Vec::new(),
            active_signature: 0,
            active_parameter: 0,
            trigger_position: Position::new(0, 0),
            last_bounds: Mutex::new(None),
            prev_arrow_bounds: Mutex::new(None),
            next_arrow_bounds: Mutex::new(None),
        }
    }

    pub fn show(
        &mut self,
        signatures: Vec<SignatureEntry>,
        active_signature: usize,
        active_parameter: usize,
        pos: Position,
    ) {
        if signatures.is_empty() {
            self.hide();
            return;
        }
        self.signatures = signatures;
        self.active_signature = active_signature.min(self.signatures.len() - 1);
        self.active_parameter = active_parameter;
        self.trigger_position = pos;
        self.is_visible = true;
    }

    pub fn hide(&mut self) {
        self.is_visible = false;
        self.signatures.clear();
        self.active_signature = 0;
        self.active_parameter = 0;
        *self.last_bounds.lock() = None;
        *self.prev_arrow_bounds.lock() = None;
        *self.next_arrow_bounds.lock() = None;
    }

    pub fn next_signature(&mut self) {
        if !self.signatures.is_empty() {
            self.active_signature = (self.active_signature + 1) % self.signatures.len();
        }
    }

    pub fn prev_signature(&mut self) {
        if !self.signatures.is_empty() {
            self.active_signature = if self.active_signature == 0 {
                self.signatures.len() - 1
            } else {
                self.active_signature - 1
            };
        }
    }

    pub fn set_active_parameter(&mut self, param_idx: usize) {
        self.active_parameter = param_idx;
    }

    pub fn active_entry(&self) -> Option<&SignatureEntry> {
        self.signatures.get(self.active_signature)
    }

    /// Returns the effective active parameter index for the currently selected overload.
    pub fn effective_active_parameter(&self) -> Option<usize> {
        let entry = self.active_entry()?;
        if entry.parameters.is_empty() {
            return None;
        }
        let idx = entry.active_parameter.unwrap_or(self.active_parameter);
        Some(idx.min(entry.parameters.len() - 1))
    }

    /// Handles keyboard overload cycling (`Up`/`Down`/`PageUp`/`PageDown`) and `Escape`.
    /// Returns `true` when the key was consumed.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        if !self.is_visible {
            return false;
        }
        match key.key {
            KeyCode::Escape => {
                self.hide();
                true
            }
            KeyCode::ArrowDown | KeyCode::PageDown if self.signatures.len() > 1 => {
                self.next_signature();
                true
            }
            KeyCode::ArrowUp | KeyCode::PageUp if self.signatures.len() > 1 => {
                self.prev_signature();
                true
            }
            _ => false,
        }
    }

    /// Handles keyboard and mouse clicks on the overload pager arrows (`▲` / `▼`).
    pub fn handle_event(&mut self, event: &InputEvent) -> bool {
        if !self.is_visible {
            return false;
        }
        match event {
            InputEvent::KeyDown(key) => self.handle_key(key),
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if (*self.prev_arrow_bounds.lock()).is_some_and(|r| r.contains(mouse.position)) {
                    self.prev_signature();
                    return true;
                }
                if (*self.next_arrow_bounds.lock()).is_some_and(|r| r.contains(mouse.position)) {
                    self.next_signature();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn render(
        &self,
        cursor_anchor: Point,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible
            || !editor_bounds.is_finite_positive()
            || !font.is_finite()
            || !cursor_anchor.x.is_finite()
            || !cursor_anchor.y.is_finite()
        {
            return;
        }
        let Some(entry) = self.active_entry() else {
            return;
        };

        let active_param_idx = entry.active_parameter.unwrap_or(self.active_parameter);
        let active_param = entry.parameters.get(active_param_idx);

        let count_prefix = if self.signatures.len() > 1 {
            format!("▲ {}/{} ▼ ", self.active_signature + 1, self.signatures.len())
        } else {
            String::new()
        };

        let doc_text = active_param
            .and_then(|p| p.documentation.as_deref())
            .or(entry.documentation.as_deref())
            .unwrap_or("");

        let count_font_size = font.font_size * 0.9;
        let sig_line_w = font.text_width_sized(&count_prefix, count_font_size)
            + font.text_width(&entry.label);
        let doc_w_est = font.text_width_sized(doc_text, count_font_size);
        let max_w = (editor_bounds.width() - 24.0).max(160.0);
        let box_w = (sig_line_w.max(doc_w_est) + 24.0).clamp(180.0, max_w);
        let box_h = if doc_text.is_empty() {
            font.line_height + 12.0
        } else {
            font.line_height * 2.0 + 18.0
        };

        let box_x = cursor_anchor.x.clamp(
            editor_bounds.min_x() + 4.0,
            (editor_bounds.max_x() - box_w - 4.0).max(editor_bounds.min_x() + 4.0),
        );
        let above_y = cursor_anchor.y - box_h - 4.0;
        let box_y = if above_y >= editor_bounds.min_y() + 4.0 {
            above_y
        } else {
            (cursor_anchor.y + font.line_height + 4.0)
                .min((editor_bounds.max_y() - box_h - 4.0).max(editor_bounds.min_y()))
        };
        let rect = Rect::from_xywh(box_x, box_y, box_w, box_h);
        if !rect.is_finite_positive() {
            return;
        }
        *self.last_bounds.lock() = Some(rect);

        scene.push_finite_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 3.0),
            blur: 8.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.widgets.hover_bg)
                .with_border_edges(theme.widgets.hover_border, Edges::all(1.0))
                .with_corner_radius(4.0),
        );

        let mut x = box_x + 8.0;
        let y = box_y + 6.0;
        if !count_prefix.is_empty() {
            let count_size = font.font_size * 0.9;
            let pw = font.text_width_sized(&count_prefix, count_size);
            let arrow_w = (pw * 0.33).max(12.0);
            *self.prev_arrow_bounds.lock() =
                Some(Rect::from_xywh(x, y, arrow_w, font.line_height));
            *self.next_arrow_bounds.lock() = Some(Rect::from_xywh(
                x + pw - arrow_w,
                y,
                arrow_w,
                font.line_height,
            ));
            scene.push_finite_text(
                GlyphRun::new(
                    count_prefix,
                    Point::new(x, y),
                    Rect::from_xywh(x, y, pw, font.line_height),
                    theme.editor_line_number,
                    count_size,
                )
                .with_font_metrics(font),
            );
            x += pw;
        } else {
            *self.prev_arrow_bounds.lock() = None;
            *self.next_arrow_bounds.lock() = None;
        }

        // UTF-16-safe active parameter highlight span per LSP ParameterInformation.label offsets
        let highlight_span: Option<(usize, usize)> = active_param.and_then(|p| {
            if let Some((s, e)) = p.label_offsets {
                let b_start = utf16_col_to_byte_offset(&entry.label, s);
                let b_end = utf16_col_to_byte_offset(&entry.label, e);
                (b_start < b_end && b_end <= entry.label.len()).then_some((b_start, b_end))
            } else {
                entry
                    .label
                    .find(&p.label)
                    .map(|start| (start, start + p.label.len()))
            }
        });

        if let Some((hs, he)) = highlight_span {
            let pre = &entry.label[..hs];
            let mid = &entry.label[hs..he];
            let post = &entry.label[he..];
            if !pre.is_empty() {
                let w = font.text_width(pre);
                scene.push_finite_text(
                    GlyphRun::new(
                        pre.to_string(),
                        Point::new(x, y),
                        Rect::from_xywh(x, y, w, font.line_height),
                        theme.editor_foreground,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
                x += w;
            }
            let mw = font.measure_styled_text(mid, &font.font_family, font.font_size, true, false);
            scene.push_finite_text(
                GlyphRun::new(
                    mid.to_string(),
                    Point::new(x, y),
                    Rect::from_xywh(x, y, mw, font.line_height),
                    Rgba::new(0.32, 0.76, 1.0, 1.0),
                    font.font_size,
                )
                .with_font_metrics(font)
                .with_style(true, false, true),
            );
            x += mw;
            if !post.is_empty() {
                let w = font.text_width(post);
                scene.push_finite_text(
                    GlyphRun::new(
                        post.to_string(),
                        Point::new(x, y),
                        Rect::from_xywh(x, y, w, font.line_height),
                        theme.editor_foreground,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
        } else {
            let w = font.text_width(&entry.label);
            scene.push_finite_text(
                GlyphRun::new(
                    entry.label.clone(),
                    Point::new(x, y),
                    Rect::from_xywh(x, y, w, font.line_height),
                    theme.editor_foreground,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
        }

        if !doc_text.is_empty() {
            let doc_y = y + font.line_height + 4.0;
            let doc_size = font.font_size * 0.9;
            let dw = font
                .text_width_sized(doc_text, doc_size)
                .min((box_w - 16.0).max(20.0));
            scene.push_finite_text(
                GlyphRun::new(
                    doc_text.to_string(),
                    Point::new(box_x + 8.0, doc_y),
                    Rect::from_xywh(box_x + 8.0, doc_y, dw, font.line_height),
                    Rgba::new(0.75, 0.78, 0.82, 1.0),
                    doc_size,
                )
                .with_font_metrics(font),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Inline Annotations: Non-Overlapping Inlay Hints Layout, ViewZone CodeLens, Document Links
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorInlayHint {
    pub position: Position,
    pub label: String,
    pub is_type: bool,
    pub padding_left: bool,
    pub padding_right: bool,
    pub tooltip: Option<String>,
    /// Set for a colour decorator: the small box VS Code draws before a colour value
    /// (`editor.colorDecorators`), as RGBA bytes, in place of a text badge.
    pub color_swatch: Option<[u8; 4]>,
}

impl EditorInlayHint {
    /// A colour decorator box placed before the colour at `position`.
    pub fn color_swatch(position: Position, rgba: [u8; 4]) -> Self {
        Self {
            position,
            label: COLOR_SWATCH_LABEL.to_string(),
            is_type: false,
            padding_left: false,
            padding_right: false,
            tooltip: None,
            color_swatch: Some(rgba),
        }
    }
}

/// Placeholder label so colour boxes take part in inlay layout; never drawn as text.
const COLOR_SWATCH_LABEL: &str = "\u{25A0}";

/// Draw a colour decorator box (0.8em square with a thin border, as in VS Code) inside
/// the badge `rect`.
pub(crate) fn push_color_swatch(
    scene: &mut Scene,
    rect: Rect,
    rgba: [u8; 4],
    font_size: f32,
    editor_background: Rgba,
) {
    let side = (font_size * 0.8).max(4.0).min(rect.height());
    let x = rect.min_x() + (rect.width() - side) / 2.0;
    let y = rect.min_y() + (rect.height() - side) / 2.0;
    let fill = Rgba::new(
        f32::from(rgba[0]) / 255.0,
        f32::from(rgba[1]) / 255.0,
        f32::from(rgba[2]) / 255.0,
        f32::from(rgba[3]) / 255.0,
    );
    let luminance =
        0.299 * editor_background.r + 0.587 * editor_background.g + 0.114 * editor_background.b;
    let border = if luminance < 0.5 {
        Rgba::new(0.933, 0.933, 0.933, 1.0)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 1.0)
    };
    let swatch = Rect::from_xywh(x, y, side, side);
    if swatch.is_finite_positive() {
        scene.push_finite_quad(
            Quad::new(swatch)
                .with_background(fill)
                .with_border(border, (font_size * 0.1).clamp(1.0, 2.0)),
        );
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorCodeLens {
    pub line: usize,
    pub title: String,
    pub command: Option<String>,
    pub arguments: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorDocumentLink {
    pub range: Range,
    pub target: String,
    pub tooltip: Option<String>,
}

/// Segment inside a line laid out with inline Inlay Hints (zero code overlap!).
#[derive(Debug, Clone, PartialEq)]
pub enum InlayLineSegment {
    /// Contiguous code text slice positioned at `x` (relative to line origin).
    Text {
        byte_start: usize,
        byte_end: usize,
        utf16_start: usize,
        utf16_end: usize,
        x: f32,
        width: f32,
    },
    /// Injected inlay hint badge occupying `[x, x + total_width)` and shifting subsequent text right.
    Hint {
        hint_index: usize,
        utf16_column: usize,
        x: f32,
        badge_x: f32,
        badge_width: f32,
        total_width: f32,
    },
}

/// Non-overlapping line layout metrics shifting code columns smoothly around injected Inlay Hints.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InlayLineLayout {
    pub line: usize,
    pub segments: Vec<InlayLineSegment>,
    pub total_width: f32,
}

impl InlayLineLayout {
    /// Computes exact non-overlapping text and hint segments for `line_idx`.
    pub fn compute(
        line_idx: usize,
        line_content: &str,
        inlay_hints: &[EditorInlayHint],
        font: &FontMetrics,
        tab_size: usize,
    ) -> Self {
        let mut line_hints: Vec<(usize, &EditorInlayHint)> = inlay_hints
            .iter()
            .enumerate()
            .filter(|(_, h)| h.position.line == line_idx && !h.label.is_empty())
            .collect();
        line_hints.sort_by_key(|(idx, h)| (h.position.column, *idx));

        let line_utf16_len = line_content.encode_utf16().count();
        let badge_font_size = font.font_size * 0.85;
        let mut segments = Vec::with_capacity(line_hints.len() * 2 + 1);
        let mut cur_utf16 = 0usize;
        let mut cur_byte = 0usize;
        let mut cur_x = 0.0_f32;

        for (hint_idx, hint) in line_hints {
            let requested_utf16 = hint.position.column.min(line_utf16_len);
            let target_byte = utf16_col_to_byte_offset(line_content, requested_utf16);
            let target_utf16 = byte_offset_to_utf16_col(line_content, target_byte);
            if target_byte > cur_byte {
                let slice = &line_content[cur_byte..target_byte];
                let seg_w = font.line_full_width(slice, tab_size);
                segments.push(InlayLineSegment::Text {
                    byte_start: cur_byte,
                    byte_end: target_byte,
                    utf16_start: cur_utf16,
                    utf16_end: target_utf16,
                    x: cur_x,
                    width: seg_w,
                });
                cur_x += seg_w;
                cur_utf16 = target_utf16;
                cur_byte = target_byte;
            }

            let pad_l = if hint.padding_left { 4.0 } else { 1.0 };
            let pad_r = if hint.padding_right { 4.0 } else { 1.0 };
            let badge_w = if hint.color_swatch.is_some() {
                // 0.8em box with 0.2em margins either side.
                font.font_size * 1.2
            } else {
                measure_label_width(&hint.label, font, badge_font_size) + 6.0
            };
            let total_w = pad_l + badge_w + pad_r;
            segments.push(InlayLineSegment::Hint {
                hint_index: hint_idx,
                utf16_column: target_utf16,
                x: cur_x,
                badge_x: cur_x + pad_l,
                badge_width: badge_w,
                total_width: total_w,
            });
            cur_x += total_w;
        }

        if cur_byte < line_content.len() || segments.is_empty() {
            let tail = &line_content[cur_byte..];
            let seg_w = font.line_full_width(tail, tab_size);
            segments.push(InlayLineSegment::Text {
                byte_start: cur_byte,
                byte_end: line_content.len(),
                utf16_start: cur_utf16,
                utf16_end: line_utf16_len,
                x: cur_x,
                width: seg_w,
            });
            cur_x += seg_w;
        }

        Self {
            line: line_idx,
            segments,
            total_width: cur_x,
        }
    }

    /// Maps a UTF-16 buffer column to its shifted visual X offset (relative to line origin).
    pub fn utf16_col_to_x(
        &self,
        line_content: &str,
        utf16_col: usize,
        font: &FontMetrics,
        tab_size: usize,
    ) -> f32 {
        for seg in &self.segments {
            if let InlayLineSegment::Text {
                byte_start,
                byte_end,
                utf16_start,
                utf16_end,
                x,
                ..
            } = *seg
            {
                if utf16_col >= utf16_start && utf16_col <= utf16_end {
                    let slice = &line_content[byte_start..byte_end];
                    return x + font.line_utf16_col_x(slice, utf16_col - utf16_start, tab_size);
                }
            }
        }
        self.total_width
    }

    /// Maps a visual X coordinate (relative to line origin) back to the nearest UTF-16 column.
    pub fn x_to_utf16_col(
        &self,
        line_content: &str,
        rel_x: f32,
        font: &FontMetrics,
        tab_size: usize,
    ) -> usize {
        if rel_x <= 0.0 {
            return 0;
        }
        for seg in &self.segments {
            match *seg {
                InlayLineSegment::Text {
                    byte_start,
                    byte_end,
                    utf16_start,
                    utf16_end,
                    x,
                    width,
                } => {
                    if rel_x <= x + width {
                        let slice = &line_content[byte_start..byte_end];
                        let local_x = (rel_x - x).max(0.0);
                        let mut best_col = 0usize;
                        let mut best_dist = local_x;
                        let mut cur_u16 = 0usize;
                        for ch in slice.chars() {
                            cur_u16 += ch.len_utf16();
                            let cx = font.line_utf16_col_x(slice, cur_u16, tab_size);
                            let dist = (cx - local_x).abs();
                            if dist < best_dist {
                                best_dist = dist;
                                best_col = cur_u16;
                            }
                        }
                        return (utf16_start + best_col).min(utf16_end);
                    }
                }
                InlayLineSegment::Hint {
                    utf16_column,
                    x,
                    total_width,
                    ..
                } => {
                    if rel_x <= x + total_width {
                        return utf16_column;
                    }
                }
            }
        }
        line_content.encode_utf16().count()
    }
}

/// Renders a full line of code interleaved with its non-overlapping Inlay Hints.
#[allow(clippy::too_many_arguments)]
pub fn render_line_with_inlay_hints(
    layout: &InlayLineLayout,
    line_content: &str,
    line_y: f32,
    text_area_x: f32,
    scroll_left: f32,
    code_clip_rect: Rect,
    inlay_hints: &[EditorInlayHint],
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let line_origin_x = text_area_x - scroll_left * font.char_width;
    let badge_font_size = font.font_size * 0.85;

    for seg in &layout.segments {
        match *seg {
            InlayLineSegment::Text {
                byte_start,
                byte_end,
                x,
                width,
                ..
            } => {
                if byte_end <= byte_start || width <= 0.0 {
                    continue;
                }
                let rx = line_origin_x + x;
                let rect = Rect::from_xywh(rx, line_y, width, font.line_height);
                if rect.max_x() >= code_clip_rect.min_x()
                    && rect.min_x() <= code_clip_rect.max_x()
                    && rect.is_finite_positive()
                {
                    scene.push_finite_text(
                        GlyphRun::new(
                            line_content[byte_start..byte_end].to_string(),
                            Point::new(rx, line_y),
                            rect,
                            theme.editor_foreground,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
            InlayLineSegment::Hint {
                hint_index,
                badge_x,
                badge_width,
                ..
            } => {
                let Some(hint) = inlay_hints.get(hint_index) else {
                    continue;
                };
                let hx = line_origin_x + badge_x;
                let rect = Rect::from_xywh(
                    hx,
                    line_y + 1.0,
                    badge_width,
                    (font.line_height - 2.0).max(4.0),
                );
                if rect.max_x() >= code_clip_rect.min_x()
                    && rect.min_x() <= code_clip_rect.max_x()
                    && rect.is_finite_positive()
                {
                    if let Some(rgba) = hint.color_swatch {
                        push_color_swatch(scene, rect, rgba, font.font_size, theme.editor_background);
                        continue;
                    }
                    let (bg, fg) = if hint.is_type {
                        (
                            theme.editor_extra.inlay_hint_type_bg,
                            theme.editor_extra.inlay_hint_type_fg,
                        )
                    } else {
                        (
                            theme.editor_extra.inlay_hint_parameter_bg,
                            theme.editor_extra.inlay_hint_parameter_fg,
                        )
                    };
                    scene.push_finite_quad(
                        Quad::new(rect).with_background(bg).with_corner_radius(3.0),
                    );
                    let _ = push_label_glyph_runs(
                        scene,
                        &hint.label,
                        Point::new(hx + 3.0, line_y + 1.0),
                        rect,
                        font,
                        badge_font_size,
                        fg,
                        false,
                        false,
                        false,
                    );
                }
            }
        }
    }
}

/// ViewZone reserved ABOVE a target code line for rendering CodeLens actions without overlapping code.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeLensViewZone {
    pub target_line: usize,
    pub height: f32,
    pub lens_indices: Vec<usize>,
}

/// Rendered clickable rect for a single CodeLens inside its ViewZone above `target_line`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeLensPlacement {
    pub lens_index: usize,
    pub rect: Rect,
}

/// Computes sorted ViewZones (one per line having at least one CodeLens) to be placed ABOVE lines.
pub fn compute_codelens_view_zones(
    code_lenses: &[EditorCodeLens],
    font: &FontMetrics,
) -> Vec<CodeLensViewZone> {
    if code_lenses.is_empty() || !font.is_finite() {
        return Vec::new();
    }
    let zone_h = (font.line_height * 0.9).max(14.0);
    let mut by_line: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, lens) in code_lenses.iter().enumerate() {
        by_line.entry(lens.line).or_default().push(idx);
    }
    by_line
        .into_iter()
        .map(|(target_line, lens_indices)| CodeLensViewZone {
            target_line,
            height: zone_h,
            lens_indices,
        })
        .collect()
}

/// Total vertical pixel offset introduced by CodeLens ViewZones positioned ABOVE `line_idx`
/// (including `line_idx`'s own above-line zone so `line_idx`'s code renders below its lenses).
pub fn codelens_vertical_offset_for_line(zones: &[CodeLensViewZone], line_idx: usize) -> f32 {
    zones
        .iter()
        .take_while(|z| z.target_line <= line_idx)
        .map(|z| z.height)
        .sum()
}

/// Renders CodeLens items inside a ViewZone strictly ABOVE `target_line` (aligned to `indent_x`),
/// returning exact hit-test rects for each rendered lens.
#[allow(clippy::too_many_arguments)]
pub fn render_codelens_view_zone_above_line(
    line_idx: usize,
    zone_top_y: f32,
    zone_height: f32,
    indent_x: f32,
    code_clip_rect: Rect,
    code_lenses: &[EditorCodeLens],
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) -> Vec<CodeLensPlacement> {
    if !font.is_finite() || !zone_top_y.is_finite() || zone_height <= 0.0 {
        return Vec::new();
    }
    let badge_font_size = (font.font_size * 0.85).max(9.0);
    let sep_w = measure_label_width(" | ", font, badge_font_size);
    let mut placements = Vec::new();
    let mut lx = indent_x;
    let mut first = true;

    for (idx, lens) in code_lenses.iter().enumerate() {
        if lens.line != line_idx {
            continue;
        }
        if !first {
            let sep_rect = Rect::from_xywh(lx, zone_top_y, sep_w, zone_height);
            if sep_rect.is_finite_positive() {
                let _ = push_label_glyph_runs(
                    scene,
                    " | ",
                    Point::new(lx, zone_top_y + 1.0),
                    sep_rect,
                    font,
                    badge_font_size,
                    theme.editor_extra.codelens_fg.with_alpha(0.6),
                    false,
                    false,
                    false,
                );
            }
            lx += sep_w;
        }
        first = false;

        let lw = measure_label_width(&lens.title, font, badge_font_size);
        let rect = Rect::from_xywh(lx, zone_top_y, lw.max(4.0), zone_height);
        if rect.is_finite_positive()
            && rect.max_x() >= code_clip_rect.min_x()
            && rect.min_x() <= code_clip_rect.max_x()
        {
            let _ = push_label_glyph_runs(
                scene,
                &lens.title,
                Point::new(lx, zone_top_y + 1.0),
                rect,
                font,
                badge_font_size,
                theme.editor_extra.codelens_fg,
                false,
                false,
                false,
            );
            placements.push(CodeLensPlacement {
                lens_index: idx,
                rect,
            });
        }
        lx += lw;
    }

    placements
}

/// Hit-tests a click against CodeLens items rendered in the ViewZone above `line_idx`.
#[allow(clippy::too_many_arguments)]
pub fn hit_test_codelens_above_line<'a>(
    point: Point,
    line_idx: usize,
    zone_top_y: f32,
    zone_height: f32,
    indent_x: f32,
    code_lenses: &'a [EditorCodeLens],
    font: &FontMetrics,
) -> Option<&'a EditorCodeLens> {
    if !point.x.is_finite()
        || !point.y.is_finite()
        || point.y < zone_top_y
        || point.y > zone_top_y + zone_height
    {
        return None;
    }
    let badge_font_size = (font.font_size * 0.85).max(9.0);
    let sep_w = measure_label_width(" | ", font, badge_font_size);
    let mut lx = indent_x;
    let mut first = true;
    for lens in code_lenses.iter().filter(|l| l.line == line_idx) {
        if !first {
            lx += sep_w;
        }
        first = false;
        let lw = measure_label_width(&lens.title, font, badge_font_size);
        let rect = Rect::from_xywh(lx, zone_top_y, lw.max(4.0), zone_height);
        if rect.contains(point) {
            return Some(lens);
        }
        lx += lw;
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn render_inline_annotations(
    line_idx: usize,
    line_content: &str,
    line_y: f32,
    text_area_x: f32,
    scroll_left: f32,
    code_clip_rect: Rect,
    inlay_hints: &[EditorInlayHint],
    code_lenses: &[EditorCodeLens],
    document_links: &[EditorDocumentLink],
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let default_theme = WorkbenchThemeStyles::dark_default();
    render_inline_annotations_themed(
        line_idx,
        line_content,
        line_y,
        text_area_x,
        scroll_left,
        code_clip_rect,
        inlay_hints,
        code_lenses,
        document_links,
        &default_theme,
        font,
        scene,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn render_inline_annotations_themed(
    line_idx: usize,
    line_content: &str,
    line_y: f32,
    text_area_x: f32,
    scroll_left: f32,
    code_clip_rect: Rect,
    inlay_hints: &[EditorInlayHint],
    code_lenses: &[EditorCodeLens],
    document_links: &[EditorDocumentLink],
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let line_origin_x = text_area_x - scroll_left * font.char_width;
    let badge_font_size = font.font_size * 0.85;

    // 1. Inlay hints laid out via `InlayLineLayout` so multiple hints never overlap each other
    let inlay_layout = InlayLineLayout::compute(line_idx, line_content, inlay_hints, font, 4);
    for seg in &inlay_layout.segments {
        if let InlayLineSegment::Hint {
            hint_index,
            badge_x,
            badge_width,
            ..
        } = *seg
        {
            if let Some(hint) = inlay_hints.get(hint_index) {
                let hx = line_origin_x + badge_x;
                let rect = Rect::from_xywh(
                    hx,
                    line_y + 1.0,
                    badge_width,
                    (font.line_height - 2.0).max(4.0),
                );
                if rect.max_x() >= code_clip_rect.min_x()
                    && rect.min_x() <= code_clip_rect.max_x()
                    && rect.is_finite_positive()
                {
                    if let Some(rgba) = hint.color_swatch {
                        push_color_swatch(scene, rect, rgba, font.font_size, theme.editor_background);
                        continue;
                    }
                    let (bg, fg) = if hint.is_type {
                        (
                            theme.editor_extra.inlay_hint_type_bg,
                            theme.editor_extra.inlay_hint_type_fg,
                        )
                    } else {
                        (
                            theme.editor_extra.inlay_hint_parameter_bg,
                            theme.editor_extra.inlay_hint_parameter_fg,
                        )
                    };
                    scene.push_finite_quad(
                        Quad::new(rect).with_background(bg).with_corner_radius(3.0),
                    );
                    let _ = push_label_glyph_runs(
                        scene,
                        &hint.label,
                        Point::new(hx + 3.0, line_y + 1.0),
                        rect,
                        font,
                        badge_font_size,
                        fg,
                        false,
                        false,
                        false,
                    );
                }
            }
        }
    }

    // 2. CodeLens badges (inline fallback when rendered without ViewZone spacing)
    let lenses: Vec<&EditorCodeLens> = code_lenses.iter().filter(|l| l.line == line_idx).collect();
    if !lenses.is_empty() {
        let mut lx = line_origin_x + inlay_layout.total_width + 2.0 * font.char_width;
        for lens in lenses {
            let lw = measure_label_width(&lens.title, font, badge_font_size) + 8.0;
            let rect = Rect::from_xywh(lx, line_y + 1.0, lw, (font.line_height - 2.0).max(4.0));
            if rect.is_finite_positive() {
                let _ = push_label_glyph_runs(
                    scene,
                    &lens.title,
                    Point::new(lx + 4.0, line_y + 1.0),
                    rect,
                    font,
                    badge_font_size,
                    theme.editor_extra.codelens_fg,
                    false,
                    false,
                    false,
                );
            }
            lx += lw + 8.0;
        }
    }

    // 3. Document Links underline (respecting inlay-shifted columns)
    for link in document_links {
        if link.range.start.line != line_idx {
            continue;
        }
        let sx = inlay_layout.utf16_col_to_x(line_content, link.range.start.column, font, 4);
        let ex = inlay_layout
            .utf16_col_to_x(line_content, link.range.end.column, font, 4)
            .max(sx + font.char_width.max(4.0));
        let x = line_origin_x + sx;
        let w = (ex - sx).max(4.0);
        let ul_rect = Rect::from_xywh(x, line_y + font.line_height - 2.0, w, 1.0);
        if ul_rect.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(ul_rect).with_background(theme.editor_extra.link_active_fg),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn hit_test_codelens<'a>(
    point: Point,
    line_idx: usize,
    line_content: &str,
    line_y: f32,
    text_area_x: f32,
    scroll_left: f32,
    code_lenses: &'a [EditorCodeLens],
    font: &FontMetrics,
) -> Option<&'a EditorCodeLens> {
    if point.y < line_y || point.y > line_y + font.line_height {
        return None;
    }
    let line_w = font.line_full_width(line_content, 4);
    let badge_font_size = font.font_size * 0.85;
    let mut lx = text_area_x - scroll_left * font.char_width + line_w + 2.0 * font.char_width;
    for lens in code_lenses.iter().filter(|l| l.line == line_idx) {
        let lw = measure_label_width(&lens.title, font, badge_font_size) + 8.0;
        let rect = Rect::from_xywh(lx, line_y, lw, font.line_height);
        if rect.contains(point) {
            return Some(lens);
        }
        lx += lw + 8.0;
    }
    None
}

// ---------------------------------------------------------------------------
// Editable Inline ViewZone Peek View (`Alt+F12` / `Shift+F12`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeekKind {
    Definitions,
    References,
    Implementations,
    TypeDefinitions,
}

impl PeekKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Definitions => "Definitions",
            Self::References => "References",
            Self::Implementations => "Implementations",
            Self::TypeDefinitions => "Type Definitions",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeekLocationItem {
    pub uri: String,
    pub display_path: String,
    pub range: Range,
    pub preview_lines: Vec<(usize, String)>,
    pub preview_match_line: usize,
}

/// Edit snapshot produced when the user modifies code inside the embedded Peek View editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeekPreviewEdit {
    pub uri: String,
    pub start_line: usize,
    pub updated_lines: Vec<(usize, String)>,
    pub full_preview_text: String,
}

pub struct PeekViewWidget {
    pub is_visible: bool,
    pub kind: PeekKind,
    pub title: String,
    pub anchor_line: usize,
    pub items: Vec<PeekLocationItem>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub last_bounds: Mutex<Option<Rect>>,
    /// Whether the left preview buffer accepts live editing (default `true`).
    pub preview_editable: bool,
    /// Whether keyboard focus is currently inside the embedded preview editor (`false` = reference list).
    pub preview_focused: bool,
    /// `true` when the embedded preview buffer has unsaved edits for the selected item.
    pub preview_dirty: bool,
    preview_buffer: PieceTable,
    preview_cursor: CursorState,
    preview_undo: UndoRedoStack,
    preview_base_line: usize,
}

impl Default for PeekViewWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl PeekViewWidget {
    pub const HEADER_HEIGHT: f32 = 26.0;
    pub const ROW_HEIGHT: f32 = 22.0;

    pub fn new() -> Self {
        Self {
            is_visible: false,
            kind: PeekKind::References,
            title: String::new(),
            anchor_line: 0,
            items: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            last_bounds: Mutex::new(None),
            preview_editable: true,
            preview_focused: false,
            preview_dirty: false,
            preview_buffer: PieceTable::new(),
            preview_cursor: CursorState::new(),
            preview_undo: UndoRedoStack::new(),
            preview_base_line: 0,
        }
    }

    pub fn open(
        &mut self,
        kind: PeekKind,
        title: impl Into<String>,
        anchor_line: usize,
        items: Vec<PeekLocationItem>,
    ) {
        self.kind = kind;
        self.title = title.into();
        self.anchor_line = anchor_line;
        self.items = items;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.preview_focused = false;
        self.is_visible = !self.items.is_empty();
        self.load_selected_preview();
    }

    pub fn close(&mut self) {
        self.sync_preview_to_selected_item();
        self.is_visible = false;
        self.items.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.preview_focused = false;
        self.preview_dirty = false;
        self.preview_buffer = PieceTable::new();
        self.preview_cursor = CursorState::new();
        self.preview_undo = UndoRedoStack::new();
        *self.last_bounds.lock() = None;
    }

    pub fn select_next(&mut self) {
        if !self.items.is_empty() {
            self.sync_preview_to_selected_item();
            self.selected_index = (self.selected_index + 1) % self.items.len();
            self.load_selected_preview();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.items.is_empty() {
            self.sync_preview_to_selected_item();
            self.selected_index = if self.selected_index == 0 {
                self.items.len() - 1
            } else {
                self.selected_index - 1
            };
            self.load_selected_preview();
        }
    }

    pub fn selected_item(&self) -> Option<&PeekLocationItem> {
        self.items.get(self.selected_index)
    }

    /// Current text inside the embedded editable preview buffer.
    pub fn preview_text(&self) -> String {
        self.preview_buffer.to_string()
    }

    /// Current cursor position inside the embedded preview buffer (0-based relative line, UTF-16 col).
    pub fn preview_cursor_position(&self) -> Position {
        self.preview_cursor.primary().active
    }

    /// Focus or unfocus the embedded preview editor.
    pub fn set_preview_focused(&mut self, focused: bool) {
        self.preview_focused = focused && self.preview_editable;
    }

    /// Snapshot the current modified preview buffer as a `PeekPreviewEdit` when dirty.
    pub fn current_preview_edit(&mut self) -> Option<PeekPreviewEdit> {
        if !self.preview_dirty {
            return None;
        }
        self.sync_preview_to_selected_item();
        let item = self.items.get(self.selected_index)?;
        Some(PeekPreviewEdit {
            uri: item.uri.clone(),
            start_line: self.preview_base_line,
            updated_lines: item.preview_lines.clone(),
            full_preview_text: self.preview_buffer.to_string(),
        })
    }

    fn load_selected_preview(&mut self) {
        self.preview_dirty = false;
        self.preview_undo = UndoRedoStack::new();
        let Some(sel) = self.items.get(self.selected_index) else {
            self.preview_buffer = PieceTable::new();
            self.preview_cursor = CursorState::new();
            self.preview_base_line = 0;
            return;
        };
        self.preview_base_line = sel.preview_lines.first().map_or(sel.range.start.line, |&(l, _)| l);
        let text = sel
            .preview_lines
            .iter()
            .map(|(_, s)| s.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.preview_buffer = PieceTable::from_str(&text);
        let match_rel_line = sel
            .preview_lines
            .iter()
            .position(|&(l, _)| l == sel.preview_match_line)
            .unwrap_or(0);
        let line_len = self
            .preview_buffer
            .get_line_content(match_rel_line)
            .map_or(0, |l| l.encode_utf16().count());
        let col = sel.range.start.column.min(line_len);
        self.preview_cursor = CursorState::new();
        self.preview_cursor.set_primary(Position::new(match_rel_line, col));
    }

    fn sync_preview_to_selected_item(&mut self) {
        if !self.preview_dirty {
            return;
        }
        if let Some(item) = self.items.get_mut(self.selected_index) {
            let base = self.preview_base_line;
            let count = self.preview_buffer.line_count();
            let mut updated = Vec::with_capacity(count);
            for i in 0..count {
                updated.push((base + i, self.preview_buffer.get_line_content(i).unwrap_or_default()));
            }
            item.preview_lines = updated;
        }
    }

    /// Insert text into the embedded editable preview buffer.
    pub fn insert_preview_text(&mut self, text: &str) -> bool {
        if !self.is_visible || !self.preview_editable || text.is_empty() {
            return false;
        }
        let sel = self.preview_cursor.primary().to_range();
        let start = self.preview_buffer.position_to_offset(sel.start.line, sel.start.column);
        let end = self.preview_buffer.position_to_offset(sel.end.line, sel.end.column);
        if end > start {
            let deleted = self.preview_buffer.delete(start, end - start);
            self.preview_buffer.insert(start, text);
            self.preview_undo
                .push_edit(TextEdit::replace(start, &deleted, text));
        } else {
            self.preview_buffer.insert(start, text);
            self.preview_undo.push_edit(TextEdit::insert(start, text));
        }
        let new_off = (start + text.len()).min(self.preview_buffer.len());
        let (nl, nc) = self.preview_buffer.offset_to_position(new_off);
        self.preview_cursor.set_primary(Position::new(nl, nc));
        self.preview_dirty = true;
        self.sync_preview_to_selected_item();
        true
    }

    /// Undo the last edit in the embedded preview buffer.
    pub fn undo_preview(&mut self) -> bool {
        if !self.is_visible || !self.preview_editable {
            return false;
        }
        let Some(pos_off) = self.preview_undo.undo(&mut self.preview_buffer) else {
            return false;
        };
        let (nl, nc) = self
            .preview_buffer
            .offset_to_position(pos_off.min(self.preview_buffer.len()));
        self.preview_cursor.set_primary(Position::new(nl, nc));
        self.preview_dirty = true;
        self.sync_preview_to_selected_item();
        true
    }

    /// Redo the last undone edit in the embedded preview buffer.
    pub fn redo_preview(&mut self) -> bool {
        if !self.is_visible || !self.preview_editable {
            return false;
        }
        let Some(pos_off) = self.preview_undo.redo(&mut self.preview_buffer) else {
            return false;
        };
        let (nl, nc) = self
            .preview_buffer
            .offset_to_position(pos_off.min(self.preview_buffer.len()));
        self.preview_cursor.set_primary(Position::new(nl, nc));
        self.preview_dirty = true;
        self.sync_preview_to_selected_item();
        true
    }

    /// Inline ViewZone height required directly below `anchor_line`.
    pub fn view_zone_height(&self, editor_bounds: Rect, font: &FontMetrics) -> f32 {
        if !self.is_visible || !editor_bounds.is_finite_positive() || !font.is_finite() {
            return 0.0;
        }
        (editor_bounds.height() * 0.42)
            .clamp(130.0, 260.0)
            .min((editor_bounds.height() - 16.0).max(0.0))
    }

    /// Computes inline ViewZone bounds anchored directly below `anchor_line_bottom_y`.
    pub fn compute_view_zone_bounds(
        &self,
        anchor_line_bottom_y: f32,
        editor_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<Rect> {
        if !self.is_visible
            || !editor_bounds.is_finite_positive()
            || !font.is_finite()
            || !anchor_line_bottom_y.is_finite()
        {
            return None;
        }
        let h = self.view_zone_height(editor_bounds, font);
        let w = (editor_bounds.width() - 8.0).max(160.0);
        let x = editor_bounds.min_x() + 4.0;
        let y = anchor_line_bottom_y.clamp(
            editor_bounds.min_y() + 4.0,
            (editor_bounds.max_y() - h - 4.0).max(editor_bounds.min_y() + 4.0),
        );
        let rect = Rect::from_xywh(x, y, w, h);
        rect.is_finite_positive().then_some(rect)
    }

    pub fn compute_bounds(&self, editor_bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_visible || !editor_bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let h = self.view_zone_height(editor_bounds, font);
        let w = (editor_bounds.width() - 24.0).max(160.0);
        let x = editor_bounds.min_x() + 12.0;
        let y = (editor_bounds.min_y() + 48.0)
            .min((editor_bounds.max_y() - h - 8.0).max(editor_bounds.min_y() + 4.0));
        let rect = Rect::from_xywh(x, y, w, h);
        rect.is_finite_positive().then_some(rect)
    }

    fn handle_preview_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl_or_meta = key.modifiers.ctrl || key.modifiers.meta;
        if ctrl_or_meta {
            match key.key {
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    if key.modifiers.shift {
                        self.redo_preview();
                    } else {
                        self.undo_preview();
                    }
                    return true;
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.redo_preview();
                    return true;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let end = self
                        .preview_buffer
                        .offset_to_position(self.preview_buffer.len());
                    *self.preview_cursor.primary_mut() =
                        Selection::new(Position::new(0, 0), Position::new(end.0, end.1));
                    return true;
                }
                _ => {}
            }
        }

        let cur = self.preview_cursor.primary().active;
        let line_count = self.preview_buffer.line_count().max(1);
        let line_u16_len = |l: usize| -> usize {
            self.preview_buffer
                .get_line_content(l)
                .map_or(0, |s| s.encode_utf16().count())
        };

        match &key.key {
            KeyCode::ArrowLeft => {
                let off = self
                    .preview_buffer
                    .position_to_offset(cur.line, cur.column);
                let next = if off > 0 {
                    let mut prev = self.preview_buffer.prev_char_boundary(off);
                    if prev > 0
                        && self.preview_buffer.get_byte(prev) == Some(b'\n')
                        && self.preview_buffer.get_byte(prev - 1) == Some(b'\r')
                    {
                        prev -= 1;
                    }
                    let (nl, nc) = self.preview_buffer.offset_to_position(prev);
                    Position::new(nl, nc)
                } else {
                    cur
                };
                self.preview_cursor.set_primary(next);
                true
            }
            KeyCode::ArrowRight => {
                let off = self
                    .preview_buffer
                    .position_to_offset(cur.line, cur.column);
                let next = if off < self.preview_buffer.len() {
                    let mut next_off = self.preview_buffer.next_char_boundary(off);
                    if self.preview_buffer.get_byte(off) == Some(b'\r')
                        && self.preview_buffer.get_byte(next_off) == Some(b'\n')
                    {
                        next_off = self.preview_buffer.next_char_boundary(next_off);
                    }
                    let (nl, nc) = self.preview_buffer.offset_to_position(next_off);
                    Position::new(nl, nc)
                } else {
                    cur
                };
                self.preview_cursor.set_primary(next);
                true
            }
            KeyCode::ArrowUp => {
                if cur.line > 0 {
                    let nl = cur.line - 1;
                    let off = self
                        .preview_buffer
                        .position_to_offset(nl, cur.column.min(line_u16_len(nl)));
                    let (sl, sc) = self.preview_buffer.offset_to_position(off);
                    self.preview_cursor.set_primary(Position::new(sl, sc));
                }
                true
            }
            KeyCode::ArrowDown => {
                if cur.line + 1 < line_count {
                    let nl = cur.line + 1;
                    let off = self
                        .preview_buffer
                        .position_to_offset(nl, cur.column.min(line_u16_len(nl)));
                    let (sl, sc) = self.preview_buffer.offset_to_position(off);
                    self.preview_cursor.set_primary(Position::new(sl, sc));
                }
                true
            }
            KeyCode::Home => {
                self.preview_cursor.set_primary(Position::new(cur.line, 0));
                true
            }
            KeyCode::End => {
                self.preview_cursor
                    .set_primary(Position::new(cur.line, line_u16_len(cur.line)));
                true
            }
            KeyCode::Backspace => {
                let sel = self.preview_cursor.primary().to_range();
                let start = self
                    .preview_buffer
                    .position_to_offset(sel.start.line, sel.start.column);
                let end = self
                    .preview_buffer
                    .position_to_offset(sel.end.line, sel.end.column);
                let (del_s, del_len) = if end > start {
                    (start, end - start)
                } else if start > 0 {
                    let mut prev = self.preview_buffer.prev_char_boundary(start);
                    if prev > 0
                        && self.preview_buffer.get_byte(prev) == Some(b'\n')
                        && self.preview_buffer.get_byte(prev - 1) == Some(b'\r')
                    {
                        prev -= 1;
                    }
                    (prev, start - prev)
                } else {
                    return true;
                };
                let deleted = self.preview_buffer.delete(del_s, del_len);
                self.preview_undo
                    .push_edit(TextEdit::delete(del_s, &deleted));
                let (nl, nc) = self
                    .preview_buffer
                    .offset_to_position(del_s.min(self.preview_buffer.len()));
                self.preview_cursor.set_primary(Position::new(nl, nc));
                self.preview_dirty = true;
                self.sync_preview_to_selected_item();
                true
            }
            KeyCode::Delete => {
                let sel = self.preview_cursor.primary().to_range();
                let start = self
                    .preview_buffer
                    .position_to_offset(sel.start.line, sel.start.column);
                let end = self
                    .preview_buffer
                    .position_to_offset(sel.end.line, sel.end.column);
                let (del_s, del_len) = if end > start {
                    (start, end - start)
                } else if start < self.preview_buffer.len() {
                    let mut next = self.preview_buffer.next_char_boundary(start);
                    if self.preview_buffer.get_byte(start) == Some(b'\r')
                        && self.preview_buffer.get_byte(next) == Some(b'\n')
                    {
                        next = self.preview_buffer.next_char_boundary(next);
                    }
                    (start, next - start)
                } else {
                    return true;
                };
                let deleted = self.preview_buffer.delete(del_s, del_len);
                self.preview_undo
                    .push_edit(TextEdit::delete(del_s, &deleted));
                let (nl, nc) = self
                    .preview_buffer
                    .offset_to_position(del_s.min(self.preview_buffer.len()));
                self.preview_cursor.set_primary(Position::new(nl, nc));
                self.preview_dirty = true;
                self.sync_preview_to_selected_item();
                true
            }
            KeyCode::Enter => self.insert_preview_text("\n"),
            KeyCode::Tab => self.insert_preview_text("    "),
            KeyCode::Char(c) if !ctrl_or_meta && !key.modifiers.alt => {
                let s = match &key.text {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => {
                        if key.modifiers.shift {
                            c.to_ascii_uppercase().to_string()
                        } else {
                            c.to_string()
                        }
                    }
                };
                self.insert_preview_text(&s)
            }
            _ => false,
        }
    }

    pub fn handle_event(
        &mut self,
        event: &InputEvent,
        editor_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<Option<PeekLocationItem>> {
        if !self.is_visible {
            return None;
        }
        match event {
            InputEvent::KeyDown(key) => {
                if key.key == KeyCode::Escape {
                    self.close();
                    return Some(None);
                }
                if self.preview_focused && self.preview_editable && self.handle_preview_key(key) {
                    return Some(None);
                }
                match key.key {
                    KeyCode::ArrowDown => {
                        self.select_next();
                        Some(None)
                    }
                    KeyCode::ArrowUp => {
                        self.select_prev();
                        Some(None)
                    }
                    KeyCode::Enter => {
                        let chosen = self.selected_item().cloned();
                        self.close();
                        Some(chosen)
                    }
                    _ => None,
                }
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                let rect = (*self.last_bounds.lock())
                    .or_else(|| self.compute_bounds(editor_bounds, font))?;
                if !rect.contains(mouse.position) {
                    return None;
                }
                let close_rect = Rect::from_xywh(
                    rect.max_x() - 26.0,
                    rect.min_y(),
                    26.0,
                    Self::HEADER_HEIGHT,
                );
                if close_rect.contains(mouse.position) {
                    self.close();
                    return Some(None);
                }
                let list_x = rect.min_x() + rect.width() * 0.62;
                let body_y = rect.min_y() + Self::HEADER_HEIGHT;
                if mouse.position.y >= body_y {
                    if mouse.position.x >= list_x {
                        self.preview_focused = false;
                        let idx = self.scroll_offset
                            + ((mouse.position.y - body_y) / Self::ROW_HEIGHT)
                                .floor()
                                .max(0.0) as usize;
                        if idx < self.items.len() {
                            if idx != self.selected_index {
                                self.sync_preview_to_selected_item();
                                self.selected_index = idx;
                                self.load_selected_preview();
                            }
                            if mouse.click_count >= 2 {
                                let chosen = self.items.get(idx).cloned();
                                self.close();
                                return Some(chosen);
                            }
                        }
                    } else if self.preview_editable {
                        // Click inside left preview pane focuses embedded editor and places caret
                        self.preview_focused = true;
                        let rel_line = ((mouse.position.y - body_y - 4.0) / font.line_height)
                            .floor()
                            .max(0.0) as usize;
                        let line_count = self.preview_buffer.line_count().max(1);
                        let target_line = rel_line.min(line_count - 1);
                        let gutter_px = font.char_width * 7.0 + 6.0;
                        let col = ((mouse.position.x - rect.min_x() - gutter_px) / font.char_width)
                            .round()
                            .max(0.0) as usize;
                        let line_len = self
                            .preview_buffer
                            .get_line_content(target_line)
                            .map_or(0, |l| l.encode_utf16().count());
                        self.preview_cursor
                            .set_primary(Position::new(target_line, col.min(line_len)));
                    }
                }
                Some(None)
            }
            _ => None,
        }
    }

    pub fn render(
        &self,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let Some(rect) = self.compute_bounds(editor_bounds, font) else {
            return;
        };
        self.render_in_rect(rect, theme, font, scene);
    }

    /// Render Peek View inline inside a ViewZone directly below `anchor_line_bottom_y`.
    pub fn render_view_zone(
        &self,
        anchor_line_bottom_y: f32,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) -> Option<Rect> {
        let rect = self.compute_view_zone_bounds(anchor_line_bottom_y, editor_bounds, font)?;
        self.render_in_rect(rect, theme, font, scene);
        Some(rect)
    }

    fn render_in_rect(
        &self,
        rect: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        *self.last_bounds.lock() = Some(rect);

        scene.push_finite_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 4.0),
            blur: 10.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.widgets.peek_editor_bg)
                .with_border_edges(theme.widgets.peek_border, Edges::all(1.5))
                .with_corner_radius(3.0),
        );

        let header_rect =
            Rect::from_xywh(rect.min_x(), rect.min_y(), rect.width(), Self::HEADER_HEIGHT);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.widgets.peek_title_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        let dirty_mark = if self.preview_dirty { " ●" } else { "" };
        let header_title = format!(
            "{} ({}) — {}{}",
            self.kind.label(),
            self.items.len(),
            self.title,
            dirty_mark
        );
        scene.push_finite_text(
            GlyphRun::new(
                header_title,
                Point::new(rect.min_x() + 10.0, rect.min_y() + 4.0),
                Rect::from_xywh(
                    rect.min_x() + 10.0,
                    rect.min_y() + 4.0,
                    (rect.width() - 42.0).max(20.0),
                    font.line_height,
                ),
                theme.editor_foreground,
                font.font_size * 0.9,
            )
            .with_font_metrics(font),
        );
        scene.push_finite_text(
            GlyphRun::new(
                "✕".to_string(),
                Point::new(rect.max_x() - 20.0, rect.min_y() + 4.0),
                Rect::from_xywh(
                    rect.max_x() - 24.0,
                    rect.min_y() + 4.0,
                    20.0,
                    font.line_height,
                ),
                theme.editor_line_number,
                font.font_size * 0.9,
            )
            .with_font_metrics(font),
        );

        let body_y = rect.min_y() + Self::HEADER_HEIGHT;
        let body_h = (rect.height() - Self::HEADER_HEIGHT).max(0.0);
        let preview_w = (rect.width() * 0.62).max(40.0);
        let list_x = rect.min_x() + preview_w;
        let list_w = (rect.width() - preview_w).max(40.0);

        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(list_x, body_y, 1.0, body_h))
                .with_background(theme.panel_border),
        );

        // Left embedded editable preview buffer
        if let Some(sel) = self.selected_item() {
            let mut py = body_y + 4.0;
            let buf_lines = self.preview_buffer.line_count();
            let cursor_pos = self.preview_cursor.primary().active;
            let preview_font_size = font.font_size * 0.9;
            for rel_idx in 0..buf_lines {
                if py + font.line_height > rect.max_y() - 2.0 {
                    break;
                }
                let line_num = self.preview_base_line + rel_idx;
                let line_text = self
                    .preview_buffer
                    .get_line_content(rel_idx)
                    .unwrap_or_default();
                if line_num == sel.preview_match_line {
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(
                            rect.min_x() + 2.0,
                            py,
                            preview_w - 4.0,
                            font.line_height,
                        ))
                        .with_background(Rgba::new(0.28, 0.45, 0.72, 0.25)),
                    );
                }
                let prefix = format!("{:>4} | ", line_num + 1);
                let formatted = format!("{prefix}{line_text}");
                scene.push_finite_text(
                    GlyphRun::new(
                        formatted,
                        Point::new(rect.min_x() + 6.0, py),
                        Rect::from_xywh(
                            rect.min_x() + 6.0,
                            py,
                            (preview_w - 12.0).max(20.0),
                            font.line_height,
                        ),
                        theme.editor_foreground,
                        preview_font_size,
                    )
                    .with_font_metrics(font),
                );
                if self.preview_focused && self.preview_editable && cursor_pos.line == rel_idx {
                    let prefix_w = font.text_width_sized(&prefix, preview_font_size);
                    let col_x = font.line_utf16_col_x(&line_text, cursor_pos.column, 4) * 0.9;
                    let cx = (rect.min_x() + 6.0 + prefix_w + col_x)
                        .min(rect.min_x() + preview_w - 4.0);
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(cx, py, 1.5, font.line_height))
                            .with_background(theme.editor_cursor),
                    );
                }
                py += font.line_height;
            }
        }

        // Right clickable location list
        for (idx, item) in self.items.iter().enumerate().skip(self.scroll_offset) {
            let row_y = body_y + (idx - self.scroll_offset) as f32 * Self::ROW_HEIGHT;
            if row_y + Self::ROW_HEIGHT > rect.max_y() {
                break;
            }
            let row_rect = Rect::from_xywh(
                list_x + 2.0,
                row_y,
                (list_w - 4.0).max(10.0),
                Self::ROW_HEIGHT,
            );
            let selected = idx == self.selected_index;
            if selected {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.command_palette_selected_bg),
                );
            }
            let label = format!("{}:{}", item.display_path, item.range.start.line + 1);
            scene.push_finite_text(
                GlyphRun::new(
                    label,
                    Point::new(list_x + 8.0, row_y + 2.0),
                    row_rect,
                    if selected {
                        theme.command_palette_fg
                    } else {
                        theme.editor_foreground
                    },
                    font.font_size * 0.88,
                )
                .with_font_metrics(font),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Inline Rename Input Widget (`F2`) with Full TextInputState & Error Banner
// ---------------------------------------------------------------------------

pub struct RenameInputWidget {
    pub is_visible: bool,
    pub position: Position,
    pub buffer: String,
    pub error: Option<String>,
    pub last_bounds: Mutex<Option<Rect>>,
    pub input_state: FindInputState,
}

impl Default for RenameInputWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl RenameInputWidget {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            position: Position::new(0, 0),
            buffer: String::new(),
            error: None,
            last_bounds: Mutex::new(None),
            input_state: FindInputState::new(),
        }
    }

    pub fn open(&mut self, position: Position, initial_name: impl Into<String>) {
        self.is_visible = true;
        self.position = position;
        self.buffer = initial_name.into();
        self.input_state.reset_to_end(&self.buffer);
        self.error = None;
    }

    pub fn select_all(&mut self) {
        self.input_state.select_all(&self.buffer);
    }

    pub fn set_error(&mut self, error: Option<String>) {
        self.error = error;
    }

    pub fn cursor_offset(&self) -> usize {
        self.input_state.cursor(&self.buffer)
    }

    pub fn selection_range(&self) -> (usize, usize) {
        self.input_state.selection_range(&self.buffer)
    }

    pub fn close(&mut self) {
        self.is_visible = false;
        self.buffer.clear();
        self.input_state.reset_to_end(&self.buffer);
        self.error = None;
        *self.last_bounds.lock() = None;
    }

    /// Returns `Some(Some((pos, new_name, preview)))` when Enter/Shift+Enter confirms,
    /// `Some(None)` when consumed without confirmation (or cancelled), and `None` when not open.
    pub fn handle_key(&mut self, key: &KeyEvent) -> Option<Option<(Position, String, bool)>> {
        if !self.is_visible {
            return None;
        }
        let ctrl_or_meta = key.modifiers.ctrl || key.modifiers.meta;
        match &key.key {
            KeyCode::Escape => {
                self.close();
                Some(None)
            }
            KeyCode::Enter => {
                let trimmed = self.buffer.trim().to_string();
                if trimmed.is_empty() {
                    self.error = Some("Identifier cannot be empty".to_string());
                    return Some(None);
                }
                if trimmed.chars().any(char::is_whitespace) {
                    self.error = Some("Identifier cannot contain whitespace".to_string());
                    return Some(None);
                }
                let pos = self.position;
                let preview = key.modifiers.shift;
                self.close();
                Some(Some((pos, trimmed, preview)))
            }
            KeyCode::ArrowLeft => {
                if ctrl_or_meta {
                    self.input_state
                        .move_word_left(&self.buffer, key.modifiers.shift);
                } else {
                    self.input_state
                        .move_left(&self.buffer, key.modifiers.shift);
                }
                Some(None)
            }
            KeyCode::ArrowRight => {
                if ctrl_or_meta {
                    self.input_state
                        .move_word_right(&self.buffer, key.modifiers.shift);
                } else {
                    self.input_state
                        .move_right(&self.buffer, key.modifiers.shift);
                }
                Some(None)
            }
            KeyCode::Home => {
                self.input_state
                    .move_home(&self.buffer, key.modifiers.shift);
                Some(None)
            }
            KeyCode::End => {
                self.input_state.move_end(&self.buffer, key.modifiers.shift);
                Some(None)
            }
            KeyCode::Backspace => {
                if ctrl_or_meta {
                    self.input_state.delete_word_backward(&mut self.buffer);
                } else {
                    self.input_state.backspace(&mut self.buffer);
                }
                self.error = None;
                Some(None)
            }
            KeyCode::Delete => {
                if ctrl_or_meta {
                    self.input_state.delete_word_forward(&mut self.buffer);
                } else {
                    self.input_state.delete_forward(&mut self.buffer);
                }
                self.error = None;
                Some(None)
            }
            KeyCode::Char('a') | KeyCode::Char('A') if ctrl_or_meta => {
                self.input_state.select_all(&self.buffer);
                Some(None)
            }
            KeyCode::Char('k') | KeyCode::Char('K') if ctrl_or_meta => {
                self.input_state.kill_to_end(&mut self.buffer);
                self.error = None;
                Some(None)
            }
            KeyCode::Char('u') | KeyCode::Char('U') if ctrl_or_meta => {
                self.input_state.kill_to_start(&mut self.buffer);
                self.error = None;
                Some(None)
            }
            KeyCode::Char(c) if !ctrl_or_meta && !key.modifiers.alt => {
                let s = match &key.text {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => {
                        if key.modifiers.shift {
                            c.to_ascii_uppercase().to_string()
                        } else {
                            c.to_string()
                        }
                    }
                };
                self.input_state
                    .replace_selection_with(&mut self.buffer, &s);
                self.error = None;
                Some(None)
            }
            _ => Some(None),
        }
    }

    pub fn render(
        &self,
        cursor_anchor: Point,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible
            || !editor_bounds.is_finite_positive()
            || !font.is_finite()
            || !cursor_anchor.x.is_finite()
            || !cursor_anchor.y.is_finite()
        {
            return;
        }
        let w = 240.0_f32.min((editor_bounds.width() - 16.0).max(80.0));
        let h = font.line_height + 10.0;
        let err_h = if self.error.is_some() {
            font.line_height + 6.0
        } else {
            0.0
        };
        let x = cursor_anchor.x.clamp(
            editor_bounds.min_x() + 4.0,
            (editor_bounds.max_x() - w - 4.0).max(editor_bounds.min_x() + 4.0),
        );
        let y = (cursor_anchor.y + font.line_height + 2.0)
            .min((editor_bounds.max_y() - h - err_h - 4.0).max(editor_bounds.min_y() + 4.0));
        let rect = Rect::from_xywh(x, y, w, h);
        if !rect.is_finite_positive() {
            return;
        }
        *self.last_bounds.lock() = Some(Rect::from_xywh(x, y, w, h + err_h));

        let border_color = if self.error.is_some() {
            theme.editor_error_foreground
        } else {
            theme.activity_bar_active_border
        };

        scene.push_finite_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 2.0),
            blur: 6.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.widgets.widget_bg)
                .with_border_edges(border_color, Edges::all(1.0))
                .with_corner_radius(3.0),
        );

        let text_x = x + 6.0;
        let text_y = y + 4.0;
        let (sel_start, sel_end) = self.input_state.selection_range(&self.buffer);
        if sel_start < sel_end {
            let sx = text_x + font.line_prefix_width(&self.buffer, sel_start, 4);
            let ex = text_x + font.line_prefix_width(&self.buffer, sel_end, 4);
            let sw = (ex - sx).clamp(0.0, (x + w - 6.0 - sx).max(0.0));
            if sw > 0.0 {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(sx, text_y, sw, font.line_height))
                        .with_background(theme.editor_selection),
                );
            }
        }

        scene.push_finite_text(
            GlyphRun::new(
                self.buffer.clone(),
                Point::new(text_x, text_y),
                Rect::from_xywh(text_x, text_y, (w - 12.0).max(16.0), font.line_height),
                theme.editor_foreground,
                font.font_size,
            )
            .with_font_metrics(font),
        );

        // Caret indicator
        let cursor_off = self.input_state.cursor(&self.buffer);
        let cx = (text_x + font.line_prefix_width(&self.buffer, cursor_off, 4))
            .min(x + w - 6.0);
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(cx, text_y, 1.5, font.line_height))
                .with_background(theme.editor_cursor),
        );

        // Validation error banner below input box
        if let Some(err_msg) = &self.error {
            let err_rect = Rect::from_xywh(x, y + h, w, err_h);
            if err_rect.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(err_rect)
                        .with_background(theme.widgets.widget_bg)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_quad(
                    Quad::new(err_rect)
                        .with_background(theme.editor_error_foreground.with_alpha(0.22))
                        .with_border_edges(theme.editor_error_foreground, Edges::all(1.0))
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        err_msg.clone(),
                        Point::new(x + 6.0, y + h + 2.0),
                        Rect::from_xywh(x + 6.0, y + h + 2.0, (w - 12.0).max(16.0), font.line_height),
                        theme.editor_foreground,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }
}

/// Helper converting a byte offset inside `line` to UTF-16 code units (re-exported for callers).
pub fn line_byte_to_utf16_col(line: &str, byte_offset: usize) -> usize {
    byte_offset_to_utf16_col(line, byte_offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::KeyEvent;
    use rustcode_platform::theme::ThemeService;

    #[test]
    fn test_markdown_hover_parser_and_render() {
        let md = "### Function `calc`\n\nComputes **sum** of [values](https://example.com).\n\n- fast\n- safe\n\n```rust\npub fn calc(a: i32) -> i32 { a }\n```";
        let blocks = parse_markdown_hover(md);
        assert_eq!(blocks.len(), 5);
        assert!(matches!(blocks[0], MarkdownBlock::Heading { level: 3, .. }));
        assert!(matches!(blocks[4], MarkdownBlock::CodeBlock { lang: Some(ref l), .. } if l == "rust"));

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let color_theme = ThemeService::default_dark_theme();
        let theme = WorkbenchThemeStyles::from_theme(&color_theme);
        let reg = GrammarRegistry::new();
        let mut scene = Scene::new();
        render_markdown_hover_popover(
            md,
            Position::new(2, 4),
            0.0,
            0.0,
            40.0,
            bounds,
            &theme,
            &font,
            &reg,
            &color_theme,
            &mut scene,
        );
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("calc")));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("sum") && r.bold));

        let codicon_md = "$(symbol-function) calc";
        let mut icon_scene = Scene::new();
        render_markdown_hover_popover(
            codicon_md,
            Position::new(0, 0),
            0.0,
            0.0,
            40.0,
            bounds,
            &theme,
            &font,
            &reg,
            &color_theme,
            &mut icon_scene,
        );
        assert!(icon_scene
            .glyph_runs()
            .iter()
            .any(|r| r.font_family == rustcode_platform::render::CODICON_FONT_FAMILY));

        let long_md = (0..25)
            .map(|i| format!("- Item {i} with ~~old~~ and [docs {i}](https://rustcode.dev/{i})"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut hover_state = MarkdownSurfaceState::default();
        let mut scroll_scene = Scene::new();
        let (_card_rect, res) = render_markdown_hover_popover_interactive(
            &long_md,
            Position::new(0, 2),
            None,
            0.0,
            0.0,
            40.0,
            Rect::from_xywh(0.0, 0.0, 500.0, 260.0),
            &theme,
            &font,
            &color_theme,
            4,
            None,
            &mut hover_state,
            &mut scroll_scene,
        )
        .expect("interactive hover renders");
        assert!(res.max_scroll > 0.0);
        assert!(!res.link_hits.is_empty());
        assert!(res.link_hits[0].url.starts_with("https://rustcode.dev/"));
        assert!(scroll_scene.glyph_runs().iter().any(|r| r.strikethrough));
        assert!(hover_state.scroll_by(40.0));
    }

    #[test]
    fn test_signature_help_peek_and_rename_widgets() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut sig = SignatureHelpWidget::new();
        sig.show(
            vec![
                SignatureEntry {
                    label: "fn add(a: i32, b: i32) -> i32".to_string(),
                    documentation: Some("Adds integers".to_string()),
                    parameters: vec![
                        SignatureParamInfo {
                            label: "a: i32".to_string(),
                            label_offsets: None,
                            documentation: Some("First operand".to_string()),
                        },
                        SignatureParamInfo {
                            label: "b: i32".to_string(),
                            label_offsets: None,
                            documentation: None,
                        },
                    ],
                    active_parameter: None,
                },
                SignatureEntry {
                    label: "fn add(a: f64, b: f64) -> f64".to_string(),
                    documentation: Some("Adds floats".to_string()),
                    parameters: vec![SignatureParamInfo {
                        label: "a: f64".to_string(),
                        label_offsets: Some((7, 13)),
                        documentation: None,
                    }],
                    active_parameter: Some(0),
                },
            ],
            0,
            0,
            Position::new(1, 10),
        );
        let mut scene = Scene::new();
        sig.render(Point::new(100.0, 80.0), bounds, &theme, &font, &mut scene);
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("a: i32") && r.bold));
        // Keyboard overload cycling Down -> overload 1, Up -> overload 0
        assert!(sig.handle_key(&KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())));
        assert_eq!(sig.active_signature, 1);
        assert!(sig.handle_key(&KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())));
        assert_eq!(sig.active_signature, 0);

        let mut peek = PeekViewWidget::new();
        peek.open(
            PeekKind::References,
            "add",
            5,
            vec![
                PeekLocationItem {
                    uri: "file:///a.rs".to_string(),
                    display_path: "a.rs".to_string(),
                    range: Range::new(Position::new(2, 4), Position::new(2, 7)),
                    preview_lines: vec![(2, "let x = add(1, 2);".to_string())],
                    preview_match_line: 2,
                },
                PeekLocationItem {
                    uri: "file:///b.rs".to_string(),
                    display_path: "b.rs".to_string(),
                    range: Range::new(Position::new(8, 0), Position::new(8, 3)),
                    preview_lines: vec![(8, "add(3, 4)".to_string())],
                    preview_match_line: 8,
                },
            ],
        );
        peek.render(bounds, &theme, &font, &mut scene);
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        peek.handle_event(&down, bounds, &font);
        assert_eq!(peek.selected_index, 1);
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        let nav = peek.handle_event(&enter, bounds, &font).unwrap().unwrap();
        assert_eq!(nav.uri, "file:///b.rs");
        assert!(!peek.is_visible);

        let mut rename = RenameInputWidget::new();
        rename.open(Position::new(1, 4), "add");
        let back = KeyEvent::new(KeyCode::Backspace, Modifiers::none());
        rename.handle_key(&back);
        rename.handle_key(&KeyEvent::new(KeyCode::Char('s'), Modifiers::none()));
        let confirmed = rename
            .handle_key(&KeyEvent::new(KeyCode::Enter, Modifiers::none()))
            .unwrap()
            .unwrap();
        assert_eq!(confirmed.1, "ads");
        assert!(!confirmed.2);
    }

    #[test]
    fn test_inlay_hints_layout_no_overlap_and_codelens_view_zone_above_line() {
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let line = "let x = compute(1, 2);";
        let hints = vec![
            EditorInlayHint {
                position: Position::new(0, 5),
                label: ": i32".into(),
                is_type: true,
                padding_left: false,
                padding_right: true,
                tooltip: None,
                color_swatch: None,
            },
            EditorInlayHint {
                position: Position::new(0, 16),
                label: "a:".into(),
                is_type: false,
                padding_left: false,
                padding_right: true,
                tooltip: None,
                color_swatch: None,
            },
            EditorInlayHint {
                position: Position::new(0, 19),
                label: "b:".into(),
                is_type: false,
                padding_left: true,
                padding_right: true,
                tooltip: None,
                color_swatch: None,
            },
        ];

        let layout = InlayLineLayout::compute(0, line, &hints, &font, 4);
        assert_eq!(layout.segments.len(), 7);
        // Verify strictly monotonic non-overlapping horizontal layout
        let mut prev_end = 0.0_f32;
        for seg in &layout.segments {
            let (x, w) = match *seg {
                InlayLineSegment::Text { x, width, .. } => (x, width),
                InlayLineSegment::Hint { x, total_width, .. } => (x, total_width),
            };
            assert!(
                x >= prev_end - 1e-4,
                "segment at x={x} overlaps prev_end={prev_end}"
            );
            prev_end = x + w;
        }
        // Subsequent code column x strictly exceeds unshifted x
        let unshifted = font.line_utf16_col_x(line, 19, 4);
        let shifted = layout.utf16_col_to_x(line, 19, &font, 4);
        assert!(shifted > unshifted + 20.0);
        // Round-trip inverse mapping from visual X back to UTF-16 column
        assert_eq!(layout.x_to_utf16_col(line, shifted, &font, 4), 19);

        // ViewZone CodeLens renders ABOVE target line (zone_top_y < target_line_y)
        let lenses = vec![
            EditorCodeLens {
                line: 3,
                title: "2 references".into(),
                command: Some("editor.action.showReferences".into()),
                arguments: vec![],
            },
            EditorCodeLens {
                line: 3,
                title: "Run Test".into(),
                command: Some("rust-analyzer.runSingle".into()),
                arguments: vec![],
            },
        ];
        let zones = compute_codelens_view_zones(&lenses, &font);
        assert_eq!(zones.len(), 1);
        assert_eq!(zones[0].target_line, 3);
        let offset = codelens_vertical_offset_for_line(&zones, 3);
        assert!(offset >= 14.0);

        let mut scene = Scene::new();
        let clip = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let placements = render_codelens_view_zone_above_line(
            3,
            40.0,
            zones[0].height,
            60.0,
            clip,
            &lenses,
            &theme,
            &font,
            &mut scene,
        );
        assert_eq!(placements.len(), 2);
        assert!(placements[1].rect.min_x() > placements[0].rect.max_x());
        let hit = hit_test_codelens_above_line(
            Point::new(placements[1].rect.min_x() + 2.0, 44.0),
            3,
            40.0,
            zones[0].height,
            60.0,
            &lenses,
            &font,
        );
        assert_eq!(hit.unwrap().title, "Run Test");
    }

    #[test]
    fn test_editable_peek_view_definition_and_rename_text_input_error_banner() {
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Editable inline ViewZone Peek Definition
        let mut peek = PeekViewWidget::new();
        peek.open(
            PeekKind::Definitions,
            "compute",
            10,
            vec![PeekLocationItem {
                uri: "file:///lib.rs".into(),
                display_path: "lib.rs".into(),
                range: Range::new(Position::new(20, 7), Position::new(20, 14)),
                preview_lines: vec![
                    (19, "// doc".into()),
                    (20, "pub fn compute() {}".into()),
                ],
                preview_match_line: 20,
            }],
        );
        assert!(peek.view_zone_height(bounds, &font) >= 130.0);
        peek.set_preview_focused(true);
        assert!(peek.insert_preview_text("fast_"));
        assert!(peek.preview_dirty);
        assert!(peek.preview_text().contains("pub fn fast_compute() {}"));
        let edit = peek.current_preview_edit().expect("edit snapshot");
        assert_eq!(edit.uri, "file:///lib.rs");
        assert!(edit.updated_lines[1].1.contains("fast_compute"));
        assert!(peek.undo_preview());
        assert!(peek.preview_text().contains("pub fn compute() {}"));

        // Inline Rename TextInputState (word-delete, cursor movement, selection) + error banner
        let mut rename = RenameInputWidget::new();
        rename.open(Position::new(2, 0), "old_symbol_name");
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        rename.handle_key(&KeyEvent::new(KeyCode::Backspace, ctrl));
        assert_eq!(rename.buffer, "");
        rename.handle_key(&KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        assert!(rename.is_visible);
        assert!(rename.error.is_some());

        let mut scene = Scene::new();
        rename.render(Point::new(100.0, 100.0), bounds, &theme, &font, &mut scene);
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("cannot be empty")));
    }

    #[test]
    fn test_peek_emoji_cursor_backspace_and_inlay_mid_surrogate_layout() {
        // PeekViewWidget emoji navigation + O(log n) Backspace/Delete without mid-surrogate landing
        let mut peek = PeekViewWidget::new();
        peek.open(
            PeekKind::Definitions,
            "emoji.rs",
            0,
            vec![PeekLocationItem {
                uri: "file:///emoji.rs".into(),
                display_path: "emoji.rs".into(),
                range: Range::new(Position::new(0, 0), Position::new(0, 3)),
                preview_lines: vec![(0, "🚀a".into())],
                preview_match_line: 0,
            }],
        );
        peek.set_preview_focused(true);
        peek.preview_cursor.set_primary(Position::new(0, 0));

        assert!(peek.handle_preview_key(&KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())));
        assert_eq!(peek.preview_cursor.primary().active, Position::new(0, 2));
        assert!(peek.handle_preview_key(&KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())));
        assert_eq!(peek.preview_cursor.primary().active, Position::new(0, 3));
        assert!(peek.handle_preview_key(&KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())));
        assert_eq!(peek.preview_cursor.primary().active, Position::new(0, 2));
        assert!(peek.handle_preview_key(&KeyEvent::new(KeyCode::Backspace, Modifiers::none())));
        assert_eq!(peek.preview_text(), "a");
        assert!(peek.handle_preview_key(&KeyEvent::new(KeyCode::Delete, Modifiers::none())));
        assert_eq!(peek.preview_text(), "");

        // InlayLineLayout with a mid-surrogate hint column (col 1 inside "🚀") must snap cleanly
        // and keep all Text segment byte/utf16 ranges strictly synchronized.
        let font = FontMetrics::default_monospace();
        let line = "🚀a";
        let hints = vec![
            EditorInlayHint {
                position: Position::new(0, 1), // mid-surrogate!
                label: "bad_mid".into(),
                is_type: true,
                padding_left: true,
                padding_right: true,
                tooltip: None,
                color_swatch: None,
            },
            EditorInlayHint {
                position: Position::new(0, 2), // after 🚀
                label: ": char".into(),
                is_type: true,
                padding_left: true,
                padding_right: false,
                tooltip: None,
                color_swatch: None,
            },
        ];
        let layout = InlayLineLayout::compute(0, line, &hints, &font, 4);
        for seg in &layout.segments {
            if let InlayLineSegment::Text {
                byte_start,
                byte_end,
                utf16_start,
                utf16_end,
                ..
            } = *seg
            {
                assert!(line.is_char_boundary(byte_start));
                assert!(line.is_char_boundary(byte_end));
                assert_eq!(byte_offset_to_utf16_col(line, byte_start), utf16_start);
                assert_eq!(byte_offset_to_utf16_col(line, byte_end), utf16_end);
            }
        }
        assert!(layout.utf16_col_to_x(line, 2, &font, 4) > layout.utf16_col_to_x(line, 0, &font, 4));
    }
}
