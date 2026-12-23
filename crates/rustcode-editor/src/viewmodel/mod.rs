//! View Model and line decoration models for rendering.

use crate::cursor::{Position, Range};
use crate::folding::FoldingModel;
use crate::model::piece_table::{display_col_to_utf16_col, utf16_col_to_display_col, PieceTable};
use crate::view::decorations::{apply_opacity, DecorationTypeOptions, EditorDecorationItem};
use rustcode_platform::render::Rgba;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl DiagnosticSeverity {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Information => "Info",
            Self::Hint => "Hint",
        }
    }

    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            1 => Some(Self::Error),
            2 => Some(Self::Warning),
            3 => Some(Self::Information),
            4 => Some(Self::Hint),
            _ => None,
        }
    }
}

impl Serialize for DiagnosticSeverity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for DiagnosticSeverity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct DiagnosticSeverityVisitor;

        impl<'de> serde::de::Visitor<'de> for DiagnosticSeverityVisitor {
            type Value = DiagnosticSeverity;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("diagnostic severity integer (1-4) or string")
            }

            fn visit_u64<E>(self, value: u64) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                DiagnosticSeverity::from_u8(value as u8)
                    .ok_or_else(|| E::custom(format!("invalid diagnostic severity integer: {}", value)))
            }

            fn visit_i64<E>(self, value: i64) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                self.visit_u64(value as u64)
            }

            fn visit_str<E>(self, value: &str) -> Result<DiagnosticSeverity, E>
            where
                E: serde::de::Error,
            {
                match value.to_lowercase().as_str() {
                    "error" => Ok(DiagnosticSeverity::Error),
                    "warning" => Ok(DiagnosticSeverity::Warning),
                    "information" | "info" => Ok(DiagnosticSeverity::Information),
                    "hint" => Ok(DiagnosticSeverity::Hint),
                    _ => Err(E::custom(format!("unknown diagnostic severity: {}", value))),
                }
            }
        }

        deserializer.deserialize_any(DiagnosticSeverityVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorDiagnostic {
    pub range: Range,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

impl EditorDiagnostic {
    pub fn new(range: Range, severity: DiagnosticSeverity, message: impl Into<String>) -> Self {
        Self {
            range,
            severity,
            message: message.into(),
            source: None,
            code: None,
        }
    }

    pub fn error(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Error, message)
    }

    pub fn warning(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Warning, message)
    }

    pub fn info(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Information, message)
    }

    pub fn hint(range: Range, message: impl Into<String>) -> Self {
        Self::new(range, DiagnosticSeverity::Hint, message)
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn formatted_header(&self) -> String {
        match (&self.source, &self.code) {
            (Some(src), Some(code)) => format!("{} ({})", src, code),
            (Some(src), None) => src.clone(),
            (None, Some(code)) => format!("({})", code),
            (None, None) => self.severity.label().to_string(),
        }
    }

    pub fn to_decoration(&self) -> LineDecoration {
        let kind = match self.severity {
            DiagnosticSeverity::Error => DecorationKind::ErrorSquiggle,
            DiagnosticSeverity::Warning => DecorationKind::WarningSquiggle,
            DiagnosticSeverity::Information => DecorationKind::InfoSquiggle,
            DiagnosticSeverity::Hint => DecorationKind::HintSquiggle,
        };
        LineDecoration {
            range: self.range,
            kind,
            message: Some(self.message.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecorationKind {
    CurrentLine,
    SelectionHighlight,
    WordHighlight,
    ErrorSquiggle,
    WarningSquiggle,
    InfoSquiggle,
    HintSquiggle,
    Breakpoint,
    GitAdded,
    GitModified,
    GitDeleted,
    QuickFix,
    LinkedEditing,
    Custom(String),
}

#[derive(Debug, Clone)]
pub struct LineDecoration {
    pub range: Range,
    pub kind: DecorationKind,
    pub message: Option<String>,
}

/// VS Code-compatible `TextEditorDecorationType` handle pairing a key with render options.
#[derive(Debug, Clone, PartialEq)]
pub struct TextEditorDecorationType {
    pub key: String,
    pub options: DecorationTypeOptions,
}

impl TextEditorDecorationType {
    pub fn new(key: impl Into<String>, options: DecorationTypeOptions) -> Self {
        Self {
            key: key.into(),
            options,
        }
    }

    pub fn from_vscode_json(key: impl Into<String>, value: &serde_json::Value) -> Self {
        Self {
            key: key.into(),
            options: DecorationTypeOptions::from_vscode_json(value),
        }
    }
}

/// Marker projected into the vertical Overview Ruler scrollbar lane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewRulerMarker {
    pub line: usize,
    pub color: Rgba,
    /// Lane bitmask: 1 = Left, 2 = Center, 4 = Right, 7 = Full.
    pub lane: u8,
}

#[derive(Debug, Clone, Default)]
pub struct DecorationModel {
    decorations: Vec<LineDecoration>,
    types: BTreeMap<String, TextEditorDecorationType>,
    typed_decorations: BTreeMap<String, Vec<EditorDecorationItem>>,
}

impl DecorationModel {
    pub fn new() -> Self {
        Self {
            decorations: Vec::new(),
            types: BTreeMap::new(),
            typed_decorations: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, decoration: LineDecoration) {
        self.decorations.push(decoration);
    }

    pub fn clear(&mut self) {
        self.decorations.clear();
    }

    pub fn clear_all(&mut self) {
        self.decorations.clear();
        self.typed_decorations.clear();
    }

    pub fn len(&self) -> usize {
        self.decorations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.decorations.is_empty() && self.typed_decorations.is_empty()
    }

    pub fn all(&self) -> &[LineDecoration] {
        &self.decorations
    }

    pub fn for_line(&self, line: usize) -> Vec<&LineDecoration> {
        self.decorations
            .iter()
            .filter(|d| d.range.start.line <= line && d.range.end.line >= line)
            .collect()
    }

    pub fn register_type(&mut self, decoration_type: TextEditorDecorationType) {
        self.types
            .insert(decoration_type.key.clone(), decoration_type);
    }

    pub fn register_type_options(
        &mut self,
        key: impl Into<String>,
        options: DecorationTypeOptions,
    ) {
        let key = key.into();
        self.types
            .insert(key.clone(), TextEditorDecorationType { key, options });
    }

    pub fn remove_type(&mut self, key: &str) {
        self.types.remove(key);
        self.typed_decorations.remove(key);
    }

    pub fn decoration_type(&self, key: &str) -> Option<&TextEditorDecorationType> {
        self.types.get(key)
    }

    pub fn decoration_types(&self) -> &BTreeMap<String, TextEditorDecorationType> {
        &self.types
    }

    pub fn set_type_decorations(
        &mut self,
        key: impl Into<String>,
        items: Vec<EditorDecorationItem>,
    ) {
        let key = key.into();
        if items.is_empty() {
            self.typed_decorations.remove(&key);
        } else {
            self.typed_decorations.insert(key, items);
        }
    }

    pub fn type_decorations(&self, key: &str) -> &[EditorDecorationItem] {
        self.typed_decorations
            .get(key)
            .map_or(&[], Vec::as_slice)
    }

    pub fn all_typed_decorations(&self) -> &BTreeMap<String, Vec<EditorDecorationItem>> {
        &self.typed_decorations
    }

    pub fn clear_typed_decorations(&mut self) {
        self.typed_decorations.clear();
    }

    pub fn typed_decoration_count(&self) -> usize {
        self.typed_decorations.values().map(Vec::len).sum()
    }

    pub fn has_typed_decorations(&self) -> bool {
        !self.typed_decorations.is_empty()
    }

    /// Return resolved `(item, effective_options)` pairs intersecting `line`.
    pub fn typed_for_line(&self, line: usize) -> Vec<(&EditorDecorationItem, DecorationTypeOptions)> {
        let mut out = Vec::new();
        for (dec_key, items) in &self.typed_decorations {
            let base_opts = self
                .types
                .get(dec_key)
                .map(|t| t.options.clone())
                .unwrap_or_default();
            for item in items {
                if line < item.range.start.line || line > item.range.end.line {
                    continue;
                }
                let eff = match &item.render_options_override {
                    Some(ovr) => base_opts.merge_override(ovr),
                    None => base_opts.clone(),
                };
                out.push((item, eff));
            }
        }
        out
    }

    /// Collect Overview Ruler markers defined by registered `TextEditorDecorationType` items.
    pub fn overview_ruler_markers(&self) -> Vec<OverviewRulerMarker> {
        let mut out = Vec::new();
        for (dec_key, items) in &self.typed_decorations {
            let base_opts = self.types.get(dec_key).map(|t| &t.options);
            for item in items {
                let ruler_color = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.overview_ruler_color)
                    .or_else(|| base_opts.and_then(|b| b.overview_ruler_color));
                let Some(color) = ruler_color else {
                    continue;
                };
                let lane = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.overview_ruler_lane)
                    .or_else(|| base_opts.and_then(|b| b.overview_ruler_lane))
                    .unwrap_or(7);
                let opacity = item
                    .render_options_override
                    .as_ref()
                    .and_then(|o| o.opacity)
                    .or_else(|| base_opts.and_then(|b| b.opacity));
                out.push(OverviewRulerMarker {
                    line: item.range.start.line,
                    color: apply_opacity(color, opacity),
                    lane,
                });
            }
        }
        out
    }
}

/// Controls virtual indentation applied to soft-wrapped continuation rows (VS Code `editor.wrappingIndent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WrappingIndent {
    /// Continuation lines start at column 0.
    None,
    /// Continuation lines match the wrapped line's leading indentation (VS Code default).
    #[default]
    Same,
    /// Continuation lines indent one tab stop further than the wrapped line's leading indentation.
    Indent,
    /// Continuation lines indent two tab stops further than the wrapped line's leading indentation.
    DeepIndent,
}

impl WrappingIndent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Same => "same",
            Self::Indent => "indent",
            Self::DeepIndent => "deepIndent",
        }
    }

    pub fn from_setting_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "same" => Some(Self::Same),
            "indent" => Some(Self::Indent),
            "deepindent" | "deep_indent" | "deep-indent" => Some(Self::DeepIndent),
            _ => None,
        }
    }
}

