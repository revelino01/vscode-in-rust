//! Sticky Scroll pinned scope headers for `EditorView`.
//!
//! Consumes hierarchical LSP `DocumentSymbol` / AST outline scopes when available
//! (with automatic fallback to bounded indentation/syntax scope scanning), enforces
//! configurable `maxLineCount`, and supports click-to-jump line mapping and hover states.

#![forbid(unsafe_code)]

use crate::model::piece_table::PieceTable;
use rustcode_platform::render::{
    Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Scene, Shadow, WorkbenchThemeStyles,
};
use serde::{Deserialize, Serialize};

/// Source of sticky-scroll scope ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StickyScrollScopeSource {
    #[default]
    LspOutline,
    AstOutline,
    IndentationFallback,
}

/// Outline symbol category for LSP / AST sticky scroll entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StickyScrollSymbolKind {
    Module,
    Namespace,
    Class,
    Struct,
    Enum,
    Interface,
    Trait,
    #[default]
    Function,
    Method,
    Impl,
    Block,
}

/// Hierarchical scope symbol mirroring LSP `DocumentSymbol` or tree-sitter AST outline nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyScrollSymbol {
    pub name: String,
    pub kind: StickyScrollSymbolKind,
    /// 0-based inclusive start line of the symbol scope.
    pub start_line: usize,
    /// 0-based inclusive end line of the symbol scope.
    pub end_line: usize,
    /// 0-based header line to display & jump to when clicked.
    pub selection_line: usize,
    pub children: Vec<StickyScrollSymbol>,
}

impl StickyScrollSymbol {
    pub fn new(
        name: impl Into<String>,
        kind: StickyScrollSymbolKind,
        start_line: usize,
        end_line: usize,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            start_line,
            end_line: end_line.max(start_line),
            selection_line: start_line,
            children: Vec::new(),
        }
    }

    pub fn with_children(mut self, children: Vec<StickyScrollSymbol>) -> Self {
        self.children = children;
        self
    }

    pub fn contains_line(&self, line: usize) -> bool {
        line >= self.start_line && line <= self.end_line
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickyScrollConfig {
    pub enabled: bool,
    pub max_lines: usize,
}

impl Default for StickyScrollConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_lines: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickyScrollLine {
    pub buffer_line: usize,
    pub text: String,
    pub indent: usize,
}

/// Sticky scroll scope model holding LSP `DocumentSymbol` and/or AST outline trees with
/// seamless fallback to bounded indentation/syntax scanning.
#[derive(Debug, Clone, Default)]
pub struct StickyScrollModel {
    lsp_symbols: Vec<StickyScrollSymbol>,
    ast_symbols: Vec<StickyScrollSymbol>,
    pub hovered_index: Option<usize>,
}

impl StickyScrollModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_lsp_symbols(&mut self, symbols: Vec<StickyScrollSymbol>) {
        self.lsp_symbols = symbols;
    }

    pub fn set_ast_symbols(&mut self, symbols: Vec<StickyScrollSymbol>) {
        self.ast_symbols = symbols;
    }

    pub fn clear_symbols(&mut self) {
        self.lsp_symbols.clear();
        self.ast_symbols.clear();
    }

    pub fn active_source(&self) -> StickyScrollScopeSource {
        if !self.lsp_symbols.is_empty() {
            StickyScrollScopeSource::LspOutline
        } else if !self.ast_symbols.is_empty() {
            StickyScrollScopeSource::AstOutline
        } else {
            StickyScrollScopeSource::IndentationFallback
        }
    }

    /// Computes pinned enclosing scope lines above `top_line`, preferring LSP `DocumentSymbol`
    /// outline scopes, then AST outline scopes, then syntax/indentation fallback.
    pub fn compute_lines(
        &self,
        buf: &PieceTable,
        top_line: usize,
        config: &StickyScrollConfig,
        lang_id: Option<&str>,
    ) -> Vec<StickyScrollLine> {
        if !config.enabled || top_line == 0 || config.max_lines == 0 {
            return Vec::new();
        }
        if !self.lsp_symbols.is_empty() {
            return compute_sticky_scroll_from_symbols(
                buf,
                &self.lsp_symbols,
                top_line,
                config.max_lines,
            );
        }
        if !self.ast_symbols.is_empty() {
            return compute_sticky_scroll_from_symbols(
                buf,
                &self.ast_symbols,
                top_line,
                config.max_lines,
            );
        }
        compute_sticky_scroll_lines(buf, top_line, config.max_lines, lang_id)
    }
}

