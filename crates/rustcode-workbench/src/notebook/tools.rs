//! Notebook Outline, Notebook Diff View, LSP notebookDocument sync events, and
//! Cell Debugging breakpoint mapping (`cell_index:line` <-> `vscode-notebook-cell:` URI).

use super::{CellKind, NotebookCell, NotebookDocument};
use rustcode_editor::{myers_diff, DiffChange, DiffOpKind, EditOp};
pub use rustcode_ext_host::notebook::{notebook_cell_uri, parse_notebook_cell_uri};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, Point, Quad, Rect, Scene, View,
    WorkbenchThemeStyles,
};
use rustcode_protocols::lsp::{
    DidOpenNotebookDocumentParams, NotebookCell as LspNotebookCell,
    NotebookCellKind as LspNotebookCellKind, NotebookDocument as LspNotebookDocument,
    TextDocumentItem,
};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// LSP Notebook Document Sync Events
// ---------------------------------------------------------------------------

/// Outbound LSP sync notification descriptor queued by [`super::NotebookEditorView`]
/// for `p7-wiring` to forward to `LspClient::notebook_did_open/change/save/close`.
#[derive(Debug, Clone, PartialEq)]
pub enum NotebookCellLspEvent {
    DidOpenNotebook {
        notebook_uri: String,
        version: i32,
        cell_uris: Vec<String>,
    },
    DidChangeCellText {
        notebook_uri: String,
        cell_uri: String,
        cell_id: String,
        cell_index: usize,
        version: i32,
        text: String,
    },
    DidChangeStructure {
        notebook_uri: String,
        version: i32,
        cell_count: usize,
    },
    DidSaveNotebook {
        notebook_uri: String,
    },
    DidCloseNotebook {
        notebook_uri: String,
    },
}

/// Build an LSP 3.17 `DidOpenNotebookDocumentParams` payload for `doc`.
pub fn build_lsp_did_open_params(doc: &NotebookDocument) -> DidOpenNotebookDocumentParams {
    let lang = doc.language();
    let mut cells = Vec::with_capacity(doc.cells.len());
    let mut cell_text_documents = Vec::with_capacity(doc.cells.len());
    let version = (doc.revision.min(i32::MAX as u64)) as i32;

    for cell in &doc.cells {
        let cell_uri = notebook_cell_uri(&doc.uri, &cell.id);
        let (kind, cell_lang) = match cell.kind {
            CellKind::Code => (LspNotebookCellKind::Code, lang.to_string()),
            CellKind::Markdown => (LspNotebookCellKind::Markup, "markdown".to_string()),
            CellKind::Raw => (LspNotebookCellKind::Markup, "plaintext".to_string()),
        };
        cells.push(LspNotebookCell {
            kind,
            document: cell_uri.clone(),
            metadata: Some(cell.metadata.clone()),
            execution_summary: None,
        });
        cell_text_documents.push(TextDocumentItem {
            uri: cell_uri,
            language_id: cell_lang,
            version,
            text: cell.source.clone(),
        });
    }

    DidOpenNotebookDocumentParams {
        notebook_document: LspNotebookDocument {
            uri: doc.uri.clone(),
            notebook_type: "jupyter-notebook".to_string(),
            version,
            metadata: Some(doc.metadata.clone()),
            cells,
        },
        cell_text_documents,
    }
}

// ---------------------------------------------------------------------------
// Notebook Outline (Markdown Headings + Code Symbols)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineEntryKind {
    Heading(u8),
    Function,
    Class,
    Struct,
    Enum,
    Trait,
    Module,
    Constant,
}

impl OutlineEntryKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Heading(1) => "H1",
            Self::Heading(2) => "H2",
            Self::Heading(3) => "H3",
            Self::Heading(_) => "H",
            Self::Function => "fn",
            Self::Class => "cls",
            Self::Struct => "str",
            Self::Enum => "enm",
            Self::Trait => "trt",
            Self::Module => "mod",
            Self::Constant => "val",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotebookOutlineEntry {
    pub cell_index: usize,
    pub cell_id: String,
    /// 0-based line index inside the cell.
    pub line: usize,
    pub level: u8,
    pub kind: OutlineEntryKind,
    pub label: String,
}