/// A single visual row slice belonging to a logical buffer line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapSegment {
    pub buffer_line: usize,
    pub visual_row: usize,
    pub is_first_segment: bool,
    pub is_last_segment: bool,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub utf16_start: usize,
    pub utf16_end: usize,
    /// Virtual hanging indent (in monospace display columns) prepended before this continuation row.
    pub wrapped_indent_cols: usize,
}

/// Compute visual display width of a slice starting at display column `start_col`, honoring
/// `unicode-width` wide/CJK grapheme widths and `tab_size` tab stops.
pub fn slice_display_width_from_col(s: &str, start_col: usize, tab_size: usize) -> usize {
    let tab_sz = tab_size.max(1);
    let mut col = start_col;
    for g in s.graphemes(true) {
        col += grapheme_width_at_col(g, col, tab_sz);
    }
    col - start_col
}

#[inline]
fn grapheme_width_at_col(g: &str, current_col: usize, tab_size: usize) -> usize {
    if g == "\t" {
        let tab_sz = tab_size.max(1);
        tab_sz - (current_col % tab_sz)
    } else {
        UnicodeWidthStr::width(g)
    }
}

/// Convert a UTF-16 column inside a line slice to a visual display column, honoring
/// `unicode-width` and `tab_size` tab stops starting from `start_col`.
pub fn utf16_col_to_tab_display_col(
    s: &str,
    utf16_col: usize,
    start_col: usize,
    tab_size: usize,
) -> usize {
    let tab_sz = tab_size.max(1);
    let mut utf16_acc = 0usize;
    let mut col = start_col;
    for g in s.graphemes(true) {
        let g_u16: usize = g.chars().map(char::len_utf16).sum();
        if utf16_acc + g_u16 > utf16_col {
            break;
        }
        utf16_acc += g_u16;
        col += grapheme_width_at_col(g, col, tab_sz);
        if utf16_acc == utf16_col {
            break;
        }
    }
    col - start_col
}