/// Computes sticky scroll lines directly from a hierarchical `DocumentSymbol` / AST symbol slice.
pub fn compute_sticky_scroll_from_symbols(
    buf: &PieceTable,
    symbols: &[StickyScrollSymbol],
    top_line: usize,
    max_lines: usize,
) -> Vec<StickyScrollLine> {
    if top_line == 0 || max_lines == 0 || symbols.is_empty() {
        return Vec::new();
    }
    let line_count = buf.line_count();
    if line_count == 0 {
        return Vec::new();
    }
    let target_line = top_line.min(line_count - 1);
    let mut chain: Vec<&StickyScrollSymbol> = Vec::new();
    collect_enclosing_symbol_chain(symbols, target_line, &mut chain);

    // Exclude any symbol whose header line is already at or below the viewport top line
    // (or that spans only a single line) so sticky headers strictly show enclosing scopes.
    let mut lines: Vec<StickyScrollLine> = Vec::new();
    for sym in chain {
        if sym.end_line <= sym.start_line || sym.selection_line >= target_line {
            continue;
        }
        let header_line = sym.selection_line.min(line_count - 1);
        if lines.last().is_some_and(|l| l.buffer_line == header_line) {
            continue;
        }
        let raw = buf
            .get_line_content(header_line)
            .unwrap_or_else(|| sym.name.clone());
        let indent = raw
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum::<usize>();
        lines.push(StickyScrollLine {
            buffer_line: header_line,
            text: raw.trim_end().to_string(),
            indent,
        });
    }

    if lines.len() > max_lines {
        let drop_n = lines.len() - max_lines;
        lines.drain(0..drop_n);
    }
    lines
}

fn collect_enclosing_symbol_chain<'a>(
    symbols: &'a [StickyScrollSymbol],
    target_line: usize,
    out: &mut Vec<&'a StickyScrollSymbol>,
) {
    // Pick the best enclosing sibling (narrowest span containing target_line) and descend.
    let best = symbols
        .iter()
        .filter(|s| s.contains_line(target_line) && s.end_line > s.start_line)
        .min_by_key(|s| (s.end_line - s.start_line, s.start_line));
    if let Some(sym) = best {
        out.push(sym);
        collect_enclosing_symbol_chain(&sym.children, target_line, out);
    }
}

fn is_scope_header(trimmed: &str, lang_id: Option<&str>) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    let is_python = matches!(lang_id, Some("python"));
    if is_python {
        return trimmed.starts_with("def ")
            || trimmed.starts_with("async def ")
            || trimmed.starts_with("class ");
    }
    if trimmed.ends_with('{') || trimmed.contains(") {") || trimmed.ends_with("):") {
        return trimmed.starts_with("pub ")
            || trimmed.starts_with("fn ")
            || trimmed.starts_with("async fn ")
            || trimmed.starts_with("struct ")
            || trimmed.starts_with("enum ")
            || trimmed.starts_with("impl")
            || trimmed.starts_with("trait ")
            || trimmed.starts_with("mod ")
            || trimmed.starts_with("function ")
            || trimmed.starts_with("class ")
            || trimmed.starts_with("interface ")
            || trimmed.starts_with("namespace ")
            || trimmed.starts_with("func ")
            || trimmed.starts_with("export ");
    }
    false
}

/// Compute pinned enclosing scope headers above `top_line` using a bounded backward scan.
/// Returns an empty list at `top_line == 0` so top-of-file coordinates stay unchanged.
pub fn compute_sticky_scroll_lines(
    buf: &PieceTable,
    top_line: usize,
    max_lines: usize,
    lang_id: Option<&str>,
) -> Vec<StickyScrollLine> {
    if top_line == 0 || max_lines == 0 {
        return Vec::new();
    }
    let line_count = buf.line_count();
    let target_line = top_line.min(line_count.saturating_sub(1));
    let scan_start = target_line.saturating_sub(500);

    let mut stack: Vec<StickyScrollLine> = Vec::new();
    for line_idx in scan_start..=target_line {
        let Some(raw) = buf.get_line_content(line_idx) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum::<usize>();

        if line_idx < target_line && (trimmed.starts_with('}') || !stack.is_empty()) {
            while let Some(top) = stack.last() {
                if indent <= top.indent && (trimmed.starts_with('}') || line_idx > top.buffer_line)
                {
                    stack.pop();
                } else {
                    break;
                }
            }
        }

        if line_idx < target_line && is_scope_header(trimmed, lang_id) {
            stack.push(StickyScrollLine {
                buffer_line: line_idx,
                text: raw.trim_end().to_string(),
                indent,
            });
        }
    }

    if stack.len() > max_lines {
        let drop_n = stack.len() - max_lines;
        stack.drain(0..drop_n);
    }
    stack
}