/// Extract a hierarchical outline of Markdown headings (ignoring fenced code blocks)
/// and code symbols (Python, JS/TS, Rust) from `doc`.
pub fn extract_notebook_outline(doc: &NotebookDocument) -> Vec<NotebookOutlineEntry> {
    let lang = doc.language().to_ascii_lowercase();
    let mut entries = Vec::new();

    for (cell_idx, cell) in doc.cells.iter().enumerate() {
        match cell.kind {
            CellKind::Markdown => {
                let mut in_fence = false;
                for (line_idx, raw_line) in cell.source.lines().enumerate() {
                    let trimmed = raw_line.trim_start();
                    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                        in_fence = !in_fence;
                        continue;
                    }
                    if in_fence {
                        continue;
                    }
                    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
                    if (1..=6).contains(&hashes) {
                        let rest = &trimmed[hashes..];
                        if rest.starts_with(' ') || rest.starts_with('\t') {
                            let title = rest.trim().trim_end_matches('#').trim();
                            if !title.is_empty() {
                                entries.push(NotebookOutlineEntry {
                                    cell_index: cell_idx,
                                    cell_id: cell.id.clone(),
                                    line: line_idx,
                                    level: hashes as u8,
                                    kind: OutlineEntryKind::Heading(hashes as u8),
                                    label: title.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            CellKind::Code => {
                extract_code_symbols(cell_idx, cell, &lang, &mut entries);
            }
            CellKind::Raw => {}
        }
    }

    entries
}

fn take_ident(s: &str) -> Option<String> {
    let ident: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn extract_code_symbols(
    cell_idx: usize,
    cell: &NotebookCell,
    lang: &str,
    entries: &mut Vec<NotebookOutlineEntry>,
) {
    for (line_idx, raw_line) in cell.source.lines().enumerate() {
        let indent = raw_line.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let level: u8 = if indent == 0 { 1 } else { 2 };

        let matched: Option<(OutlineEntryKind, String)> = match lang {
            "python" | "py" => {
                if let Some(rest) = trimmed
                    .strip_prefix("async def ")
                    .or_else(|| trimmed.strip_prefix("def "))
                {
                    take_ident(rest).map(|n| (OutlineEntryKind::Function, n))
                } else if let Some(rest) = trimmed.strip_prefix("class ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Class, n))
                } else if indent == 0 {
                    // Top-level UPPER_CASE constant assignment
                    trimmed.split_once('=').and_then(|(lhs, rhs)| {
                        if rhs.starts_with('=') {
                            return None;
                        }
                        let name = lhs.trim();
                        if name.len() >= 2
                            && name
                                .chars()
                                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                            && name.chars().any(|c| c.is_ascii_uppercase())
                        {
                            Some((OutlineEntryKind::Constant, name.to_string()))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            }
            "javascript" | "typescript" | "js" | "ts" => {
                let s = trimmed.strip_prefix("export ").unwrap_or(trimmed);
                let s = s.strip_prefix("default ").unwrap_or(s);
                let s = s.strip_prefix("async ").unwrap_or(s);
                if let Some(rest) = s.strip_prefix("function ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Function, n))
                } else if let Some(rest) = s.strip_prefix("class ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Class, n))
                } else if let Some(rest) = s.strip_prefix("interface ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Trait, n))
                } else if let Some(rest) = s.strip_prefix("enum ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Enum, n))
                } else if let Some(rest) = s
                    .strip_prefix("const ")
                    .or_else(|| s.strip_prefix("let "))
                {
                    if indent == 0 && (rest.contains("=>") || rest.contains("function")) {
                        take_ident(rest).map(|n| (OutlineEntryKind::Function, n))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "rust" | "rs" => {
                let s = trimmed
                    .strip_prefix("pub(crate) ")
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .or_else(|| trimmed.strip_prefix("pub "))
                    .unwrap_or(trimmed);
                let s = s.strip_prefix("async ").unwrap_or(s);
                if let Some(rest) = s.strip_prefix("fn ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Function, n))
                } else if let Some(rest) = s.strip_prefix("struct ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Struct, n))
                } else if let Some(rest) = s.strip_prefix("enum ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Enum, n))
                } else if let Some(rest) = s.strip_prefix("trait ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Trait, n))
                } else if let Some(rest) = s.strip_prefix("mod ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Module, n))
                } else {
                    None
                }
            }
            _ => {
                if let Some(rest) = trimmed
                    .strip_prefix("def ")
                    .or_else(|| trimmed.strip_prefix("function "))
                    .or_else(|| trimmed.strip_prefix("fn "))
                {
                    take_ident(rest).map(|n| (OutlineEntryKind::Function, n))
                } else if let Some(rest) = trimmed.strip_prefix("class ") {
                    take_ident(rest).map(|n| (OutlineEntryKind::Class, n))
                } else {
                    None
                }
            }
        };

        if let Some((kind, label)) = matched {
            entries.push(NotebookOutlineEntry {
                cell_index: cell_idx,
                cell_id: cell.id.clone(),
                line: line_idx,
                level,
                kind,
                label,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Notebook Diff Model & View
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellDiffKind {
    Unchanged,
    Added,
    Removed,
    Modified {
        kind_changed: bool,
        source_changed: bool,
        outputs_changed: bool,
        metadata_changed: bool,
        attachments_changed: bool,
    },
}

#[derive(Debug, Clone)]
pub struct NotebookDiffEntry {
    pub kind: CellDiffKind,
    pub cell_id: String,
    pub original_index: Option<usize>,
    pub modified_index: Option<usize>,
    pub original_cell: Option<NotebookCell>,
    pub modified_cell: Option<NotebookCell>,
    pub line_diff: Vec<DiffChange>,
}

/// Cell-level diff comparing two [`NotebookDocument`] versions (by cell ID alignment + order).
#[derive(Debug, Clone)]
pub struct NotebookDiffModel {
    pub original_uri: String,
    pub modified_uri: String,
    pub notebook_metadata_changed: bool,
    pub entries: Vec<NotebookDiffEntry>,
    pub show_outputs_diff: bool,
    pub show_metadata_diff: bool,
    pub hide_unchanged: bool,
}

impl NotebookDiffModel {
    pub fn compute(original: &NotebookDocument, modified: &NotebookDocument) -> Self {
        let mut entries = Vec::new();
        let mut matched_mod: BTreeSet<usize> = BTreeSet::new();

        // Build lookup from modified cell id -> index for stable ID-based alignment.
        let mut mod_by_id: BTreeMap<&str, usize> = BTreeMap::new();
        for (mi, mcell) in modified.cells.iter().enumerate() {
            mod_by_id.entry(mcell.id.as_str()).or_insert(mi);
        }

        let mut next_unmatched_mod = 0usize;
        for (oi, ocell) in original.cells.iter().enumerate() {
            let match_idx = mod_by_id
                .get(ocell.id.as_str())
                .copied()
                .filter(|mi| !matched_mod.contains(mi));
            if let Some(mi) = match_idx {
                // Emit any newly added cells appearing before `mi`.
                while next_unmatched_mod < mi {
                    if !matched_mod.contains(&next_unmatched_mod)
                        && !original
                            .cells
                            .iter()
                            .any(|c| c.id == modified.cells[next_unmatched_mod].id)
                    {
                        let added = &modified.cells[next_unmatched_mod];
                        let line_diff = diff_text_lines("", &added.source);
                        entries.push(NotebookDiffEntry {
                            kind: CellDiffKind::Added,
                            cell_id: added.id.clone(),
                            original_index: None,
                            modified_index: Some(next_unmatched_mod),
                            original_cell: None,
                            modified_cell: Some(added.clone()),
                            line_diff,
                        });
                        matched_mod.insert(next_unmatched_mod);
                    }
                    next_unmatched_mod += 1;
                }
                matched_mod.insert(mi);
                let mcell = &modified.cells[mi];
                entries.push(diff_cell_pair(oi, ocell, mi, mcell));
            } else {
                let line_diff = diff_text_lines(&ocell.source, "");
                entries.push(NotebookDiffEntry {
                    kind: CellDiffKind::Removed,
                    cell_id: ocell.id.clone(),
                    original_index: Some(oi),
                    modified_index: None,
                    original_cell: Some(ocell.clone()),
                    modified_cell: None,
                    line_diff,
                });
            }
        }

        for (mi, mcell) in modified.cells.iter().enumerate() {
            if !matched_mod.contains(&mi) {
                let line_diff = diff_text_lines("", &mcell.source);
                entries.push(NotebookDiffEntry {
                    kind: CellDiffKind::Added,
                    cell_id: mcell.id.clone(),
                    original_index: None,
                    modified_index: Some(mi),
                    original_cell: None,
                    modified_cell: Some(mcell.clone()),
                    line_diff,
                });
            }
        }

        Self {
            original_uri: original.uri.clone(),
            modified_uri: modified.uri.clone(),
            notebook_metadata_changed: original.metadata != modified.metadata,
            entries,
            show_outputs_diff: true,
            show_metadata_diff: true,
            hide_unchanged: false,
        }
    }

    pub fn summary_counts(&self) -> (usize, usize, usize, usize) {
        let (mut added, mut removed, mut modified, mut unchanged) = (0, 0, 0, 0);
        for e in &self.entries {
            match e.kind {
                CellDiffKind::Added => added += 1,
                CellDiffKind::Removed => removed += 1,
                CellDiffKind::Modified { .. } => modified += 1,
                CellDiffKind::Unchanged => unchanged += 1,
            }
        }
        (added, removed, modified, unchanged)
    }
}

fn diff_text_lines(original: &str, modified: &str) -> Vec<DiffChange> {
    let old_lines: Vec<&str> = if original.is_empty() {
        Vec::new()
    } else {
        original.split('\n').collect()
    };
    let new_lines: Vec<&str> = if modified.is_empty() {
        Vec::new()
    } else {
        modified.split('\n').collect()
    };
    let ops = myers_diff(&old_lines, &new_lines);
    let mut changes = Vec::with_capacity(ops.len());
    let mut old_ln = 1usize;
    let mut new_ln = 1usize;
    for op in ops {
        match op {
            EditOp::Keep(line) => {
                changes.push(DiffChange {
                    kind: DiffOpKind::Equal,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    text: line.to_string(),
                });
                old_ln += 1;
                new_ln += 1;
            }
            EditOp::Delete(line) => {
                changes.push(DiffChange {
                    kind: DiffOpKind::Delete,
                    old_line: Some(old_ln),
                    new_line: None,
                    text: line.to_string(),
                });
                old_ln += 1;
            }
            EditOp::Insert(line) => {
                changes.push(DiffChange {
                    kind: DiffOpKind::Insert,
                    old_line: None,
                    new_line: Some(new_ln),
                    text: line.to_string(),
                });
                new_ln += 1;
            }
        }
    }
    changes
}

fn diff_cell_pair(
    oi: usize,
    ocell: &NotebookCell,
    mi: usize,
    mcell: &NotebookCell,
) -> NotebookDiffEntry {
    let kind_changed = ocell.kind != mcell.kind;
    let source_changed = ocell.source != mcell.source;
    let outputs_changed = ocell.outputs != mcell.outputs;
    let metadata_changed = ocell.metadata != mcell.metadata;
    let attachments_changed = ocell.attachments != mcell.attachments;

    let kind = if kind_changed
        || source_changed
        || outputs_changed
        || metadata_changed
        || attachments_changed
    {
        CellDiffKind::Modified {
            kind_changed,
            source_changed,
            outputs_changed,
            metadata_changed,
            attachments_changed,
        }
    } else {
        CellDiffKind::Unchanged
    };
    let line_diff = if source_changed {
        diff_text_lines(&ocell.source, &mcell.source)
    } else {
        Vec::new()
    };

    NotebookDiffEntry {
        kind,
        cell_id: mcell.id.clone(),
        original_index: Some(oi),
        modified_index: Some(mi),
        original_cell: Some(ocell.clone()),
        modified_cell: Some(mcell.clone()),
        line_diff,
    }
}

/// GPU view rendering cell-level diffs from a [`NotebookDiffModel`].
#[derive(Debug, Clone)]
pub struct NotebookDiffView {
    pub model: NotebookDiffModel,
    pub scroll_top: f32,
}

impl NotebookDiffView {
    pub fn new(original: &NotebookDocument, modified: &NotebookDocument) -> Self {
        Self {
            model: NotebookDiffModel::compute(original, modified),
            scroll_top: 0.0,
        }
    }
}

impl View for NotebookDiffView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let (added, removed, modified, unchanged) = self.model.summary_counts();
        let header_h = 30.0f32.min(bounds.height());
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        let summary = format!(
            "Notebook Diff: +{added} added, -{removed} removed, ~{modified} modified, {unchanged} unchanged{}",
            if self.model.notebook_metadata_changed {
                " (metadata changed)"
            } else {
                ""
            }
        );
        scene.push_finite_text(GlyphRun::new(
            summary,
            Point::new(bounds.min_x() + 12.0, bounds.min_y() + 6.0),
            header_rect,
            theme.editor_foreground,
            font.font_size * 0.9,
        ));

        let body = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + header_h,
            bounds.width(),
            (bounds.height() - header_h).max(0.0),
        );
        scene.push_clip(body);

        let line_h = font.line_height.max(16.0);
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let mut y = body.min_y() + 10.0 - safe_scroll;
        let card_x = body.min_x() + 12.0;
        let card_w = (body.width() - 24.0).max(40.0);

        for entry in &self.model.entries {
            if self.model.hide_unchanged && entry.kind == CellDiffKind::Unchanged {
                continue;
            }
            let palette = theme.terminal.ansi_palette();
            let (badge, border_col) = match &entry.kind {
                CellDiffKind::Added => ("+ ADDED".to_string(), palette[2]),
                CellDiffKind::Removed => ("- REMOVED".to_string(), theme.editor_error_foreground),
                CellDiffKind::Unchanged => ("= UNCHANGED".to_string(), theme.panel_border),
                CellDiffKind::Modified {
                    source_changed,
                    outputs_changed,
                    metadata_changed,
                    attachments_changed,
                    kind_changed,
                } => {
                    let mut flags = Vec::new();
                    if *kind_changed {
                        flags.push("type");
                    }
                    if *source_changed {
                        flags.push("source");
                    }
                    if *outputs_changed && self.model.show_outputs_diff {
                        flags.push("outputs");
                    }
                    if *metadata_changed && self.model.show_metadata_diff {
                        flags.push("metadata");
                    }
                    if *attachments_changed {
                        flags.push("attachments");
                    }
                    (format!("~ MODIFIED [{}]", flags.join(", ")), palette[3])
                }
            };

            let diff_lines = entry.line_diff.len().min(60);
            let card_h = 26.0 + (diff_lines.max(1) as f32 * line_h) + 10.0;
            let card_rect = Rect::from_xywh(card_x, y, card_w, card_h);
            if card_rect.max_y() >= body.min_y() && card_rect.min_y() <= body.max_y() {
                scene.push_finite_quad(
                    Quad::new(card_rect)
                        .with_background(theme.tab_inactive_bg)
                        .with_border_edges(border_col, Edges::new(1.0, 1.0, 1.0, 3.0))
                        .with_corner_radius(3.0),
                );
                scene.push_finite_text(GlyphRun::new(
                    format!("{badge}  ({})", entry.cell_id),
                    Point::new(card_x + 10.0, y + 4.0),
                    Rect::from_xywh(card_x + 10.0, y + 4.0, card_w - 20.0, 20.0),
                    border_col,
                    font.font_size * 0.85,
                ));
                let mut ly = y + 26.0;
                if entry.line_diff.is_empty() {
                    let preview = entry
                        .modified_cell
                        .as_ref()
                        .or(entry.original_cell.as_ref())
                        .map(|c| c.source.lines().next().unwrap_or("(empty)"))
                        .unwrap_or("(empty)");
                    scene.push_finite_text(GlyphRun::new(
                        preview.to_string(),
                        Point::new(card_x + 12.0, ly),
                        Rect::from_xywh(card_x + 12.0, ly, card_w - 24.0, line_h),
                        theme.editor_line_number,
                        font.font_size * 0.9,
                    ));
                } else {
                    for ch in entry.line_diff.iter().take(60) {
                        let (prefix, col) = match ch.kind {
                            DiffOpKind::Insert => ("+ ", palette[2]),
                            DiffOpKind::Delete => ("- ", theme.editor_error_foreground),
                            DiffOpKind::Modify => ("~ ", palette[3]),
                            DiffOpKind::Equal => ("  ", theme.editor_foreground),
                        };
                        scene.push_finite_text(GlyphRun::new(
                            format!("{prefix}{}", ch.text.trim_end_matches('\n')),
                            Point::new(card_x + 12.0, ly),
                            Rect::from_xywh(card_x + 12.0, ly, card_w - 24.0, line_h),
                            col,
                            font.font_size * 0.9,
                        ));
                        ly += line_h;
                    }
                }
            }
            y += card_h + 8.0;
        }

        scene.pop_clip();
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if let InputEvent::ScrollWheel(scroll) = event {
            if bounds.contains(scroll.position) && scroll.delta_y.is_finite() {
                let cur = if self.scroll_top.is_finite() {
                    self.scroll_top.max(0.0)
                } else {
                    0.0
                };
                self.scroll_top = (cur - scroll.delta_y).max(0.0);
                return EventResult::Consumed;
            }
        }
        EventResult::Ignored
    }
}

// ---------------------------------------------------------------------------
// Cell Debugging & Breakpoint Mapping
// ---------------------------------------------------------------------------

/// A debugger breakpoint anchored to a notebook cell (`cell_index:line` <-> `vscode-notebook-cell:` URI).
/// `line` is **1-based** for DAP compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellBreakpoint {
    pub cell_index: usize,
    pub cell_id: String,
    pub cell_uri: String,
    pub line: usize,
}

/// Outbound debugging hook request emitted by [`super::NotebookEditorView`] for `p7-wiring`
/// to hand to the DAP debug service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotebookDebugRequest {
    DebugCell {
        notebook_uri: String,
        cell_uri: String,
        cell_id: String,
        cell_index: usize,
        source: String,
        language: String,
        breakpoints: Vec<usize>,
    },
    BreakpointsChanged {
        notebook_uri: String,
        breakpoints: Vec<CellBreakpoint>,
    },
}

/// Stable breakpoint registry keyed internally by `cell_id` so reordering/inserting/deleting
/// cells automatically keeps `cell_index:line` <-> `vscode-notebook-cell:` URI mappings accurate.
#[derive(Debug, Clone, Default)]
pub struct NotebookBreakpointMap {
    /// `cell_id -> sorted set of 1-based line numbers`.
    by_cell_id: BTreeMap<String, BTreeSet<usize>>,
}

impl NotebookBreakpointMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Toggle a 1-based line breakpoint on `cell_id`. Returns `true` if now set.
    pub fn toggle(&mut self, cell_id: &str, line_one_based: usize) -> bool {
        let line = line_one_based.max(1);
        let set = self.by_cell_id.entry(cell_id.to_string()).or_default();
        if set.remove(&line) {
            if set.is_empty() {
                self.by_cell_id.remove(cell_id);
            }
            false
        } else {
            set.insert(line);
            true
        }
    }

    pub fn set_lines(&mut self, cell_id: &str, lines_one_based: impl IntoIterator<Item = usize>) {
        let set: BTreeSet<usize> = lines_one_based.into_iter().map(|l| l.max(1)).collect();
        if set.is_empty() {
            self.by_cell_id.remove(cell_id);
        } else {
            self.by_cell_id.insert(cell_id.to_string(), set);
        }
    }

    pub fn remove_cell(&mut self, cell_id: &str) {
        self.by_cell_id.remove(cell_id);
    }

    pub fn lines_for_cell(&self, cell_id: &str) -> Vec<usize> {
        self.by_cell_id
            .get(cell_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Split breakpoints across `(orig_cell_id, new_cell_id)` when splitting at 0-based `split_line`.
    pub fn split_cell(&mut self, orig_cell_id: &str, new_cell_id: &str, split_line_zero_based: usize) {
        let Some(existing) = self.by_cell_id.remove(orig_cell_id) else {
            return;
        };
        let split_1 = split_line_zero_based.saturating_add(1);
        let mut upper = BTreeSet::new();
        let mut lower = BTreeSet::new();
        for l in existing {
            if l <= split_1 {
                upper.insert(l);
            } else {
                lower.insert(l - split_line_zero_based);
            }
        }
        if !upper.is_empty() {
            self.by_cell_id.insert(orig_cell_id.to_string(), upper);
        }
        if !lower.is_empty() {
            self.by_cell_id.insert(new_cell_id.to_string(), lower);
        }
    }

    /// Merge `removed_cell_id`'s breakpoints into `target_cell_id` offset by `upper_line_count`.
    pub fn join_cells(&mut self, target_cell_id: &str, removed_cell_id: &str, upper_line_count: usize) {
        if let Some(lower) = self.by_cell_id.remove(removed_cell_id) {
            let entry = self
                .by_cell_id
                .entry(target_cell_id.to_string())
                .or_default();
            for l in lower {
                entry.insert(upper_line_count.saturating_add(l));
            }
        }
    }

    /// Map `(cell_index, 1-based line)` -> `(vscode-notebook-cell URI, 1-based line)`.
    pub fn index_to_uri(
        &self,
        doc: &NotebookDocument,
        cell_index: usize,
        line_one_based: usize,
    ) -> Option<(String, usize)> {
        let cell = doc.cells.get(cell_index)?;
        Some((notebook_cell_uri(&doc.uri, &cell.id), line_one_based.max(1)))
    }

    /// Map `(vscode-notebook-cell URI, 1-based line)` -> `(cell_index, 1-based line)`.
    pub fn uri_to_index(
        &self,
        doc: &NotebookDocument,
        cell_uri: &str,
        line_one_based: usize,
    ) -> Option<(usize, usize)> {
        let (_, cell_id) = parse_notebook_cell_uri(cell_uri)?;
        let idx = doc.cells.iter().position(|c| c.id == cell_id)?;
        Some((idx, line_one_based.max(1)))
    }

    /// Snapshot every breakpoint resolved against current cell indices in `doc`.
    pub fn snapshot(&self, doc: &NotebookDocument) -> Vec<CellBreakpoint> {
        let mut out = Vec::new();
        for (idx, cell) in doc.cells.iter().enumerate() {
            if let Some(lines) = self.by_cell_id.get(&cell.id) {
                let uri = notebook_cell_uri(&doc.uri, &cell.id);
                for &line in lines {
                    out.push(CellBreakpoint {
                        cell_index: idx,
                        cell_id: cell.id.clone(),
                        cell_uri: uri.clone(),
                        line,
                    });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notebook::CellOutput;

    #[test]
    fn test_notebook_outline_headings_and_symbols() {
        let mut doc = NotebookDocument::new("file:///ws/report.ipynb");
        doc.cells = vec![
            NotebookCell::markdown("# Intro\n```python\n# not a heading\n```\n## Details"),
            NotebookCell::code("MAX_ROWS = 100\nclass Pipeline:\n    def run(self):\n        pass\ndef helper():\n    return 1"),
        ];
        let outline = extract_notebook_outline(&doc);
        let labels: Vec<(&str, OutlineEntryKind)> =
            outline.iter().map(|e| (e.label.as_str(), e.kind)).collect();
        assert_eq!(
            labels,
            vec![
                ("Intro", OutlineEntryKind::Heading(1)),
                ("Details", OutlineEntryKind::Heading(2)),
                ("MAX_ROWS", OutlineEntryKind::Constant),
                ("Pipeline", OutlineEntryKind::Class),
                ("run", OutlineEntryKind::Function),
                ("helper", OutlineEntryKind::Function),
            ]
        );
    }

    #[test]
    fn test_notebook_diff_model_and_view_render() {
        let mut orig = NotebookDocument::new("file:///ws/a.ipynb");
        let mut c1 = NotebookCell::code("x = 1");
        c1.id = "c1".to_string();
        let mut c2 = NotebookCell::code("y = 2");
        c2.id = "c2".to_string();
        let mut c3 = NotebookCell::markdown("# Old");
        c3.id = "c3".to_string();
        orig.cells = vec![c1.clone(), c2.clone(), c3];

        let mut modified = orig.clone();
        modified.cells[1].source = "y = 3".to_string();
        modified.cells[1].outputs.push(CellOutput::stdout("3\n"));
        modified.cells.remove(2); // remove c3
        let mut c4 = NotebookCell::markdown("# New");
        c4.id = "c4".to_string();
        modified.cells.push(c4);

        let view = NotebookDiffView::new(&orig, &modified);
        assert_eq!(view.model.summary_counts(), (1, 1, 1, 1));
        assert!(matches!(
            view.model.entries[1].kind,
            CellDiffKind::Modified {
                source_changed: true,
                outputs_changed: true,
                ..
            }
        ));

        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 400.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene.contains_text("Notebook Diff:"));
        assert!(scene.contains_text("+ ADDED"));
        assert!(scene.contains_text("- REMOVED"));
        assert!(scene.contains_text("~ MODIFIED"));
    }

    #[test]
    fn test_breakpoint_map_survives_reorder_split_and_join() {
        let mut doc = NotebookDocument::new("file:///ws/dbg.ipynb");
        doc.cells = vec![NotebookCell::code("a = 1\nb = 2\nc = 3"), NotebookCell::code("d = 4")];
        let id0 = doc.cells[0].id.clone();
        let id1 = doc.cells[1].id.clone();

        let mut map = NotebookBreakpointMap::new();
        assert!(map.toggle(&id0, 1));
        assert!(map.toggle(&id0, 3));
        let (uri, ln) = map.index_to_uri(&doc, 0, 3).unwrap();
        assert!(uri.starts_with("vscode-notebook-cell:"));
        assert_eq!(map.uri_to_index(&doc, &uri, ln), Some((0, 3)));

        // Move cell 0 down -> index mapping updates to 1 automatically
        doc.move_cell_down(0);
        assert_eq!(map.uri_to_index(&doc, &uri, 3), Some((1, 3)));

        // Split after line 1 (0-based line 1 -> line 1 stays upper, line 3 moves to lower line 2)
        map.split_cell(&id0, "c_split", 1);
        assert_eq!(map.lines_for_cell(&id0), vec![1]);
        assert_eq!(map.lines_for_cell("c_split"), vec![2]);

        // Join back into id1
        map.join_cells(&id1, "c_split", 5);
        assert_eq!(map.lines_for_cell(&id1), vec![7]);
    }
}