/// Convert a target visual display column within a line slice (starting at `start_col`)
/// back to the nearest non-exceeding grapheme-aligned UTF-16 column.
pub fn tab_display_col_to_utf16_col(
    s: &str,
    target_rel_display_col: usize,
    start_col: usize,
    tab_size: usize,
) -> usize {
    let tab_sz = tab_size.max(1);
    let mut col = start_col;
    let target_abs = start_col.saturating_add(target_rel_display_col);
    let mut utf16_acc = 0usize;
    for g in s.graphemes(true) {
        let gw = grapheme_width_at_col(g, col, tab_sz);
        if col + gw > target_abs {
            break;
        }
        col += gw;
        utf16_acc += g.chars().map(char::len_utf16).sum::<usize>();
    }
    utf16_acc
}

fn leading_whitespace_display_cols(line: &str, tab_size: usize) -> usize {
    let tab_sz = tab_size.max(1);
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == ' ' {
            col += 1;
        } else if ch == '\t' {
            col += tab_sz - (col % tab_sz);
        } else {
            break;
        }
    }
    col
}

pub fn identity_segment(line_idx: usize, line_content: &str) -> WrapSegment {
    let bytes = line_content.as_bytes();
    let total_chars = bytes.iter().filter(|&&b| b & 0xC0 != 0x80).count();
    let total_utf16 = crate::model::piece_table::utf16_len_of_utf8(bytes);
    WrapSegment {
        buffer_line: line_idx,
        visual_row: line_idx,
        is_first_segment: true,
        is_last_segment: true,
        byte_start: 0,
        byte_end: line_content.len(),
        char_start: 0,
        char_end: total_chars,
        utf16_start: 0,
        utf16_end: total_utf16,
        wrapped_indent_cols: 0,
    }
}