#[allow(clippy::too_many_arguments)]
pub fn render_sticky_scroll(
    lines: &[StickyScrollLine],
    bounds: Rect,
    gutter_w: f32,
    code_area_w: f32,
    scroll_left: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) -> f32 {
    render_sticky_scroll_with_hover(
        lines,
        None,
        bounds,
        gutter_w,
        code_area_w,
        scroll_left,
        theme,
        font,
        scene,
    )
}

/// Renders sticky scroll scope headers with optional hovered-row highlighting.
#[allow(clippy::too_many_arguments)]
pub fn render_sticky_scroll_with_hover(
    lines: &[StickyScrollLine],
    hovered_idx: Option<usize>,
    bounds: Rect,
    gutter_w: f32,
    code_area_w: f32,
    scroll_left: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) -> f32 {
    render_sticky_scroll_aligned(
        lines,
        hovered_idx,
        bounds,
        gutter_w,
        bounds.min_x() + gutter_w,
        code_area_w,
        scroll_left,
        theme,
        font,
        scene,
    )
}

/// Renders sticky scroll scope headers aligned to `code_min_x` (so left-side minimaps
/// positioned between the gutter and code area are never occluded by sticky code text).
#[allow(clippy::too_many_arguments)]
pub fn render_sticky_scroll_aligned(
    lines: &[StickyScrollLine],
    hovered_idx: Option<usize>,
    bounds: Rect,
    gutter_w: f32,
    code_min_x: f32,
    code_area_w: f32,
    scroll_left: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) -> f32 {
    if lines.is_empty() || !bounds.is_finite_positive() || !font.is_finite() {
        return 0.0;
    }
    let total_h = (lines.len() as f32 * font.line_height)
        .min((bounds.height() * 0.4).max(font.line_height));
    let safe_code_min_x = if code_min_x.is_finite() {
        code_min_x.max(bounds.min_x() + gutter_w)
    } else {
        bounds.min_x() + gutter_w
    };
    let has_left_inset = safe_code_min_x > bounds.min_x() + gutter_w + 0.5;
    let panel_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), total_h);
    if !panel_rect.is_finite_positive() {
        return 0.0;
    }

    if has_left_inset {
        let gutter_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), gutter_w.max(0.0), total_h);
        let code_rect = Rect::from_xywh(safe_code_min_x, bounds.min_y(), code_area_w.max(0.0), total_h);
        for strip in [gutter_rect, code_rect] {
            if strip.is_finite_positive() {
                scene.push_finite_shadow(Shadow {
                    bounds: strip,
                    offset: Point::new(0.0, 2.0),
                    blur: 4.0,
                    spread: 0.0,
                    color: theme.widgets.widget_shadow,
                });
                scene.push_finite_quad(
                    Quad::new(strip)
                        .with_background(theme.editor_extra.sticky_scroll_bg)
                        .with_border_edges(
                            theme.editor_extra.sticky_scroll_border,
                            Edges::new(0.0, 0.0, 1.0, 0.0),
                        ),
                );
            }
        }
    } else {
        scene.push_finite_shadow(Shadow {
            bounds: panel_rect,
            offset: Point::new(0.0, 2.0),
            blur: 4.0,
            spread: 0.0,
            color: theme.widgets.widget_shadow,
        });
        scene.push_finite_quad(
            Quad::new(panel_rect)
                .with_background(theme.editor_extra.sticky_scroll_bg)
                .with_border_edges(
                    theme.editor_extra.sticky_scroll_border,
                    Edges::new(0.0, 0.0, 1.0, 0.0),
                ),
        );
    }

    let text_x = safe_code_min_x + 8.0 - scroll_left * font.char_width;
    for (idx, item) in lines.iter().enumerate() {
        let y = bounds.min_y() + idx as f32 * font.line_height;
        if y + font.line_height > panel_rect.max_y() + 0.5 {
            break;
        }
        if hovered_idx == Some(idx) {
            if has_left_inset {
                let g_hover = Rect::from_xywh(bounds.min_x(), y, gutter_w.max(0.0), font.line_height);
                let c_hover = Rect::from_xywh(safe_code_min_x, y, code_area_w.max(0.0), font.line_height);
                for hr in [g_hover, c_hover] {
                    if hr.is_finite_positive() {
                        scene.push_finite_quad(
                            Quad::new(hr).with_background(theme.editor_extra.sticky_scroll_hover_bg),
                        );
                    }
                }
            } else {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(
                        bounds.min_x(),
                        y,
                        bounds.width(),
                        font.line_height,
                    ))
                    .with_background(theme.editor_extra.sticky_scroll_hover_bg),
                );
            }
        }
        let line_num = (item.buffer_line + 1).to_string();
        let num_w = font.text_width(&line_num);
        let num_x = (bounds.min_x() + gutter_w - 20.0 - num_w).max(bounds.min_x() + 4.0);
        scene.push_finite_text(
            GlyphRun::new(
                line_num,
                Point::new(num_x, y),
                Rect::from_xywh(num_x, y, num_w, font.line_height),
                theme.editor_line_number,
                font.font_size,
            )
            .with_font_metrics(font),
        );
        scene.push_finite_text(
            GlyphRun::new(
                item.text.clone(),
                Point::new(text_x, y),
                Rect::from_xywh(
                    safe_code_min_x,
                    y,
                    code_area_w.max(16.0),
                    font.line_height,
                ),
                theme.editor_foreground,
                font.font_size,
            )
            .with_font_metrics(font),
        );
    }

    total_h
}