/// Soft-wrap a single buffer line using display width (`unicode-width` + tab stops) and `WrappingIndent`.
pub fn wrap_line_segments_with_options(
    line_idx: usize,
    line_content: &str,
    max_cols: Option<usize>,
    wrapping_indent: WrappingIndent,
    tab_size: usize,
) -> Vec<WrapSegment> {
    let Some(max_c) = max_cols.map(|c| c.max(1)) else {
        return vec![identity_segment(line_idx, line_content)];
    };
    if line_content.is_empty() {
        return vec![identity_segment(line_idx, line_content)];
    }

    let tab_sz = tab_size.max(1);
    let leading_indent = leading_whitespace_display_cols(line_content, tab_sz);
    let raw_cont_indent = match wrapping_indent {
        WrappingIndent::None => 0,
        WrappingIndent::Same => leading_indent,
        WrappingIndent::Indent => leading_indent.saturating_add(tab_sz),
        WrappingIndent::DeepIndent => leading_indent.saturating_add(tab_sz.saturating_mul(2)),
    };
    // Always preserve at least 2 display columns of text budget on continuation lines so even
    // double-width CJK characters fit without degenerate zero-progress splits.
    let cont_indent = if max_c > 2 {
        raw_cont_indent.min(max_c - 2)
    } else {
        0
    };

    let mut segments = Vec::new();
    let mut seg_start_byte = 0usize;
    let mut seg_start_char = 0usize;
    let mut seg_start_utf16 = 0usize;
    let mut cur_seg_indent = 0usize;
    let mut seg_col = 0usize;
    let mut last_break: Option<(usize, usize, usize)> = None;
    let mut seen_non_ws = false;

    let mut char_idx = 0usize;
    let mut utf16_idx = 0usize;

    for (byte_idx, grapheme) in line_content.grapheme_indices(true) {
        let mut gw = grapheme_width_at_col(grapheme, seg_col, tab_sz);
        if seg_col + gw > max_c && byte_idx > seg_start_byte {
            let (split_byte, split_char, split_utf16) = match last_break {
                Some((lb_b, lb_c, lb_u)) if lb_b > seg_start_byte => (lb_b, lb_c, lb_u),
                _ => (byte_idx, char_idx, utf16_idx),
            };
            segments.push(WrapSegment {
                buffer_line: line_idx,
                visual_row: 0,
                is_first_segment: segments.is_empty(),
                is_last_segment: false,
                byte_start: seg_start_byte,
                byte_end: split_byte,
                char_start: seg_start_char,
                char_end: split_char,
                utf16_start: seg_start_utf16,
                utf16_end: split_utf16,
                wrapped_indent_cols: cur_seg_indent,
            });
            cur_seg_indent = cont_indent;
            seg_start_byte = split_byte;
            seg_start_char = split_char;
            seg_start_utf16 = split_utf16;
            seg_col = cur_seg_indent
                + slice_display_width_from_col(
                    &line_content[seg_start_byte..byte_idx],
                    cur_seg_indent,
                    tab_sz,
                );
            seen_non_ws = line_content[seg_start_byte..byte_idx]
                .chars()
                .any(|c| !c.is_whitespace());
            if let Some((lb_b, _, _)) = last_break {
                if lb_b <= seg_start_byte {
                    last_break = None;
                }
            }
            gw = grapheme_width_at_col(grapheme, seg_col, tab_sz);
            if seg_col + gw > max_c && byte_idx > seg_start_byte {
                segments.push(WrapSegment {
                    buffer_line: line_idx,
                    visual_row: 0,
                    is_first_segment: false,
                    is_last_segment: false,
                    byte_start: seg_start_byte,
                    byte_end: byte_idx,
                    char_start: seg_start_char,
                    char_end: char_idx,
                    utf16_start: seg_start_utf16,
                    utf16_end: utf16_idx,
                    wrapped_indent_cols: cur_seg_indent,
                });
                seg_start_byte = byte_idx;
                seg_start_char = char_idx;
                seg_start_utf16 = utf16_idx;
                seg_col = cur_seg_indent;
                last_break = None;
                seen_non_ws = false;
                gw = grapheme_width_at_col(grapheme, seg_col, tab_sz);
            }
        }

        let g_chars = grapheme.chars().count();
        let g_u16: usize = grapheme.chars().map(char::len_utf16).sum();
        let next_byte = byte_idx + grapheme.len();
        let next_char = char_idx + g_chars;
        let next_utf16 = utf16_idx + g_u16;

        if grapheme.chars().all(char::is_whitespace) {
            if seen_non_ws {
                last_break = Some((next_byte, next_char, next_utf16));
            }
        } else {
            seen_non_ws = true;
        }

        seg_col += gw;
        char_idx = next_char;
        utf16_idx = next_utf16;
    }

    segments.push(WrapSegment {
        buffer_line: line_idx,
        visual_row: 0,
        is_first_segment: segments.is_empty(),
        is_last_segment: true,
        byte_start: seg_start_byte,
        byte_end: line_content.len(),
        char_start: seg_start_char,
        char_end: char_idx,
        utf16_start: seg_start_utf16,
        utf16_end: utf16_idx,
        wrapped_indent_cols: cur_seg_indent,
    });

    segments
}

/// Convenience wrapper with `WrappingIndent::None` and default `tab_size = 4`.
pub fn wrap_line_segments(
    line_idx: usize,
    line_content: &str,
    max_cols: Option<usize>,
) -> Vec<WrapSegment> {
    wrap_line_segments_with_options(line_idx, line_content, max_cols, WrappingIndent::None, 4)
}

/// Cached, incrementally updatable mapping between logical buffer lines and folded /
/// soft-wrapped visual rows.
#[derive(Debug, Clone)]
pub struct VisualLayout {
    identity: bool,
    line_count: usize,
    max_cols: Option<usize>,
    wrapping_indent: WrappingIndent,
    tab_size: usize,
    large_byte_threshold: usize,
    large_line_threshold: usize,
    segments: Vec<WrapSegment>,
}

impl VisualLayout {
    pub fn build(buf: &PieceTable, folding: &FoldingModel, max_cols: Option<usize>) -> Self {
        Self::build_with_options(
            buf,
            folding,
            max_cols,
            WrappingIndent::Same,
            4,
            crate::LARGE_FILE_BYTE_THRESHOLD,
            crate::LARGE_FILE_LINE_THRESHOLD,
        )
    }

    pub fn build_with_thresholds(
        buf: &PieceTable,
        folding: &FoldingModel,
        max_cols: Option<usize>,
        large_byte_threshold: usize,
        large_line_threshold: usize,
    ) -> Self {
        Self::build_with_options(
            buf,
            folding,
            max_cols,
            WrappingIndent::Same,
            4,
            large_byte_threshold,
            large_line_threshold,
        )
    }

    pub fn build_with_options(
        buf: &PieceTable,
        folding: &FoldingModel,
        max_cols: Option<usize>,
        wrapping_indent: WrappingIndent,
        tab_size: usize,
        large_byte_threshold: usize,
        large_line_threshold: usize,
    ) -> Self {
        let line_count = buf.line_count();
        let tab_sz = tab_size.max(1);
        let is_large = buf.len() >= large_byte_threshold || line_count >= large_line_threshold;
        if (max_cols.is_none() && !folding.has_collapsed()) || is_large {
            return Self {
                identity: true,
                line_count,
                max_cols,
                wrapping_indent,
                tab_size: tab_sz,
                large_byte_threshold,
                large_line_threshold,
                segments: Vec::new(),
            };
        }

        let mut segments = Vec::with_capacity(line_count);
        let mut visual_row = 0usize;
        for line_idx in 0..line_count {
            if folding.is_line_hidden(line_idx) {
                continue;
            }
            let line_content = buf.get_line_content(line_idx).unwrap_or_default();
            let line_segs = wrap_line_segments_with_options(
                line_idx,
                &line_content,
                max_cols,
                wrapping_indent,
                tab_sz,
            );
            for mut seg in line_segs {
                seg.visual_row = visual_row;
                visual_row += 1;
                segments.push(seg);
            }
        }
        Self {
            identity: false,
            line_count,
            max_cols,
            wrapping_indent,
            tab_size: tab_sz,
            large_byte_threshold,
            large_line_threshold,
            segments,
        }
    }