/// Maps a click point inside the sticky scroll header stack to the target 0-based buffer line.
pub fn hit_test_sticky_scroll(
    point: Point,
    lines: &[StickyScrollLine],
    bounds: Rect,
    font: &FontMetrics,
) -> Option<usize> {
    hit_test_sticky_scroll_row(point, lines, bounds, font).map(|(_, buf_line)| buf_line)
}

/// Returns `(row_index, target_buffer_line)` for click-to-jump and hover highlighting.
pub fn hit_test_sticky_scroll_row(
    point: Point,
    lines: &[StickyScrollLine],
    bounds: Rect,
    font: &FontMetrics,
) -> Option<(usize, usize)> {
    if lines.is_empty()
        || !bounds.is_finite_positive()
        || !font.is_finite()
        || !point.x.is_finite()
        || !point.y.is_finite()
    {
        return None;
    }
    let total_h = (lines.len() as f32 * font.line_height)
        .min((bounds.height() * 0.4).max(font.line_height));
    let panel_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), total_h);
    if !panel_rect.contains(point) {
        return None;
    }
    let idx = ((point.y - bounds.min_y()) / font.line_height)
        .floor()
        .max(0.0) as usize;
    lines.get(idx).map(|l| (idx, l.buffer_line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sticky_scroll_enclosing_scopes_and_hit_test() {
        let src = "mod outer {\n    struct Foo {\n        x: i32,\n    }\n    impl Foo {\n        pub fn bar(&self) {\n            let a = 1;\n            let b = 2;\n            let c = 3;\n        }\n    }\n}\n";
        let buf = PieceTable::from_str(src);
        assert!(compute_sticky_scroll_lines(&buf, 0, 5, Some("rust")).is_empty());

        let sticky = compute_sticky_scroll_lines(&buf, 7, 5, Some("rust"));
        assert!(sticky.iter().any(|l| l.buffer_line == 0));
        assert!(sticky.iter().any(|l| l.buffer_line == 4));
        assert!(sticky.iter().any(|l| l.buffer_line == 5));

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        let target = hit_test_sticky_scroll(
            Point::new(100.0, font.line_height * 0.5),
            &sticky,
            bounds,
            &font,
        );
        assert_eq!(target, Some(0));
    }

    #[test]
    fn test_sticky_scroll_lsp_document_symbols_and_max_lines() {
        let src = "\
namespace App {
    class Service {
        method() {
            const x = 1;
            const y = 2;
        }
    }
}
";
        let buf = PieceTable::from_str(src);
        let symbols = vec![StickyScrollSymbol::new(
            "App",
            StickyScrollSymbolKind::Namespace,
            0,
            7,
        )
        .with_children(vec![StickyScrollSymbol::new(
            "Service",
            StickyScrollSymbolKind::Class,
            1,
            6,
        )
        .with_children(vec![StickyScrollSymbol::new(
            "method",
            StickyScrollSymbolKind::Method,
            2,
            5,
        )])])];

        let mut model = StickyScrollModel::new();
        assert_eq!(
            model.active_source(),
            StickyScrollScopeSource::IndentationFallback
        );
        model.set_lsp_symbols(symbols);
        assert_eq!(model.active_source(), StickyScrollScopeSource::LspOutline);

        let cfg = StickyScrollConfig {
            enabled: true,
            max_lines: 2,
        };
        let lines = model.compute_lines(&buf, 4, &cfg, Some("typescript"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].buffer_line, 1);
        assert_eq!(lines[1].buffer_line, 2);

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let font = FontMetrics::default_monospace();
        assert_eq!(
            hit_test_sticky_scroll(Point::new(80.0, font.line_height * 1.5), &lines, bounds, &font),
            Some(2)
        );
    }
}