    /// Incrementally re-wrap only the modified logical line range `[start_line .. old_end_excl)`
    /// replaced by `[start_line .. new_end_excl)` without rebuilding unaffected lines.
    pub fn update_line_range(
        &mut self,
        buf: &PieceTable,
        folding: &FoldingModel,
        start_line: usize,
        old_end_excl: usize,
        new_end_excl: usize,
    ) {
        let new_total_lines = buf.line_count();
        let is_large = buf.len() >= self.large_byte_threshold
            || new_total_lines >= self.large_line_threshold;
        if (self.max_cols.is_none() && !folding.has_collapsed()) || is_large {
            self.identity = true;
            self.line_count = new_total_lines;
            self.segments.clear();
            return;
        }
        if self.identity {
            *self = Self::build_with_options(
                buf,
                folding,
                self.max_cols,
                self.wrapping_indent,
                self.tab_size,
                self.large_byte_threshold,
                self.large_line_threshold,
            );
            return;
        }

        let old_seg_start = self
            .segments
            .partition_point(|s| s.buffer_line < start_line);
        let old_seg_end = self
            .segments
            .partition_point(|s| s.buffer_line < old_end_excl);

        let mut replacement = Vec::new();
        let clamped_new_end = new_end_excl.min(new_total_lines);
        for line_idx in start_line..clamped_new_end {
            if folding.is_line_hidden(line_idx) {
                continue;
            }
            let line_content = buf.get_line_content(line_idx).unwrap_or_default();
            replacement.extend(wrap_line_segments_with_options(
                line_idx,
                &line_content,
                self.max_cols,
                self.wrapping_indent,
                self.tab_size,
            ));
        }

        let line_delta = new_end_excl as isize - old_end_excl as isize;
        let old_seg_count = old_seg_end - old_seg_start;
        let new_seg_count = replacement.len();

        // Fast path: same line count and same wrapped segment count (most single-line edits!)
        if line_delta == 0 && old_seg_count == new_seg_count {
            for (i, mut seg) in replacement.into_iter().enumerate() {
                seg.visual_row = old_seg_start + i;
                self.segments[old_seg_start + i] = seg;
            }
            self.line_count = new_total_lines;
            return;
        }

        self.segments
            .splice(old_seg_start..old_seg_end, replacement);

        // Update visual_row (and buffer_line for tail segments)
        let tail_start = old_seg_start + new_seg_count;
        for (idx, seg) in self.segments[old_seg_start..].iter_mut().enumerate() {
            let abs_idx = old_seg_start + idx;
            seg.visual_row = abs_idx;
            if abs_idx >= tail_start && line_delta != 0 {
                seg.buffer_line = (seg.buffer_line as isize + line_delta).max(0) as usize;
            }
        }
        self.line_count = new_total_lines;
    }

    pub fn is_identity(&self) -> bool {
        self.identity
    }

    pub fn total_rows(&self) -> usize {
        if self.identity {
            self.line_count
        } else {
            self.segments.len()
        }
    }

    pub fn segment_at(&self, visual_row: usize, buf: &PieceTable) -> Option<WrapSegment> {
        if self.identity {
            if visual_row >= self.line_count {
                return None;
            }
            let content = buf.get_line_content(visual_row).unwrap_or_default();
            Some(identity_segment(visual_row, &content))
        } else {
            self.segments.get(visual_row).cloned()
        }
    }

    pub fn segments_in_range(
        &self,
        start_row: usize,
        end_row: usize,
        buf: &PieceTable,
    ) -> Vec<WrapSegment> {
        if self.identity {
            let end = end_row.min(self.line_count);
            let start = start_row.min(end);
            (start..end)
                .map(|line_idx| {
                    let content = buf.get_line_content(line_idx).unwrap_or_default();
                    identity_segment(line_idx, &content)
                })
                .collect()
        } else {
            let end = end_row.min(self.segments.len());
            let start = start_row.min(end);
            self.segments[start..end].to_vec()
        }
    }

    /// Return the [`WrapSegment`] containing `pos` in O(log N) time.
    pub fn segment_for_buffer_pos(
        &self,
        pos: Position,
        buf: &PieceTable,
        folding: &FoldingModel,
    ) -> Option<WrapSegment> {
        let (eff_line, eff_col) = if folding.is_line_hidden(pos.line) {
            let header = folding.enclosing_collapsed_start(pos.line).unwrap_or(pos.line);
            let h_len = buf
                .get_line_content(header)
                .map_or(0, |l| l.chars().map(char::len_utf16).sum());
            (header, h_len)
        } else {
            (pos.line, pos.column)
        };

        if self.identity {
            if eff_line >= self.line_count {
                return None;
            }
            let content = buf.get_line_content(eff_line).unwrap_or_default();
            return Some(identity_segment(eff_line, &content));
        }

        let start_idx = self.segments.partition_point(|s| s.buffer_line < eff_line);
        for seg in &self.segments[start_idx..] {
            if seg.buffer_line != eff_line {
                break;
            }
            if seg.is_last_segment || eff_col < seg.utf16_end {
                return Some(seg.clone());
            }
        }
        self.segments.last().cloned()
    }

    pub fn buffer_pos_to_visual(
        &self,
        pos: Position,
        buf: &PieceTable,
        folding: &FoldingModel,
    ) -> (usize, usize) {
        let (eff_line, eff_col) = if folding.is_line_hidden(pos.line) {
            let header = folding.enclosing_collapsed_start(pos.line).unwrap_or(pos.line);
            let h_len = buf
                .get_line_content(header)
                .map_or(0, |l| l.chars().map(char::len_utf16).sum());
            (header, h_len)
        } else {
            (pos.line, pos.column)
        };

        let line_content = buf.get_line_content(eff_line).unwrap_or_default();

        if self.identity {
            let display_col = utf16_col_to_display_col(&line_content, eff_col);
            return (eff_line.min(self.line_count.saturating_sub(1)), display_col);
        }

        let start_idx = self.segments.partition_point(|s| s.buffer_line < eff_line);
        for seg in &self.segments[start_idx..] {
            if seg.buffer_line != eff_line {
                break;
            }
            if seg.is_last_segment || eff_col < seg.utf16_end {
                let seg_slice = line_content
                    .get(seg.byte_start..seg.byte_end)
                    .unwrap_or_default();
                let rel_utf16 = eff_col.saturating_sub(seg.utf16_start);
                let rel_disp = utf16_col_to_tab_display_col(
                    seg_slice,
                    rel_utf16,
                    seg.wrapped_indent_cols,
                    self.tab_size,
                );
                return (seg.visual_row, seg.wrapped_indent_cols + rel_disp);
            }
        }

        if let Some(last) = self.segments.last() {
            (last.visual_row, 0)
        } else {
            (0, 0)
        }
    }

    pub fn visual_to_buffer_pos(
        &self,
        visual_row: usize,
        visual_display_col: usize,
        buf: &PieceTable,
    ) -> Position {
        let total = self.total_rows();
        if total == 0 {
            return Position::new(0, 0);
        }
        let clamped_row = visual_row.min(total - 1);
        let Some(seg) = self.segment_at(clamped_row, buf) else {
            return Position::new(0, 0);
        };
        let line_content = buf.get_line_content(seg.buffer_line).unwrap_or_default();
        let seg_slice = line_content
            .get(seg.byte_start..seg.byte_end)
            .unwrap_or_default();
        if self.identity {
            let rel_utf16 = display_col_to_utf16_col(seg_slice, visual_display_col);
            return Position::new(seg.buffer_line, seg.utf16_start + rel_utf16);
        }
        let rel_disp = visual_display_col.saturating_sub(seg.wrapped_indent_cols);
        let mut rel_utf16 = tab_display_col_to_utf16_col(
            seg_slice,
            rel_disp,
            seg.wrapped_indent_cols,
            self.tab_size,
        );
        // On a non-last segment, keep column strictly inside this visual row so repeated
        // vertical navigation does not jump onto the next wrapped continuation row.
        if !seg.is_last_segment && seg.utf16_start + rel_utf16 >= seg.utf16_end {
            let last_char_u16 = seg_slice.chars().next_back().map_or(0, char::len_utf16);
            rel_utf16 = (seg.utf16_end - seg.utf16_start).saturating_sub(last_char_u16);
        }
        Position::new(seg.buffer_line, seg.utf16_start + rel_utf16)
    }

    pub fn visual_scroll_to_buffer_scroll(&self, scroll_top: f32) -> f32 {
        if self.identity || self.segments.is_empty() {
            return scroll_top;
        }
        let safe = if scroll_top.is_finite() {
            scroll_top.max(0.0)
        } else {
            0.0
        };
        let row = (safe.floor().clamp(0.0, usize::MAX as f32) as usize)
            .min(self.segments.len().saturating_sub(1));
        self.segments[row].buffer_line as f32
    }

    pub fn buffer_scroll_to_visual_scroll(&self, buf_scroll: f32) -> f32 {
        if self.identity || self.segments.is_empty() {
            return buf_scroll;
        }
        let safe = if buf_scroll.is_finite() {
            buf_scroll.max(0.0)
        } else {
            0.0
        };
        let target_line = safe.floor().clamp(0.0, usize::MAX as f32) as usize;
        let idx = self
            .segments
            .partition_point(|s| s.buffer_line < target_line);
        if let Some(seg) = self.segments.get(idx) {
            seg.visual_row as f32
        } else {
            self.segments.last().map_or(0.0, |s| s.visual_row as f32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::Position;

    #[test]
    fn test_decoration_model_types_and_overview_ruler_markers() {
        let mut model = DecorationModel::new();
        assert!(model.is_empty());
        assert!(!model.has_typed_decorations());

        let dec_type = TextEditorDecorationType::from_vscode_json(
            "highlight-key",
            &serde_json::json!({
                "backgroundColor": "#33669980",
                "overviewRulerColor": "#ff5500",
                "overviewRulerLane": 4,
                "isWholeLine": true
            }),
        );
        model.register_type(dec_type);
        model.set_type_decorations(
            "highlight-key",
            vec![EditorDecorationItem {
                range: Range::new(Position::new(2, 0), Position::new(2, 5)),
                hover_message: Some("note".to_string()),
                render_options_override: None,
            }],
        );
        assert!(model.has_typed_decorations());
        assert_eq!(model.typed_for_line(2).len(), 1);
        assert!(model.typed_for_line(0).is_empty());

        let markers = model.overview_ruler_markers();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].line, 2);
        assert_eq!(markers[0].lane, 4);

        model.add(LineDecoration {
            range: Range::new(Position::new(1, 0), Position::new(1, 4)),
            kind: DecorationKind::GitModified,
            message: None,
        });
        assert_eq!(model.for_line(1).len(), 1);
        model.remove_type("highlight-key");
        assert!(!model.has_typed_decorations());
    }

    #[test]
    fn test_word_wrap_cjk_tabs_wrapping_indent_and_incremental_update() {
        // CJK double-width chars: each ideograph occupies 2 monospace display columns
        let segs_cjk = wrap_line_segments_with_options(
            0,
            "你好世界中文测试",
            Some(6),
            WrappingIndent::None,
            4,
        );
        // 8 CJK chars * 2 cols = 16 cols -> wraps into 3 rows of 3, 3, 2 chars (6, 6, 4 cols)
        assert_eq!(segs_cjk.len(), 3);
        assert_eq!(&"你好世界中文测试"[segs_cjk[0].byte_start..segs_cjk[0].byte_end], "你好世");
        assert_eq!(&"你好世界中文测试"[segs_cjk[1].byte_start..segs_cjk[1].byte_end], "界中文");
        assert_eq!(&"你好世界中文测试"[segs_cjk[2].byte_start..segs_cjk[2].byte_end], "测试");

        // Tab-stop width wrapping (`\t` advances to next multiple of 4)
        let segs_tab = wrap_line_segments_with_options(
            0,
            "\tabcdefgh",
            Some(8),
            WrappingIndent::None,
            4,
        );
        assert_eq!(segs_tab.len(), 2);
        assert_eq!(&"\tabcdefgh"[segs_tab[0].byte_start..segs_tab[0].byte_end], "\tabcd");
        assert_eq!(&"\tabcdefgh"[segs_tab[1].byte_start..segs_tab[1].byte_end], "efgh");

        // WrappingIndent modes: None (0), Same (4), Indent (8), DeepIndent (12)
        let indented = "    alpha bravo charlie delta echo";
        for (mode, expected_indent) in [
            (WrappingIndent::None, 0usize),
            (WrappingIndent::Same, 4usize),
            (WrappingIndent::Indent, 8usize),
            (WrappingIndent::DeepIndent, 12usize),
        ] {
            let segs = wrap_line_segments_with_options(0, indented, Some(20), mode, 4);
            assert!(segs.len() >= 2, "expected wrap for {mode:?}");
            assert_eq!(segs[0].wrapped_indent_cols, 0);
            assert_eq!(segs[1].wrapped_indent_cols, expected_indent);
        }

        // Incremental update matches full rebuild
        let mut buf = PieceTable::from_str("    alpha bravo charlie delta\nsecond line\nthird line");
        let folding = FoldingModel::new();
        let mut layout = VisualLayout::build_with_options(
            &buf,
            &folding,
            Some(16),
            WrappingIndent::Same,
            4,
            crate::LARGE_FILE_BYTE_THRESHOLD,
            crate::LARGE_FILE_LINE_THRESHOLD,
        );
        let row_count_before = layout.total_rows();
        assert!(row_count_before > 3);
        let line1_start = buf.position_to_offset(1, 0);
        buf.insert(line1_start, "extra long inserted words ");
        layout.update_line_range(&buf, &folding, 1, 2, 2);
        let fresh = VisualLayout::build_with_options(
            &buf,
            &folding,
            Some(16),
            WrappingIndent::Same,
            4,
            crate::LARGE_FILE_BYTE_THRESHOLD,
            crate::LARGE_FILE_LINE_THRESHOLD,
        );
        assert_eq!(layout.total_rows(), fresh.total_rows());
        for r in 0..fresh.total_rows() {
            assert_eq!(layout.segment_at(r, &buf), fresh.segment_at(r, &buf));
        }
    }
}
