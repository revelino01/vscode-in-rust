//! Editable, Syntax-Highlighted Diff Editor View presentation component.
//!
//! Renders inline and side-by-side diff views backed by the `/rust-anything`-gated
//! linear-space Patience + Myers diff engine (`diff/engine.rs`), supporting:
//! - Editable modified pane (plus optional editable original pane) with undo/redo
//! - Syntax highlighting via `SyntaxHighlighter` & `GrammarRegistry`
//! - Word-level UTF-16 inline diff highlights
//! - Collapsible/expandable hidden unchanged regions
//! - Moved-code block indicators
//! - Next/previous hunk navigation (`Alt+F5` / `Shift+Alt+F5` + toolbar controls)
//! - Inline hunk stage & revert operations with callbacks

#![forbid(unsafe_code)]

use super::accessible_viewer::{
    render_accessible_diff_viewer, AccessibleDiffHitRegions, AccessibleDiffLine,
    AccessibleDiffViewerState,
};
use super::engine::{HiddenRegion, LineHunk, MovedBlock, WordSpan};
use super::myers::{DiffModel, DiffOpKind, DiffViewMode, InlineDiffRow, SideBySideDiffRow};
use crate::cursor::{CursorState, Position, Selection};
use crate::model::piece_table::PieceTable;
use crate::model::undo_redo::{TextEdit, UndoRedoStack};
use crate::syntax::{GrammarRegistry, SyntaxHighlighter};
use parking_lot::{Mutex, RwLock};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent, MouseButton, Point,
    Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ThemeService;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// Which pane currently owns keyboard focus inside `DiffEditorView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffPane {
    Original,
    #[default]
    Modified,
}

/// Unified patch payload emitted when staging an individual hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkStagePatch {
    pub hunk_index: usize,
    pub hunk: LineHunk,
    pub path: String,
    pub unified_patch: String,
}

/// Last user-triggered hunk action recorded by `DiffEditorView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffHunkAction {
    Staged(HunkStagePatch),
    Reverted { hunk_index: usize, hunk: LineHunk },
    AcceptedToOriginal { hunk_index: usize, hunk: LineHunk },
}

/// Callback invoked whenever a hunk is staged.
pub type HunkStageCallback = Arc<dyn Fn(&HunkStagePatch) + Send + Sync>;
/// Callback invoked whenever either editable buffer changes.
pub type DiffTextChangeCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone)]
enum DisplaySideBySideItem {
    Row {
        row: SideBySideDiffRow,
        hunk_index: Option<usize>,
        moved_badge: Option<String>,
    },
    CollapsedBand {
        region_index: usize,
        region: HiddenRegion,
    },
}

#[derive(Debug, Clone)]
enum DisplayInlineItem {
    Row {
        row: InlineDiffRow,
        hunk_index: Option<usize>,
    },
    CollapsedBand {
        region_index: usize,
        region: HiddenRegion,
    },
}

#[derive(Debug, Clone, Default)]
struct DiffHitRegions {
    prev_hunk_btn: Option<Rect>,
    next_hunk_btn: Option<Rect>,
    toggle_collapse_btn: Option<Rect>,
    stage_hunk_btn: Option<Rect>,
    revert_hunk_btn: Option<Rect>,
    collapse_bands: Vec<(usize, Rect)>,
    hunk_stage_buttons: Vec<(usize, Rect)>,
    hunk_revert_buttons: Vec<(usize, Rect)>,
    content_rect: Option<Rect>,
    last_line_height: f32,
    last_char_width: f32,
    accessible: AccessibleDiffHitRegions,
}

pub struct DiffEditorView {
    pub title: String,
    pub original_text: String,
    pub modified_text: String,
    pub model: DiffModel,
    pub mode: DiffViewMode,
    pub scroll_top: f32,
    pub scroll_left: f32,
    pub header_button_bounds: RwLock<Option<Rect>>,
    /// Whether the modified (right) pane accepts interactive text edits (default `true`).
    pub modified_editable: bool,
    /// Whether the original (left) pane accepts interactive text edits (default `false`).
    pub original_editable: bool,
    /// Active focused pane for keyboard input.
    pub active_pane: DiffPane,
    /// Currently focused/selected hunk index (0-based into `model.hunks`).
    pub active_hunk: Option<usize>,
    /// Whether large unchanged stretches collapse into expandable bands.
    pub hide_unchanged_regions: bool,
    /// Number of unchanged context lines preserved around each hunk when collapsing.
    pub collapse_context_lines: usize,
    /// Minimum hidden line count required to show a collapse band.
    pub min_hidden_lines: usize,
    /// Set of `hidden_regions` indices explicitly expanded by the user.
    pub expanded_regions: BTreeSet<usize>,
    /// Set of hunk indices marked staged in this session.
    pub staged_hunks: BTreeSet<usize>,
    /// Most recent hunk action executed.
    pub last_action: Option<DiffHunkAction>,
    /// Optional language ID override for syntax highlighting.
    pub language_id: Option<String>,
    /// Accessible Diff Viewer (`F7` / `Shift+F7` / `Escape`) overlay state.
    pub accessible_viewer: AccessibleDiffViewerState,

    original_buffer: PieceTable,
    original_cursor: CursorState,
    original_undo: UndoRedoStack,
    modified_buffer: PieceTable,
    modified_cursor: CursorState,
    modified_undo: UndoRedoStack,
    orig_highlighter: Mutex<Option<SyntaxHighlighter>>,
    mod_highlighter: Mutex<Option<SyntaxHighlighter>>,
    hit_regions: RwLock<DiffHitRegions>,
    on_stage_hunk: Option<HunkStageCallback>,
    on_modified_change: Option<DiffTextChangeCallback>,
    on_original_change: Option<DiffTextChangeCallback>,
}

impl DiffEditorView {
    pub fn new(title: &str, original: &str, modified: &str) -> Self {
        let context_lines = DiffModel::DEFAULT_CONTEXT_LINES;
        let min_hidden_lines = DiffModel::DEFAULT_MIN_HIDDEN_LINES;
        let model =
            DiffModel::compute_with_options(original, modified, context_lines, min_hidden_lines);
        let active_hunk = (!model.hunks.is_empty()).then_some(0);
        let lang = detect_language_from_title(title);
        let (orig_hl, mod_hl) = build_highlighters(lang.as_deref());

        Self {
            title: title.to_string(),
            original_text: original.to_string(),
            modified_text: modified.to_string(),
            model,
            mode: DiffViewMode::SideBySide,
            scroll_top: 0.0,
            scroll_left: 0.0,
            header_button_bounds: RwLock::new(None),
            modified_editable: true,
            original_editable: false,
            active_pane: DiffPane::Modified,
            active_hunk,
            hide_unchanged_regions: false,
            collapse_context_lines: context_lines,
            min_hidden_lines,
            expanded_regions: BTreeSet::new(),
            staged_hunks: BTreeSet::new(),
            last_action: None,
            language_id: lang,
            accessible_viewer: AccessibleDiffViewerState::new(),
            original_buffer: PieceTable::from_str(original),
            original_cursor: CursorState::new(),
            original_undo: UndoRedoStack::new(),
            modified_buffer: PieceTable::from_str(modified),
            modified_cursor: CursorState::new(),
            modified_undo: UndoRedoStack::new(),
            orig_highlighter: Mutex::new(orig_hl),
            mod_highlighter: Mutex::new(mod_hl),
            hit_regions: RwLock::new(DiffHitRegions::default()),
            on_stage_hunk: None,
            on_modified_change: None,
            on_original_change: None,
        }
    }

    pub fn set_mode(&mut self, mode: DiffViewMode) {
        self.mode = mode;
    }

    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            DiffViewMode::SideBySide => DiffViewMode::Inline,
            DiffViewMode::Inline => DiffViewMode::SideBySide,
        };
    }

    pub fn reload(&mut self, original: &str, modified: &str) {
        self.original_text = original.to_string();
        self.modified_text = modified.to_string();
        self.original_buffer = PieceTable::from_str(original);
        self.original_cursor = CursorState::new();
        self.original_undo = UndoRedoStack::new();
        self.modified_buffer = PieceTable::from_str(modified);
        self.modified_cursor = CursorState::new();
        self.modified_undo = UndoRedoStack::new();
        self.expanded_regions.clear();
        self.staged_hunks.clear();
        self.recompute_model();
        self.invalidate_highlighters();
    }

    /// Configure whether the modified (right) pane is editable.
    pub fn set_modified_editable(&mut self, editable: bool) {
        self.modified_editable = editable;
    }

    /// Configure whether the original (left) pane is editable.
    pub fn set_original_editable(&mut self, editable: bool) {
        self.original_editable = editable;
    }

    /// Focus either the original or modified pane.
    pub fn set_active_pane(&mut self, pane: DiffPane) {
        self.active_pane = pane;
    }

    /// Explicitly set syntax highlighting language ID (e.g. `"rust"`, `"typescript"`).
    pub fn set_language(&mut self, lang_id: impl Into<String>) {
        let lang = lang_id.into();
        let (orig_hl, mod_hl) = build_highlighters(Some(lang.as_str()));
        *self.orig_highlighter.lock() = orig_hl;
        *self.mod_highlighter.lock() = mod_hl;
        self.language_id = Some(lang);
    }

    /// Enable or disable collapsing large unchanged regions into expandable bands.
    pub fn set_hide_unchanged_regions(&mut self, hide: bool) {
        self.hide_unchanged_regions = hide;
        if !hide {
            self.expanded_regions.clear();
        }
    }

    /// Configure unchanged-region context lines and minimum hidden band size.
    pub fn set_unchanged_region_options(&mut self, context_lines: usize, min_hidden_lines: usize) {
        self.collapse_context_lines = context_lines;
        self.min_hidden_lines = min_hidden_lines.max(1);
        self.expanded_regions.clear();
        self.recompute_model();
    }

    /// Expand a single hidden unchanged region by index.
    pub fn expand_unchanged_region(&mut self, region_idx: usize) -> bool {
        if region_idx < self.model.hidden_regions.len() {
            self.expanded_regions.insert(region_idx)
        } else {
            false
        }
    }

    /// Expand all hidden unchanged regions.
    pub fn expand_all_unchanged_regions(&mut self) {
        for idx in 0..self.model.hidden_regions.len() {
            self.expanded_regions.insert(idx);
        }
    }

    /// Collapse all hidden unchanged regions again.
    pub fn collapse_all_unchanged_regions(&mut self) {
        self.expanded_regions.clear();
    }

    /// Register a callback fired when a hunk is staged.
    pub fn set_on_stage_hunk(&mut self, cb: HunkStageCallback) {
        self.on_stage_hunk = Some(cb);
    }

    /// Register a callback fired whenever the modified text changes.
    pub fn set_on_modified_change(&mut self, cb: DiffTextChangeCallback) {
        self.on_modified_change = Some(cb);
    }

    /// Register a callback fired whenever the original text changes.
    pub fn set_on_original_change(&mut self, cb: DiffTextChangeCallback) {
        self.on_original_change = Some(cb);
    }

    /// Current primary cursor position of the modified pane.
    pub fn modified_cursor_position(&self) -> Position {
        self.modified_cursor.primary().active
    }

    /// Current primary cursor position of the original pane.
    pub fn original_cursor_position(&self) -> Position {
        self.original_cursor.primary().active
    }

    /// Number of line hunks in the current diff.
    pub fn hunk_count(&self) -> usize {
        self.model.hunks.len()
    }

    /// Detected moved-code blocks.
    pub fn moved_blocks(&self) -> &[MovedBlock] {
        &self.model.moved_blocks
    }

    /// Navigate to the next hunk (wrapping around) and scroll it into view.
    pub fn next_hunk(&mut self) -> Option<usize> {
        let total = self.model.hunks.len();
        if total == 0 {
            self.active_hunk = None;
            return None;
        }
        let next = match self.active_hunk {
            Some(idx) => (idx + 1) % total,
            None => 0,
        };
        self.active_hunk = Some(next);
        self.scroll_to_hunk(next);
        Some(next)
    }

    /// Navigate to the previous hunk (wrapping around) and scroll it into view.
    pub fn prev_hunk(&mut self) -> Option<usize> {
        let total = self.model.hunks.len();
        if total == 0 {
            self.active_hunk = None;
            return None;
        }
        let prev = match self.active_hunk {
            Some(0) | None => total - 1,
            Some(idx) => idx - 1,
        };
        self.active_hunk = Some(prev);
        self.scroll_to_hunk(prev);
        Some(prev)
    }

    /// Returns `true` when the Accessible Diff Viewer overlay is currently visible.
    pub fn is_accessible_diff_viewer_visible(&self) -> bool {
        self.accessible_viewer.visible
    }

    /// Returns the currently focused line inside the Accessible Diff Viewer, if any.
    pub fn accessible_diff_viewer_focused_line(&self) -> Option<&AccessibleDiffLine> {
        self.accessible_viewer.focused_line()
    }

    /// Drain any queued interactive announcement from keyboard/mouse navigation in the
    /// Accessible Diff Viewer.
    pub fn take_pending_accessible_announcement(&mut self) -> Option<String> {
        self.accessible_viewer.take_pending_live_announcement()
    }

    fn hunk_span_for_pane(hunk: &LineHunk, pane: DiffPane) -> (usize, usize) {
        match pane {
            DiffPane::Original => (hunk.orig_start, hunk.orig_end),
            DiffPane::Modified => (hunk.mod_start, hunk.mod_end),
        }
    }

    fn next_hunk_index_from_cursor(&self) -> usize {
        if self.model.hunks.is_empty() {
            return 0;
        }
        let cursor_line = match self.active_pane {
            DiffPane::Original => self.original_cursor.primary().active.line,
            DiffPane::Modified => self.modified_cursor.primary().active.line,
        };
        self.model
            .hunks
            .iter()
            .position(|h| {
                let (start, end) = Self::hunk_span_for_pane(h, self.active_pane);
                end > cursor_line || start >= cursor_line
            })
            .unwrap_or(0)
    }

    fn prev_hunk_index_from_cursor(&self) -> usize {
        let total = self.model.hunks.len();
        if total == 0 {
            return 0;
        }
        let cursor_line = match self.active_pane {
            DiffPane::Original => self.original_cursor.primary().active.line,
            DiffPane::Modified => self.modified_cursor.primary().active.line,
        };
        self.model
            .hunks
            .iter()
            .rposition(|h| {
                let (start, _) = Self::hunk_span_for_pane(h, self.active_pane);
                start <= cursor_line
            })
            .unwrap_or(total - 1)
    }

    /// Open the Accessible Diff Viewer (or advance to the next difference when already open),
    /// syncing the underlying diff viewport and returning an accessible summary announcement.
    pub fn open_accessible_diff_viewer_next(&mut self) -> String {
        let was_visible = self.accessible_viewer.visible;
        self.accessible_viewer.visible = true;
        let total = self.model.hunks.len();
        if total == 0 {
            self.active_hunk = None;
            return self.accessible_viewer.rebuild_for_hunk(
                &self.original_text,
                &self.modified_text,
                &self.model.hunks,
                0,
                true,
            );
        }
        let target = if was_visible {
            (self.accessible_viewer.current_diff_index + 1) % total
        } else {
            self.next_hunk_index_from_cursor()
        };
        self.active_hunk = Some(target);
        self.scroll_to_hunk(target);
        self.accessible_viewer.rebuild_for_hunk(
            &self.original_text,
            &self.modified_text,
            &self.model.hunks,
            target,
            true,
        )
    }

    /// Open the Accessible Diff Viewer (or move to the previous difference when already open),
    /// syncing the underlying diff viewport and returning an accessible summary announcement.
    pub fn open_accessible_diff_viewer_prev(&mut self) -> String {
        let was_visible = self.accessible_viewer.visible;
        self.accessible_viewer.visible = true;
        let total = self.model.hunks.len();
        if total == 0 {
            self.active_hunk = None;
            return self.accessible_viewer.rebuild_for_hunk(
                &self.original_text,
                &self.modified_text,
                &self.model.hunks,
                0,
                true,
            );
        }
        let target = if was_visible {
            if self.accessible_viewer.current_diff_index == 0 {
                total - 1
            } else {
                self.accessible_viewer.current_diff_index - 1
            }
        } else {
            self.prev_hunk_index_from_cursor()
        };
        self.active_hunk = Some(target);
        self.scroll_to_hunk(target);
        self.accessible_viewer.rebuild_for_hunk(
            &self.original_text,
            &self.modified_text,
            &self.model.hunks,
            target,
            true,
        )
    }

    /// Hide the Accessible Diff Viewer overlay. Returns `true` if it was open.
    pub fn close_accessible_diff_viewer(&mut self) -> bool {
        self.accessible_viewer.close()
    }

    /// Move the diff editor cursor to the line currently focused in the Accessible Diff Viewer
    /// and close the overlay.
    pub fn jump_to_focused_accessible_diff_line(&mut self) -> bool {
        if !self.accessible_viewer.visible {
            return false;
        }
        let focused = self.accessible_viewer.focused_line().cloned();
        let hunk_idx = self.accessible_viewer.current_diff_index;
        let mut moved_desc: Option<String> = None;

        if let Some(line) = focused {
            if let Some(m1) = line.mod_line {
                let target_line = m1.saturating_sub(1);
                self.set_cursor_position(DiffPane::Modified, Position::new(target_line, 0));
                moved_desc = Some(format!("modified line {m1}"));
            } else if let Some(o1) = line.orig_line {
                if let Some(hunk) = self.model.hunks.get(hunk_idx).copied() {
                    let mod_target = hunk
                        .mod_start
                        .min(self.modified_buffer.line_count().saturating_sub(1));
                    self.set_cursor_position(DiffPane::Modified, Position::new(mod_target, 0));
                }
                self.set_cursor_position(
                    DiffPane::Original,
                    Position::new(o1.saturating_sub(1), 0),
                );
                moved_desc = Some(format!("original line {o1}"));
            }
            if hunk_idx < self.model.hunks.len() {
                self.active_hunk = Some(hunk_idx);
                self.scroll_to_hunk(hunk_idx);
            }
        }

        self.accessible_viewer.visible = false;
        let msg = match moved_desc {
            Some(loc) => format!("Closed Accessible Diff Viewer, moved to {loc}"),
            None => "Accessible Diff Viewer closed".to_string(),
        };
        self.accessible_viewer.last_announcement = Some(msg.clone());
        self.accessible_viewer.pending_live_announcement = Some(msg);
        true
    }

    fn scroll_to_hunk(&mut self, hunk_idx: usize) {
        let Some(hunk) = self.model.hunks.get(hunk_idx).copied() else {
            return;
        };
        // Find the first display row matching this hunk.
        let target_row = match self.mode {
            DiffViewMode::SideBySide => self
                .build_side_by_side_display()
                .iter()
                .position(|item| matches!(item, DisplaySideBySideItem::Row { hunk_index: Some(i), .. } if *i == hunk_idx))
                .unwrap_or(hunk.mod_start),
            DiffViewMode::Inline => self
                .build_inline_display()
                .iter()
                .position(|item| matches!(item, DisplayInlineItem::Row { hunk_index: Some(i), .. } if *i == hunk_idx))
                .unwrap_or(hunk.mod_start),
        };
        self.scroll_top = target_row.saturating_sub(2) as f32;
    }

    /// Revert `hunk_idx` in the modified buffer back to the original side's lines.
    /// Returns `true` if the modified buffer changed.
    pub fn revert_hunk(&mut self, hunk_idx: usize) -> bool {
        if !self.modified_editable {
            return false;
        }
        let Some(hunk) = self.model.hunks.get(hunk_idx).copied() else {
            return false;
        };
        let eol = detect_eol(&self.modified_text, &self.original_text);
        let trailing = self.modified_text.ends_with('\n') || self.original_text.ends_with('\n');
        let orig_lines: Vec<&str> = super::engine::split_diff_lines(&self.original_text);
        let mut mod_lines: Vec<String> = super::engine::split_diff_lines(&self.modified_text)
            .into_iter()
            .map(str::to_string)
            .collect();

        let ms = hunk.mod_start.min(mod_lines.len());
        let me = hunk.mod_end.min(mod_lines.len());
        let os = hunk.orig_start.min(orig_lines.len());
        let oe = hunk.orig_end.min(orig_lines.len());
        let replacement: Vec<String> = orig_lines[os..oe].iter().map(|s| (*s).to_string()).collect();
        mod_lines.splice(ms..me, replacement);

        let mut new_text = mod_lines.join(eol);
        if trailing && !mod_lines.is_empty() {
            new_text.push_str(eol);
        }
        if new_text == self.modified_text {
            return false;
        }

        let old_full = self.modified_buffer.to_string();
        let old_len = old_full.len();
        if old_len > 0 {
            self.modified_buffer.delete(0, old_len);
        }
        self.modified_buffer.insert(0, &new_text);
        self.modified_undo
            .push_edit(TextEdit::replace(0, &old_full, &new_text));
        self.sync_modified_after_edit();
        self.staged_hunks.remove(&hunk_idx);
        self.last_action = Some(DiffHunkAction::Reverted {
            hunk_index: hunk_idx,
            hunk,
        });
        true
    }

    /// Copy `hunk_idx` from the modified buffer into the original buffer (when `original_editable`).
    pub fn accept_hunk_to_original(&mut self, hunk_idx: usize) -> bool {
        if !self.original_editable {
            return false;
        }
        let Some(hunk) = self.model.hunks.get(hunk_idx).copied() else {
            return false;
        };
        let eol = detect_eol(&self.original_text, &self.modified_text);
        let trailing = self.original_text.ends_with('\n') || self.modified_text.ends_with('\n');
        let mod_lines: Vec<&str> = super::engine::split_diff_lines(&self.modified_text);
        let mut orig_lines: Vec<String> = super::engine::split_diff_lines(&self.original_text)
            .into_iter()
            .map(str::to_string)
            .collect();

        let os = hunk.orig_start.min(orig_lines.len());
        let oe = hunk.orig_end.min(orig_lines.len());
        let ms = hunk.mod_start.min(mod_lines.len());
        let me = hunk.mod_end.min(mod_lines.len());
        let replacement: Vec<String> = mod_lines[ms..me].iter().map(|s| (*s).to_string()).collect();
        orig_lines.splice(os..oe, replacement);

        let mut new_text = orig_lines.join(eol);
        if trailing && !orig_lines.is_empty() {
            new_text.push_str(eol);
        }
        if new_text == self.original_text {
            return false;
        }

        let old_full = self.original_buffer.to_string();
        let old_len = old_full.len();
        if old_len > 0 {
            self.original_buffer.delete(0, old_len);
        }
        self.original_buffer.insert(0, &new_text);
        self.original_undo
            .push_edit(TextEdit::replace(0, &old_full, &new_text));
        self.sync_original_after_edit();
        self.last_action = Some(DiffHunkAction::AcceptedToOriginal {
            hunk_index: hunk_idx,
            hunk,
        });
        true
    }

    /// Generate a unified-diff stage patch for `hunk_idx`, mark it staged, and invoke `on_stage_hunk`.
    pub fn stage_hunk(&mut self, hunk_idx: usize) -> Option<HunkStagePatch> {
        let hunk = *self.model.hunks.get(hunk_idx)?;
        let unified_patch = self.model.hunk_unified_patch(
            &self.title,
            &self.original_text,
            &self.modified_text,
            hunk_idx,
            self.collapse_context_lines,
        )?;
        let patch = HunkStagePatch {
            hunk_index: hunk_idx,
            hunk,
            path: self.title.clone(),
            unified_patch,
        };
        self.staged_hunks.insert(hunk_idx);
        if let Some(cb) = &self.on_stage_hunk {
            cb(&patch);
        }
        self.last_action = Some(DiffHunkAction::Staged(patch.clone()));
        Some(patch)
    }

    /// Insert text at the active pane's cursor (if that pane is editable).
    pub fn insert_text(&mut self, text: &str) -> bool {
        if !self.is_active_pane_editable() || text.is_empty() {
            return false;
        }
        let pane = self.active_pane;
        let (buf, cursor, undo) = self.pane_parts_mut(pane);
        let sel = cursor.primary().to_range();
        let start = buf.position_to_offset(sel.start.line, sel.start.column);
        let end = buf.position_to_offset(sel.end.line, sel.end.column);
        if end > start {
            let deleted = buf.delete(start, end - start);
            buf.insert(start, text);
            undo.push_edit(TextEdit::replace(start, &deleted, text));
        } else {
            buf.insert(start, text);
            undo.push_edit(TextEdit::insert(start, text));
        }
        let new_off = (start + text.len()).min(buf.len());
        let (nl, nc) = buf.offset_to_position(new_off);
        cursor.set_primary(Position::new(nl, nc));
        self.sync_pane_after_edit(pane);
        true
    }

    /// Delete selection or one character backward in the active pane.
    pub fn backspace(&mut self) -> bool {
        if !self.is_active_pane_editable() {
            return false;
        }
        let pane = self.active_pane;
        let (buf, cursor, undo) = self.pane_parts_mut(pane);
        let sel = cursor.primary().to_range();
        let start = buf.position_to_offset(sel.start.line, sel.start.column);
        let end = buf.position_to_offset(sel.end.line, sel.end.column);
        let (del_start, del_len) = if end > start {
            (start, end - start)
        } else if start > 0 {
            let mut prev = buf.prev_char_boundary(start);
            if prev > 0
                && buf.get_byte(prev) == Some(b'\n')
                && buf.get_byte(prev - 1) == Some(b'\r')
            {
                prev -= 1;
            }
            (prev, start - prev)
        } else {
            return false;
        };
        let deleted = buf.delete(del_start, del_len);
        undo.push_edit(TextEdit::delete(del_start, &deleted));
        let (nl, nc) = buf.offset_to_position(del_start.min(buf.len()));
        cursor.set_primary(Position::new(nl, nc));
        self.sync_pane_after_edit(pane);
        true
    }

    /// Delete selection or one character forward in the active pane.
    pub fn delete_forward(&mut self) -> bool {
        if !self.is_active_pane_editable() {
            return false;
        }
        let pane = self.active_pane;
        let (buf, cursor, undo) = self.pane_parts_mut(pane);
        let sel = cursor.primary().to_range();
        let start = buf.position_to_offset(sel.start.line, sel.start.column);
        let end = buf.position_to_offset(sel.end.line, sel.end.column);
        let (del_start, del_len) = if end > start {
            (start, end - start)
        } else if start < buf.len() {
            let mut next = buf.next_char_boundary(start);
            if buf.get_byte(start) == Some(b'\r') && buf.get_byte(next) == Some(b'\n') {
                next = buf.next_char_boundary(next);
            }
            (start, next - start)
        } else {
            return false;
        };
        let deleted = buf.delete(del_start, del_len);
        undo.push_edit(TextEdit::delete(del_start, &deleted));
        let (nl, nc) = buf.offset_to_position(del_start.min(buf.len()));
        cursor.set_primary(Position::new(nl, nc));
        self.sync_pane_after_edit(pane);
        true
    }

    /// Undo last edit in the active editable pane.
    pub fn undo(&mut self) -> bool {
        if !self.is_active_pane_editable() {
            return false;
        }
        let pane = self.active_pane;
        let (buf, cursor, undo) = self.pane_parts_mut(pane);
        let Some(pos_off) = undo.undo(buf) else {
            return false;
        };
        let (nl, nc) = buf.offset_to_position(pos_off.min(buf.len()));
        cursor.set_primary(Position::new(nl, nc));
        self.sync_pane_after_edit(pane);
        true
    }

    /// Redo last undone edit in the active editable pane.
    pub fn redo(&mut self) -> bool {
        if !self.is_active_pane_editable() {
            return false;
        }
        let pane = self.active_pane;
        let (buf, cursor, undo) = self.pane_parts_mut(pane);
        let Some(pos_off) = undo.redo(buf) else {
            return false;
        };
        let (nl, nc) = buf.offset_to_position(pos_off.min(buf.len()));
        cursor.set_primary(Position::new(nl, nc));
        self.sync_pane_after_edit(pane);
        true
    }

    /// Place cursor in the given pane (0-based line, UTF-16 column).
    pub fn set_cursor_position(&mut self, pane: DiffPane, pos: Position) {
        self.active_pane = pane;
        let (buf, cursor, _) = self.pane_parts_mut(pane);
        let line_count = buf.line_count().max(1);
        let line = pos.line.min(line_count - 1);
        let line_utf16_len = buf
            .get_line_content(line)
            .map_or(0, |l| l.encode_utf16().count());
        cursor.set_primary(Position::new(line, pos.column.min(line_utf16_len)));
    }

    fn is_active_pane_editable(&self) -> bool {
        match self.active_pane {
            DiffPane::Original => self.original_editable,
            DiffPane::Modified => self.modified_editable,
        }
    }

    fn pane_parts_mut(
        &mut self,
        pane: DiffPane,
    ) -> (&mut PieceTable, &mut CursorState, &mut UndoRedoStack) {
        match pane {
            DiffPane::Original => (
                &mut self.original_buffer,
                &mut self.original_cursor,
                &mut self.original_undo,
            ),
            DiffPane::Modified => (
                &mut self.modified_buffer,
                &mut self.modified_cursor,
                &mut self.modified_undo,
            ),
        }
    }

    fn sync_pane_after_edit(&mut self, pane: DiffPane) {
        match pane {
            DiffPane::Original => self.sync_original_after_edit(),
            DiffPane::Modified => self.sync_modified_after_edit(),
        }
    }

    fn sync_modified_after_edit(&mut self) {
        self.modified_text = self.modified_buffer.to_string();
        if let Some(hl) = self.mod_highlighter.lock().as_mut() {
            hl.invalidate_from(0);
        }
        self.recompute_model();
        if let Some(cb) = &self.on_modified_change {
            cb(&self.modified_text);
        }
    }

    fn sync_original_after_edit(&mut self) {
        self.original_text = self.original_buffer.to_string();
        if let Some(hl) = self.orig_highlighter.lock().as_mut() {
            hl.invalidate_from(0);
        }
        self.recompute_model();
        if let Some(cb) = &self.on_original_change {
            cb(&self.original_text);
        }
    }

    fn invalidate_highlighters(&self) {
        if let Some(hl) = self.orig_highlighter.lock().as_mut() {
            hl.invalidate_from(0);
        }
        if let Some(hl) = self.mod_highlighter.lock().as_mut() {
            hl.invalidate_from(0);
        }
    }

    fn recompute_model(&mut self) {
        self.model = DiffModel::compute_with_options(
            &self.original_text,
            &self.modified_text,
            self.collapse_context_lines,
            self.min_hidden_lines,
        );
        self.expanded_regions
            .retain(|&idx| idx < self.model.hidden_regions.len());
        self.staged_hunks
            .retain(|&idx| idx < self.model.hunks.len());
        if self.model.hunks.is_empty() {
            self.active_hunk = None;
        } else {
            let clamped = self
                .active_hunk
                .unwrap_or(0)
                .min(self.model.hunks.len() - 1);
            self.active_hunk = Some(clamped);
        }
        if self.accessible_viewer.visible {
            let target_idx = self
                .accessible_viewer
                .current_diff_index
                .min(self.model.hunks.len().saturating_sub(1));
            let _ = self.accessible_viewer.rebuild_for_hunk(
                &self.original_text,
                &self.modified_text,
                &self.model.hunks,
                target_idx,
                false,
            );
        }
    }

    fn hunk_index_for_row(&self, orig_1based: Option<usize>, mod_1based: Option<usize>) -> Option<usize> {
        for (idx, h) in self.model.hunks.iter().enumerate() {
            if let Some(o1) = orig_1based {
                let o0 = o1.saturating_sub(1);
                if o0 >= h.orig_start && o0 < h.orig_end {
                    return Some(idx);
                }
            }
            if let Some(m1) = mod_1based {
                let m0 = m1.saturating_sub(1);
                if m0 >= h.mod_start && m0 < h.mod_end {
                    return Some(idx);
                }
            }
        }
        None
    }

    fn moved_badge_for_row(&self, orig_1based: Option<usize>, mod_1based: Option<usize>) -> Option<String> {
        for mv in &self.model.moved_blocks {
            if let Some(o1) = orig_1based {
                if o1.saturating_sub(1) == mv.orig_start {
                    return Some(format!(
                        "Moved → L{}-L{}",
                        mv.mod_start + 1,
                        mv.mod_end
                    ));
                }
            }
            if let Some(m1) = mod_1based {
                if m1.saturating_sub(1) == mv.mod_start {
                    return Some(format!(
                        "Moved ← L{}-L{}",
                        mv.orig_start + 1,
                        mv.orig_end
                    ));
                }
            }
        }
        None
    }

    fn hidden_region_for_equal_line(&self, orig_0based: usize, mod_0based: usize) -> Option<usize> {
        if !self.hide_unchanged_regions {
            return None;
        }
        for (idx, reg) in self.model.hidden_regions.iter().enumerate() {
            if self.expanded_regions.contains(&idx) {
                continue;
            }
            if orig_0based >= reg.orig_start
                && orig_0based < reg.orig_end
                && mod_0based >= reg.mod_start
                && mod_0based < reg.mod_end
            {
                return Some(idx);
            }
        }
        None
    }

    fn build_side_by_side_display(&self) -> Vec<DisplaySideBySideItem> {
        let mut out = Vec::with_capacity(self.model.side_by_side_rows.len());
        let mut emitted_regions = BTreeSet::new();

        for row in &self.model.side_by_side_rows {
            let orig_1 = row.left.as_ref().and_then(|c| c.line_num);
            let mod_1 = row.right.as_ref().and_then(|c| c.line_num);
            if row.kind == DiffOpKind::Equal {
                if let (Some(o1), Some(m1)) = (orig_1, mod_1) {
                    if let Some(reg_idx) =
                        self.hidden_region_for_equal_line(o1 - 1, m1 - 1)
                    {
                        if emitted_regions.insert(reg_idx) {
                            out.push(DisplaySideBySideItem::CollapsedBand {
                                region_index: reg_idx,
                                region: self.model.hidden_regions[reg_idx],
                            });
                        }
                        continue;
                    }
                }
            }
            let hunk_index = if row.kind == DiffOpKind::Equal {
                None
            } else {
                self.hunk_index_for_row(orig_1, mod_1)
            };
            let moved_badge = self.moved_badge_for_row(orig_1, mod_1);
            out.push(DisplaySideBySideItem::Row {
                row: row.clone(),
                hunk_index,
                moved_badge,
            });
        }
        out
    }

    fn build_inline_display(&self) -> Vec<DisplayInlineItem> {
        let mut out = Vec::with_capacity(self.model.inline_rows.len());
        let mut emitted_regions = BTreeSet::new();

        for row in &self.model.inline_rows {
            if row.kind == DiffOpKind::Equal {
                if let (Some(o1), Some(m1)) = (row.old_line, row.new_line) {
                    if let Some(reg_idx) =
                        self.hidden_region_for_equal_line(o1 - 1, m1 - 1)
                    {
                        if emitted_regions.insert(reg_idx) {
                            out.push(DisplayInlineItem::CollapsedBand {
                                region_index: reg_idx,
                                region: self.model.hidden_regions[reg_idx],
                            });
                        }
                        continue;
                    }
                }
            }
            let hunk_index = if row.kind == DiffOpKind::Equal {
                None
            } else {
                self.hunk_index_for_row(row.old_line, row.new_line)
            };
            out.push(DisplayInlineItem::Row {
                row: row.clone(),
                hunk_index,
            });
        }
        out
    }

    /// Returns the number of visible display rows (accounting for collapsed unchanged bands).
    pub fn visible_display_row_count(&self) -> usize {
        match self.mode {
            DiffViewMode::SideBySide => self.build_side_by_side_display().len(),
            DiffViewMode::Inline => self.build_inline_display().len(),
        }
    }

    fn handle_key_event(&mut self, key: &KeyEvent) -> EventResult {
        if self.accessible_viewer.visible {
            if key.modifiers.alt && key.key == KeyCode::F5 {
                if key.modifiers.shift {
                    self.open_accessible_diff_viewer_prev();
                } else {
                    self.open_accessible_diff_viewer_next();
                }
                return EventResult::Consumed;
            }
            match &key.key {
                KeyCode::ArrowUp => {
                    self.accessible_viewer.move_focus(-1);
                    return EventResult::Consumed;
                }
                KeyCode::ArrowDown => {
                    self.accessible_viewer.move_focus(1);
                    return EventResult::Consumed;
                }
                KeyCode::Home => {
                    self.accessible_viewer.set_focus_line(0);
                    return EventResult::Consumed;
                }
                KeyCode::End => {
                    let last = self.accessible_viewer.lines.len().saturating_sub(1);
                    self.accessible_viewer.set_focus_line(last);
                    return EventResult::Consumed;
                }
                KeyCode::PageUp => {
                    let step = self.hit_regions.read().accessible.visible_rows.max(1) as isize;
                    self.accessible_viewer.move_focus(-step);
                    return EventResult::Consumed;
                }
                KeyCode::PageDown => {
                    let step = self.hit_regions.read().accessible.visible_rows.max(1) as isize;
                    self.accessible_viewer.move_focus(step);
                    return EventResult::Consumed;
                }
                KeyCode::Enter => {
                    self.jump_to_focused_accessible_diff_line();
                    return EventResult::Consumed;
                }
                KeyCode::Escape
                    if !key.modifiers.ctrl
                        && !key.modifiers.alt
                        && !key.modifiers.shift
                        && !key.modifiers.meta =>
                {
                    self.close_accessible_diff_viewer();
                    return EventResult::Consumed;
                }
                KeyCode::Char(_)
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Tab
                | KeyCode::Space => {
                    return EventResult::Consumed;
                }
                _ => return EventResult::Ignored,
            }
        }

        // Hunk navigation: Alt+F5 / Shift+Alt+F5
        if key.modifiers.alt && key.key == KeyCode::F5 {
            if key.modifiers.shift {
                self.prev_hunk();
            } else {
                self.next_hunk();
            }
            return EventResult::Consumed;
        }

        // Undo / Redo
        let primary_mod = key.modifiers.ctrl || key.modifiers.meta;
        if primary_mod {
            match key.key {
                KeyCode::Char('z') | KeyCode::Char('Z') => {
                    if key.modifiers.shift {
                        self.redo();
                    } else {
                        self.undo();
                    }
                    return EventResult::Consumed;
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.redo();
                    return EventResult::Consumed;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let pane = self.active_pane;
                    let (buf, cursor, _) = self.pane_parts_mut(pane);
                    let end = buf.offset_to_position(buf.len());
                    *cursor.primary_mut() =
                        Selection::new(Position::new(0, 0), Position::new(end.0, end.1));
                    return EventResult::Consumed;
                }
                _ => {}
            }
        }

        // Navigation keys (work even in read-only pane)
        match &key.key {
            KeyCode::ArrowLeft | KeyCode::ArrowRight | KeyCode::ArrowUp | KeyCode::ArrowDown
            | KeyCode::Home | KeyCode::End => {
                self.move_cursor_key(&key.key, key.modifiers.shift);
                return EventResult::Consumed;
            }
            _ => {}
        }

        if !self.is_active_pane_editable() {
            return EventResult::Ignored;
        }

        match &key.key {
            KeyCode::Backspace => {
                self.backspace();
                EventResult::Consumed
            }
            KeyCode::Delete => {
                self.delete_forward();
                EventResult::Consumed
            }
            KeyCode::Enter => {
                let eol = match self.active_pane {
                    DiffPane::Original => detect_eol(&self.original_text, &self.modified_text),
                    DiffPane::Modified => detect_eol(&self.modified_text, &self.original_text),
                };
                self.insert_text(eol);
                EventResult::Consumed
            }
            KeyCode::Tab => {
                self.insert_text("    ");
                EventResult::Consumed
            }
            KeyCode::Char(c) if !primary_mod && !key.modifiers.alt => {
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
                self.insert_text(&s);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }

    fn move_cursor_key(&mut self, key: &KeyCode, extend: bool) {
        let pane = self.active_pane;
        let (buf, cursor, _) = self.pane_parts_mut(pane);
        let cur = cursor.primary().active;
        let line_count = buf.line_count().max(1);
        let line_len_utf16 = |l: usize| -> usize {
            buf.get_line_content(l)
                .map_or(0, |s| s.encode_utf16().count())
        };

        let next = match key {
            KeyCode::ArrowLeft => {
                let off = buf.position_to_offset(cur.line, cur.column);
                if off > 0 {
                    let mut prev = buf.prev_char_boundary(off);
                    if prev > 0
                        && buf.get_byte(prev) == Some(b'\n')
                        && buf.get_byte(prev - 1) == Some(b'\r')
                    {
                        prev -= 1;
                    }
                    let (nl, nc) = buf.offset_to_position(prev);
                    Position::new(nl, nc)
                } else {
                    cur
                }
            }
            KeyCode::ArrowRight => {
                let off = buf.position_to_offset(cur.line, cur.column);
                if off < buf.len() {
                    let mut next_off = buf.next_char_boundary(off);
                    if buf.get_byte(off) == Some(b'\r') && buf.get_byte(next_off) == Some(b'\n') {
                        next_off = buf.next_char_boundary(next_off);
                    }
                    let (nl, nc) = buf.offset_to_position(next_off);
                    Position::new(nl, nc)
                } else {
                    cur
                }
            }
            KeyCode::ArrowUp => {
                if cur.line > 0 {
                    let nl = cur.line - 1;
                    let off = buf.position_to_offset(nl, cur.column.min(line_len_utf16(nl)));
                    let (sl, sc) = buf.offset_to_position(off);
                    Position::new(sl, sc)
                } else {
                    Position::new(0, 0)
                }
            }
            KeyCode::ArrowDown => {
                if cur.line + 1 < line_count {
                    let nl = cur.line + 1;
                    let off = buf.position_to_offset(nl, cur.column.min(line_len_utf16(nl)));
                    let (sl, sc) = buf.offset_to_position(off);
                    Position::new(sl, sc)
                } else {
                    let last = line_count - 1;
                    Position::new(last, line_len_utf16(last))
                }
            }
            KeyCode::Home => Position::new(cur.line, 0),
            KeyCode::End => Position::new(cur.line, line_len_utf16(cur.line)),
            _ => cur,
        };

        if extend {
            let anchor = cursor.primary().anchor;
            *cursor.primary_mut() = Selection::new(anchor, next);
        } else {
            cursor.set_primary(next);
        }
    }

    fn handle_content_click(&mut self, pos: Point, content_rect: Rect) -> bool {
        let (line_h, char_w) = {
            let hr = self.hit_regions.read();
            (
                if hr.last_line_height > 0.0 {
                    hr.last_line_height
                } else {
                    20.0
                },
                if hr.last_char_width > 0.0 {
                    hr.last_char_width
                } else {
                    8.0
                },
            )
        };
        let scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let visual_row =
            (((pos.y - content_rect.min_y()) / line_h) + scroll_top).floor().max(0.0) as usize;

        match self.mode {
            DiffViewMode::SideBySide => {
                let half_w = content_rect.width() / 2.0;
                let gutter_w = (4.0 * char_w).max(36.0);
                let display = self.build_side_by_side_display();
                let Some(item) = display.get(visual_row) else {
                    return false;
                };
                match item {
                    DisplaySideBySideItem::CollapsedBand { region_index, .. } => {
                        self.expand_unchanged_region(*region_index);
                        true
                    }
                    DisplaySideBySideItem::Row { row, hunk_index, .. } => {
                        if let Some(hi) = *hunk_index {
                            self.active_hunk = Some(hi);
                        }
                        let is_right = pos.x >= content_rect.min_x() + half_w;
                        if is_right {
                            self.active_pane = DiffPane::Modified;
                            if let Some(cell) = &row.right {
                                if let Some(l1) = cell.line_num {
                                    let text_x = content_rect.min_x() + half_w + 1.0 + gutter_w + 6.0;
                                    let col = ((pos.x - text_x) / char_w).round().max(0.0) as usize;
                                    self.set_cursor_position(
                                        DiffPane::Modified,
                                        Position::new(l1.saturating_sub(1), col),
                                    );
                                }
                            }
                        } else {
                            self.active_pane = DiffPane::Original;
                            if let Some(cell) = &row.left {
                                if let Some(l1) = cell.line_num {
                                    let text_x = content_rect.min_x() + gutter_w + 6.0;
                                    let col = ((pos.x - text_x) / char_w).round().max(0.0) as usize;
                                    self.set_cursor_position(
                                        DiffPane::Original,
                                        Position::new(l1.saturating_sub(1), col),
                                    );
                                }
                            }
                        }
                        true
                    }
                }
            }
            DiffViewMode::Inline => {
                let single_gutter_w = (4.0 * char_w).max(32.0);
                let total_gutter_w = single_gutter_w * 2.0 + 16.0;
                let display = self.build_inline_display();
                let Some(item) = display.get(visual_row) else {
                    return false;
                };
                match item {
                    DisplayInlineItem::CollapsedBand { region_index, .. } => {
                        self.expand_unchanged_region(*region_index);
                        true
                    }
                    DisplayInlineItem::Row { row, hunk_index, .. } => {
                        if let Some(hi) = *hunk_index {
                            self.active_hunk = Some(hi);
                        }
                        let text_x = content_rect.min_x() + total_gutter_w + 6.0;
                        let col = ((pos.x - text_x) / char_w).round().max(0.0) as usize;
                        if let Some(n1) = row.new_line {
                            self.active_pane = DiffPane::Modified;
                            self.set_cursor_position(
                                DiffPane::Modified,
                                Position::new(n1.saturating_sub(1), col),
                            );
                        } else if let Some(o1) = row.old_line {
                            self.active_pane = DiffPane::Original;
                            self.set_cursor_position(
                                DiffPane::Original,
                                Position::new(o1.saturating_sub(1), col),
                            );
                        }
                        true
                    }
                }
            }
        }
    }
}

impl View for DiffEditorView {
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

        // 1. Overall background
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        // 2. Toolbar Header (height 28.0)
        let header_h = 28.0;
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let mut hit = DiffHitRegions {
            last_line_height: font.line_height,
            last_char_width: font.char_width,
            ..DiffHitRegions::default()
        };

        // Title
        let title_size = font.font_size * 0.9;
        let title_w = font.text_width_sized(&self.title, title_size);
        scene.push_finite_text(
            GlyphRun::new(
                self.title.clone(),
                Point::new(bounds.min_x() + 10.0, bounds.min_y() + 5.0),
                Rect::from_xywh(
                    bounds.min_x() + 10.0,
                    bounds.min_y() + 5.0,
                    title_w,
                    font.line_height,
                ),
                theme.editor_foreground,
                title_size,
            )
            .with_font_metrics(font),
        );

        // Stats badge: "+X -Y" and hunk counter
        let hunk_info = if self.model.hunks.is_empty() {
            String::new()
        } else {
            let cur = self.active_hunk.map_or(1, |i| i + 1);
            format!("  [{cur}/{}]", self.model.hunks.len())
        };
        let moved_info = if self.model.moved_blocks.is_empty() {
            String::new()
        } else {
            format!("  ({} moved)", self.model.moved_blocks.len())
        };
        let stats_text = format!(
            "+{} -{}{}{}",
            self.model.additions, self.model.deletions, hunk_info, moved_info
        );
        let stats_size = font.font_size * 0.85;
        let stats_w = font.text_width_sized(&stats_text, stats_size);
        let stats_x = bounds.min_x() + 20.0 + title_w;
        scene.push_finite_text(
            GlyphRun::new(
                stats_text,
                Point::new(stats_x, bounds.min_y() + 5.0),
                Rect::from_xywh(stats_x, bounds.min_y() + 5.0, stats_w, font.line_height),
                theme.editor_info_foreground,
                stats_size,
            )
            .with_font_metrics(font),
        );

        // Right-aligned toolbar buttons (mode toggle + hunk nav + collapse + stage/revert)
        let btn_size = font.font_size * 0.8;
        let btn_y = bounds.min_y() + 3.0;
        let btn_h = header_h - 6.0;
        let mut cursor_right = bounds.max_x() - 12.0;

        let mode_label = match self.mode {
            DiffViewMode::SideBySide => "Mode: Side-by-Side (click to switch)",
            DiffViewMode::Inline => "Mode: Inline (click to switch)",
        };
        let mode_w = font.text_width_sized(mode_label, btn_size) + 16.0;
        let btn_rect = Rect::from_xywh(cursor_right - mode_w, btn_y, mode_w, btn_h);
        if btn_rect.is_finite_positive() {
            *self.header_button_bounds.write() = Some(btn_rect);
            draw_toolbar_button(scene, btn_rect, mode_label, btn_size, false, theme, font);
            cursor_right = btn_rect.min_x() - 6.0;
        } else {
            *self.header_button_bounds.write() = None;
        }

        let mut push_btn = |label: &str, active: bool| -> Option<Rect> {
            let w = font.text_width_sized(label, btn_size) + 12.0;
            if cursor_right - w <= stats_x + stats_w + 8.0 {
                return None;
            }
            let r = Rect::from_xywh(cursor_right - w, btn_y, w, btn_h);
            if r.is_finite_positive() {
                draw_toolbar_button(scene, r, label, btn_size, active, theme, font);
                cursor_right = r.min_x() - 4.0;
                Some(r)
            } else {
                None
            }
        };

        hit.next_hunk_btn = push_btn("↓", false);
        hit.prev_hunk_btn = push_btn("↑", false);
        hit.toggle_collapse_btn = push_btn(
            if self.hide_unchanged_regions {
                "Expand All"
            } else {
                "Collapse"
            },
            self.hide_unchanged_regions,
        );
        if self.active_hunk.is_some() {
            hit.revert_hunk_btn = push_btn("Revert", false);
            hit.stage_hunk_btn = push_btn("Stage", false);
        }

        // 3. Diff Content Area
        let content_y = bounds.min_y() + header_h;
        let content_h = (bounds.height() - header_h).max(0.0);
        let content_rect = Rect::from_xywh(bounds.min_x(), content_y, bounds.width(), content_h);
        if !content_rect.is_finite_positive() {
            *self.hit_regions.write() = hit;
            return;
        }
        hit.content_rect = Some(content_rect);

        match self.mode {
            DiffViewMode::SideBySide => {
                self.render_side_by_side(content_rect, theme, font, &mut hit, scene);
            }
            DiffViewMode::Inline => {
                self.render_inline(content_rect, theme, font, &mut hit, scene);
            }
        }

        if self.accessible_viewer.visible {
            hit.accessible = render_accessible_diff_viewer(
                &self.accessible_viewer,
                self.model.hunks.len(),
                content_rect,
                theme,
                font,
                scene,
            );
        }

        *self.hit_regions.write() = hit;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::KeyDown(key) => self.handle_key_event(key),
            InputEvent::MouseDown(mouse) => {
                if !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }
                if mouse.button != MouseButton::Left {
                    return EventResult::Ignored;
                }
                if self.accessible_viewer.visible {
                    let acc_hr = self.hit_regions.read().accessible.clone();
                    if acc_hr.close_btn.is_some_and(|r| r.contains(mouse.position)) {
                        self.close_accessible_diff_viewer();
                        return EventResult::Consumed;
                    }
                    for (line_idx, rect) in &acc_hr.line_rects {
                        if rect.contains(mouse.position) {
                            self.accessible_viewer.set_focus_line(*line_idx);
                            return EventResult::Consumed;
                        }
                    }
                    if acc_hr
                        .overlay_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        return EventResult::Consumed;
                    }
                }
                let clicked_mode = self
                    .header_button_bounds
                    .read()
                    .is_some_and(|b| b.is_finite_positive() && b.contains(mouse.position));
                if clicked_mode {
                    self.toggle_mode();
                    return EventResult::Consumed;
                }

                let hr = self.hit_regions.read().clone();
                if hr.prev_hunk_btn.is_some_and(|r| r.contains(mouse.position)) {
                    self.prev_hunk();
                    return EventResult::Consumed;
                }
                if hr.next_hunk_btn.is_some_and(|r| r.contains(mouse.position)) {
                    self.next_hunk();
                    return EventResult::Consumed;
                }
                if hr
                    .toggle_collapse_btn
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    let next = !self.hide_unchanged_regions;
                    self.set_hide_unchanged_regions(next);
                    return EventResult::Consumed;
                }
                if hr.stage_hunk_btn.is_some_and(|r| r.contains(mouse.position)) {
                    if let Some(hi) = self.active_hunk {
                        self.stage_hunk(hi);
                    }
                    return EventResult::Consumed;
                }
                if hr
                    .revert_hunk_btn
                    .is_some_and(|r| r.contains(mouse.position))
                {
                    if let Some(hi) = self.active_hunk {
                        self.revert_hunk(hi);
                    }
                    return EventResult::Consumed;
                }
                for (reg_idx, r) in &hr.collapse_bands {
                    if r.contains(mouse.position) {
                        self.expand_unchanged_region(*reg_idx);
                        return EventResult::Consumed;
                    }
                }
                for (hunk_idx, r) in &hr.hunk_stage_buttons {
                    if r.contains(mouse.position) {
                        self.stage_hunk(*hunk_idx);
                        return EventResult::Consumed;
                    }
                }
                for (hunk_idx, r) in &hr.hunk_revert_buttons {
                    if r.contains(mouse.position) {
                        self.revert_hunk(*hunk_idx);
                        return EventResult::Consumed;
                    }
                }
                if let Some(cr) = hr.content_rect {
                    if cr.contains(mouse.position) && self.handle_content_click(mouse.position, cr)
                    {
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let over_accessible_overlay = self.accessible_viewer.visible
                    && self
                        .hit_regions
                        .read()
                        .accessible
                        .overlay_rect
                        .is_some_and(|r| r.contains(scroll.position));
                if over_accessible_overlay {
                    if scroll.delta_y.is_finite() {
                        let delta = scroll.delta_y.round() as isize;
                        if delta != 0 {
                            self.accessible_viewer.scroll_by(delta);
                        }
                    }
                    return EventResult::Consumed;
                }
                let total_rows = self.visible_display_row_count();
                let max_scroll = (total_rows as f32 - 5.0).max(0.0);
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll;
                    return EventResult::Ignored;
                }
                let next = safe_scroll + scroll.delta_y;
                self.scroll_top = if next.is_nan() {
                    0.0
                } else {
                    next.clamp(0.0, max_scroll)
                };
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

impl DiffEditorView {
    fn render_side_by_side(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        hit: &mut DiffHitRegions,
        scene: &mut Scene,
    ) {
        let half_w = bounds.width() / 2.0;
        let gutter_w = (4.0 * font.char_width).max(36.0);
        if !half_w.is_finite() || !gutter_w.is_finite() {
            return;
        }

        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(
                bounds.min_x() + half_w,
                bounds.min_y(),
                1.0,
                bounds.height(),
            ))
            .with_background(theme.diff.border),
        );

        let display = self.build_side_by_side_display();
        let max_scroll = (display.len() as f32 - 5.0).max(0.0);
        let scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };

        let visible_lines = (bounds.height() / font.line_height)
            .ceil()
            .clamp(0.0, usize::MAX as f32) as usize;
        let visible_lines = visible_lines.saturating_add(1);
        let start_row = (scroll_top.floor() as usize).min(display.len().saturating_sub(1));
        let end_row = start_row.saturating_add(visible_lines).min(display.len());

        let added_bg = theme.diff.inserted_line_bg;
        let deleted_bg = theme.diff.removed_line_bg;
        let gutter_added_bg = theme.diff.gutter_inserted_line_bg;
        let gutter_deleted_bg = theme.diff.gutter_removed_line_bg;
        let filler_bg = theme.diff.diagonal_fill;
        let word_del_bg = theme.diff.removed_text_bg;
        let word_ins_bg = theme.diff.inserted_text_bg;

        let mut orig_hl = self.orig_highlighter.lock();
        let mut mod_hl = self.mod_highlighter.lock();
        let mut seen_hunk_actions = BTreeSet::new();

        for (disp_idx, item) in display
            .iter()
            .enumerate()
            .take(end_row)
            .skip(start_row)
        {
            let row_y = bounds.min_y() + (disp_idx as f32 - scroll_top) * font.line_height;
            if !row_y.is_finite() || !(row_y + font.line_height).is_finite() {
                if row_y.is_nan() || row_y > 0.0 {
                    break;
                }
                continue;
            }

            match item {
                DisplaySideBySideItem::CollapsedBand {
                    region_index,
                    region,
                } => {
                    let band_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, bounds.width(), font.line_height);
                    if band_rect.is_finite_positive() {
                        hit.collapse_bands.push((*region_index, band_rect));
                        scene.push_finite_quad(
                            Quad::new(band_rect)
                                .with_background(theme.diff.unchanged_region_bg)
                                .with_border_edges(
                                    theme.panel_border,
                                    Edges::new(1.0, 0.0, 1.0, 0.0),
                                ),
                        );
                        let label = format!(
                            "⋯ {} hidden unchanged lines (L{}–L{}) — click to expand ⋯",
                            region.line_count(),
                            region.orig_start + 1,
                            region.orig_end
                        );
                        let label_size = font.font_size * 0.85;
                        let lw = font.text_width_sized(&label, label_size);
                        let lx = bounds.min_x() + ((bounds.width() - lw) / 2.0).max(8.0);
                        scene.push_finite_text(
                            GlyphRun::new(
                                label,
                                Point::new(lx, row_y + 1.0),
                                Rect::from_xywh(lx, row_y, lw.min(bounds.width()), font.line_height),
                                theme.diff.unchanged_region_fg,
                                label_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
                DisplaySideBySideItem::Row {
                    row,
                    hunk_index,
                    moved_badge,
                    ..
                } => {
                    let word_spans: Option<&[WordSpan]> = match (&row.left, &row.right) {
                        (Some(l), Some(r)) if row.kind == DiffOpKind::Modify => {
                            if let (Some(o1), Some(m1)) = (l.line_num, r.line_num) {
                                self.model.word_spans_for_pair(o1 - 1, m1 - 1)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };

                    // --- Left Pane (Original) ---
                    let left_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, half_w, font.line_height);
                    let left_gutter_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, gutter_w, font.line_height);
                    scene.push_finite_quad(
                        Quad::new(left_gutter_rect).with_background(theme.editor_gutter_background),
                    );

                    if let Some(left_cell) = &row.left {
                        if left_cell.kind == DiffOpKind::Delete
                            || left_cell.kind == DiffOpKind::Modify
                        {
                            scene.push_finite_quad(
                                Quad::new(left_gutter_rect).with_background(gutter_deleted_bg),
                            );
                            scene.push_finite_quad(
                                Quad::new(left_rect).with_background(deleted_bg),
                            );
                        }

                        if let Some(num) = left_cell.line_num {
                            render_line_number(
                                scene,
                                num,
                                bounds.min_x() + gutter_w - 4.0,
                                row_y,
                                theme.editor_line_number,
                                font,
                            );
                        }

                        let text_x = bounds.min_x() + gutter_w + 6.0;
                        let text_w = (half_w - gutter_w - 8.0).max(0.0);

                        if let Some(spans) = word_spans {
                            for sp in spans {
                                if sp.orig_end > sp.orig_start {
                                    let sx = font.line_utf16_col_x(&left_cell.text, sp.orig_start, 4);
                                    let ex = font.line_utf16_col_x(&left_cell.text, sp.orig_end, 4);
                                    let r = Rect::from_xywh(
                                        text_x + sx,
                                        row_y,
                                        (ex - sx).max(2.0).min(text_w),
                                        font.line_height,
                                    );
                                    scene.push_finite_quad(Quad::new(r).with_background(word_del_bg));
                                }
                            }
                        }

                        let line_0 = left_cell.line_num.map_or(0, |n| n.saturating_sub(1));
                        render_highlighted_line(
                            scene,
                            &left_cell.text,
                            line_0,
                            text_x,
                            row_y,
                            text_w,
                            orig_hl.as_mut(),
                            theme.editor_foreground,
                            font,
                        );

                        if self.original_editable && self.active_pane == DiffPane::Original {
                            let cur = self.original_cursor.primary().active;
                            if left_cell.line_num == Some(cur.line + 1) {
                                let cx = text_x + font.line_utf16_col_x(&left_cell.text, cur.column, 4);
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(cx, row_y, 2.0, font.line_height))
                                        .with_background(theme.editor_cursor),
                                );
                            }
                        }
                    } else {
                        scene.push_finite_quad(Quad::new(left_rect).with_background(filler_bg));
                    }

                    // --- Right Pane (Modified) ---
                    let right_x = bounds.min_x() + half_w + 1.0;
                    let right_w = bounds.width() - half_w - 1.0;
                    let right_rect = Rect::from_xywh(right_x, row_y, right_w, font.line_height);
                    let right_gutter_rect =
                        Rect::from_xywh(right_x, row_y, gutter_w, font.line_height);
                    scene.push_finite_quad(
                        Quad::new(right_gutter_rect)
                            .with_background(theme.editor_gutter_background),
                    );

                    if let Some(right_cell) = &row.right {
                        if right_cell.kind == DiffOpKind::Insert
                            || right_cell.kind == DiffOpKind::Modify
                        {
                            scene.push_finite_quad(
                                Quad::new(right_gutter_rect).with_background(gutter_added_bg),
                            );
                            scene.push_finite_quad(Quad::new(right_rect).with_background(added_bg));
                        }

                        if let Some(num) = right_cell.line_num {
                            render_line_number(
                                scene,
                                num,
                                right_x + gutter_w - 4.0,
                                row_y,
                                theme.editor_line_number,
                                font,
                            );
                        }

                        let text_x = right_x + gutter_w + 6.0;
                        let text_w = (right_w - gutter_w - 8.0).max(0.0);

                        if let Some(spans) = word_spans {
                            for sp in spans {
                                if sp.mod_end > sp.mod_start {
                                    let sx = font.line_utf16_col_x(&right_cell.text, sp.mod_start, 4);
                                    let ex = font.line_utf16_col_x(&right_cell.text, sp.mod_end, 4);
                                    let r = Rect::from_xywh(
                                        text_x + sx,
                                        row_y,
                                        (ex - sx).max(2.0).min(text_w),
                                        font.line_height,
                                    );
                                    scene.push_finite_quad(Quad::new(r).with_background(word_ins_bg));
                                }
                            }
                        }

                        let line_0 = right_cell.line_num.map_or(0, |n| n.saturating_sub(1));
                        render_highlighted_line(
                            scene,
                            &right_cell.text,
                            line_0,
                            text_x,
                            row_y,
                            text_w,
                            mod_hl.as_mut(),
                            theme.editor_foreground,
                            font,
                        );

                        if self.modified_editable && self.active_pane == DiffPane::Modified {
                            let cur = self.modified_cursor.primary().active;
                            if right_cell.line_num == Some(cur.line + 1) {
                                let cx = text_x + font.line_utf16_col_x(&right_cell.text, cur.column, 4);
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(cx, row_y, 2.0, font.line_height))
                                        .with_background(theme.editor_cursor),
                                );
                            }
                        }
                    } else {
                        scene.push_finite_quad(Quad::new(right_rect).with_background(filler_bg));
                    }

                    // Active hunk indicator + inline per-hunk Stage/Revert buttons on first row of hunk
                    if let Some(hi) = *hunk_index {
                        if self.active_hunk == Some(hi) {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(bounds.min_x(), row_y, 2.0, font.line_height))
                                    .with_background(theme.activity_bar_active_border),
                            );
                        }
                        if seen_hunk_actions.insert(hi) && right_w > 180.0 {
                            let act_size = font.font_size * 0.72;
                            let rev_w = font.text_width_sized("↺", act_size) + 10.0;
                            let stg_w = font.text_width_sized("+", act_size) + 10.0;
                            let rev_rect = Rect::from_xywh(
                                bounds.max_x() - rev_w - 6.0,
                                row_y + 1.0,
                                rev_w,
                                (font.line_height - 2.0).max(4.0),
                            );
                            let stg_rect = Rect::from_xywh(
                                rev_rect.min_x() - stg_w - 4.0,
                                row_y + 1.0,
                                stg_w,
                                (font.line_height - 2.0).max(4.0),
                            );
                            if rev_rect.is_finite_positive() {
                                hit.hunk_revert_buttons.push((hi, rev_rect));
                                draw_toolbar_button(scene, rev_rect, "↺", act_size, false, theme, font);
                            }
                            if stg_rect.is_finite_positive() {
                                hit.hunk_stage_buttons.push((hi, stg_rect));
                                let is_staged = self.staged_hunks.contains(&hi);
                                draw_toolbar_button(scene, stg_rect, "+", act_size, is_staged, theme, font);
                            }
                        }
                    }

                    // Moved-code badge indicator
                    if let Some(badge) = moved_badge {
                        let bsize = font.font_size * 0.72;
                        let bw = font.text_width_sized(badge, bsize) + 8.0;
                        let bx = (bounds.min_x() + half_w - bw - 6.0).max(bounds.min_x() + gutter_w);
                        let br = Rect::from_xywh(bx, row_y + 1.0, bw, (font.line_height - 2.0).max(4.0));
                        if br.is_finite_positive() {
                            scene.push_finite_quad(
                                Quad::new(br)
                                    .with_background(theme.diff.move_border)
                                    .with_corner_radius(2.0),
                            );
                            scene.push_finite_text(
                                GlyphRun::new(
                                    badge.clone(),
                                    Point::new(bx + 4.0, row_y + 1.0),
                                    br,
                                    theme.editor_foreground,
                                    bsize,
                                )
                                .with_font_metrics(font),
                            );
                        }
                    }
                }
            }
        }
    }

    fn render_inline(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        hit: &mut DiffHitRegions,
        scene: &mut Scene,
    ) {
        let single_gutter_w = (4.0 * font.char_width).max(32.0);
        let total_gutter_w = single_gutter_w * 2.0 + 16.0;
        if !single_gutter_w.is_finite() || !total_gutter_w.is_finite() {
            return;
        }

        let display = self.build_inline_display();
        let max_scroll = (display.len() as f32 - 5.0).max(0.0);
        let scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };

        let visible_lines = (bounds.height() / font.line_height)
            .ceil()
            .clamp(0.0, usize::MAX as f32) as usize;
        let visible_lines = visible_lines.saturating_add(1);
        let start_row = (scroll_top.floor() as usize).min(display.len().saturating_sub(1));
        let end_row = start_row.saturating_add(visible_lines).min(display.len());

        let added_bg = theme.diff.inserted_line_bg;
        let deleted_bg = theme.diff.removed_line_bg;
        let gutter_added_bg = theme.diff.gutter_inserted_line_bg;
        let gutter_deleted_bg = theme.diff.gutter_removed_line_bg;

        let mut orig_hl = self.orig_highlighter.lock();
        let mut mod_hl = self.mod_highlighter.lock();

        for (disp_idx, item) in display
            .iter()
            .enumerate()
            .take(end_row)
            .skip(start_row)
        {
            let row_y = bounds.min_y() + (disp_idx as f32 - scroll_top) * font.line_height;
            if !row_y.is_finite() || !(row_y + font.line_height).is_finite() {
                if row_y.is_nan() || row_y > 0.0 {
                    break;
                }
                continue;
            }

            match item {
                DisplayInlineItem::CollapsedBand {
                    region_index,
                    region,
                } => {
                    let band_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, bounds.width(), font.line_height);
                    if band_rect.is_finite_positive() {
                        hit.collapse_bands.push((*region_index, band_rect));
                        scene.push_finite_quad(
                            Quad::new(band_rect)
                                .with_background(theme.diff.unchanged_region_bg)
                                .with_border_edges(
                                    theme.panel_border,
                                    Edges::new(1.0, 0.0, 1.0, 0.0),
                                ),
                        );
                        let label = format!(
                            "⋯ {} hidden unchanged lines — click to expand ⋯",
                            region.line_count()
                        );
                        let label_size = font.font_size * 0.85;
                        let lw = font.text_width_sized(&label, label_size);
                        let lx = bounds.min_x() + ((bounds.width() - lw) / 2.0).max(8.0);
                        scene.push_finite_text(
                            GlyphRun::new(
                                label,
                                Point::new(lx, row_y + 1.0),
                                Rect::from_xywh(lx, row_y, lw.min(bounds.width()), font.line_height),
                                theme.diff.unchanged_region_fg,
                                label_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
                DisplayInlineItem::Row { row, hunk_index, .. } => {
                    let line_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, bounds.width(), font.line_height);

                    match row.kind {
                        DiffOpKind::Insert => {
                            scene.push_finite_quad(Quad::new(line_rect).with_background(added_bg));
                        }
                        DiffOpKind::Delete => {
                            scene.push_finite_quad(Quad::new(line_rect).with_background(deleted_bg));
                        }
                        _ => {}
                    }

                    let gutter_rect =
                        Rect::from_xywh(bounds.min_x(), row_y, total_gutter_w, font.line_height);
                    let gutter_bg = match row.kind {
                        DiffOpKind::Insert => gutter_added_bg,
                        DiffOpKind::Delete => gutter_deleted_bg,
                        _ => theme.editor_gutter_background,
                    };
                    scene.push_finite_quad(Quad::new(gutter_rect).with_background(gutter_bg));

                    if let Some(num) = row.old_line {
                        render_line_number(
                            scene,
                            num,
                            bounds.min_x() + single_gutter_w - 2.0,
                            row_y,
                            theme.editor_line_number,
                            font,
                        );
                    }
                    if let Some(num) = row.new_line {
                        render_line_number(
                            scene,
                            num,
                            bounds.min_x() + single_gutter_w * 2.0 - 2.0,
                            row_y,
                            theme.editor_line_number,
                            font,
                        );
                    }

                    let prefix_str = row.prefix.to_string();
                    let prefix_x = bounds.min_x() + single_gutter_w * 2.0 + 4.0;
                    let prefix_color = match row.kind {
                        DiffOpKind::Insert => theme.diff.overview_inserted_fg,
                        DiffOpKind::Delete => theme.diff.overview_removed_fg,
                        _ => theme.editor_line_number,
                    };
                    scene.push_finite_text(
                        GlyphRun::new(
                            prefix_str,
                            Point::new(prefix_x, row_y),
                            Rect::from_xywh(prefix_x, row_y, 12.0, font.line_height),
                            prefix_color,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );

                    let text_x = bounds.min_x() + total_gutter_w + 6.0;
                    let text_w = (bounds.width() - total_gutter_w - 12.0).max(0.0);
                    if row.kind == DiffOpKind::Delete {
                        let line_0 = row.old_line.map_or(0, |n| n.saturating_sub(1));
                        render_highlighted_line(
                            scene,
                            &row.text,
                            line_0,
                            text_x,
                            row_y,
                            text_w,
                            orig_hl.as_mut(),
                            theme.editor_foreground,
                            font,
                        );
                    } else {
                        if let (Some(hl), Some(old_n)) = (orig_hl.as_mut(), row.old_line) {
                            let _ = hl.get_line_tokens(old_n.saturating_sub(1), &row.text);
                        }
                        let line_0 = row
                            .new_line
                            .or(row.old_line)
                            .map_or(0, |n| n.saturating_sub(1));
                        render_highlighted_line(
                            scene,
                            &row.text,
                            line_0,
                            text_x,
                            row_y,
                            text_w,
                            mod_hl.as_mut(),
                            theme.editor_foreground,
                            font,
                        );
                    }

                    if self.modified_editable
                        && self.active_pane == DiffPane::Modified
                        && row.new_line == Some(self.modified_cursor.primary().active.line + 1)
                    {
                        let col = self.modified_cursor.primary().active.column;
                        let cx = text_x + font.line_utf16_col_x(&row.text, col, 4);
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(cx, row_y, 2.0, font.line_height))
                                .with_background(theme.editor_cursor),
                        );
                    }

                    if let Some(hi) = *hunk_index {
                        if self.active_hunk == Some(hi) {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(bounds.min_x(), row_y, 2.0, font.line_height))
                                    .with_background(theme.activity_bar_active_border),
                            );
                        }
                    }
                }
            }
        }
    }
}

fn detect_eol(primary: &str, fallback: &str) -> &'static str {
    if primary.contains("\r\n") {
        "\r\n"
    } else if primary.contains('\n') {
        "\n"
    } else if fallback.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn detect_language_from_title(title: &str) -> Option<String> {
    let ext = Path::new(title)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    let lang = match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "json" | "jsonc" => "json",
        "md" | "markdown" => "markdown",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "html" | "htm" => "html",
        "css" | "scss" | "less" => "css",
        "toml" => "toml",
        "yml" | "yaml" => "yaml",
        _ => return None,
    };
    Some(lang.to_string())
}

fn build_highlighters(
    lang: Option<&str>,
) -> (Option<SyntaxHighlighter>, Option<SyntaxHighlighter>) {
    let Some(lang_id) = lang else {
        return (None, None);
    };
    let registry = GrammarRegistry::default();
    let Some(grammar) = registry.get_by_id(lang_id) else {
        return (None, None);
    };
    let theme = ThemeService::default_dark_theme();
    (
        Some(SyntaxHighlighter::new(Arc::clone(&grammar), theme.clone())),
        Some(SyntaxHighlighter::new(grammar, theme)),
    )
}

pub(super) fn render_line_number(
    scene: &mut Scene,
    num: usize,
    right_edge_x: f32,
    row_y: f32,
    color: Rgba,
    font: &FontMetrics,
) {
    let s = num.to_string();
    let size = font.font_size * 0.9;
    let w = font.text_width_sized(&s, size);
    let x = right_edge_x - w;
    scene.push_finite_text(
        GlyphRun::new(
            s,
            Point::new(x, row_y),
            Rect::from_xywh(x, row_y, w, font.line_height),
            color,
            size,
        )
        .with_font_metrics(font),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_highlighted_line(
    scene: &mut Scene,
    text: &str,
    line_idx: usize,
    text_x: f32,
    row_y: f32,
    text_w: f32,
    highlighter: Option<&mut SyntaxHighlighter>,
    default_fg: Rgba,
    font: &FontMetrics,
) {
    if text.is_empty() || text_w <= 0.0 {
        return;
    }
    if let Some(hl) = highlighter {
        let tokens = hl.get_line_tokens(line_idx, text);
        if !tokens.is_empty() {
            let mut cursor_byte = 0usize;
            for tok in tokens {
                let s = tok.start.min(text.len());
                let e = tok.end.min(text.len());
                if e <= s || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
                    continue;
                }
                if s > cursor_byte && text.is_char_boundary(cursor_byte) {
                    let gap = &text[cursor_byte..s];
                    let gx = text_x + font.line_prefix_width(text, cursor_byte, 4);
                    let gw = (text_x + text_w - gx).max(0.0);
                    if gw > 0.0 {
                        scene.push_finite_text(
                            GlyphRun::new(
                                gap.to_string(),
                                Point::new(gx, row_y),
                                Rect::from_xywh(gx, row_y, gw, font.line_height),
                                default_fg,
                                font.font_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
                let slice = &text[s..e];
                let sx = text_x + font.line_prefix_width(text, s, 4);
                let sw = (text_x + text_w - sx).max(0.0);
                if sw > 0.0 {
                    let fg = tok.color.unwrap_or(default_fg);
                    scene.push_finite_text(
                        GlyphRun::new(
                            slice.to_string(),
                            Point::new(sx, row_y),
                            Rect::from_xywh(sx, row_y, sw, font.line_height),
                            fg,
                            font.font_size,
                        )
                        .with_font_metrics(font)
                        .with_style(
                            tok.metadata.is_bold(),
                            tok.metadata.is_italic(),
                            tok.metadata.is_underline(),
                        ),
                    );
                }
                cursor_byte = e;
            }
            if cursor_byte < text.len() && text.is_char_boundary(cursor_byte) {
                let tail = &text[cursor_byte..];
                let tx = text_x + font.line_prefix_width(text, cursor_byte, 4);
                let tw = (text_x + text_w - tx).max(0.0);
                if tw > 0.0 {
                    scene.push_finite_text(
                        GlyphRun::new(
                            tail.to_string(),
                            Point::new(tx, row_y),
                            Rect::from_xywh(tx, row_y, tw, font.line_height),
                            default_fg,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
            return;
        }
    }

    scene.push_finite_text(
        GlyphRun::new(
            text.to_string(),
            Point::new(text_x, row_y),
            Rect::from_xywh(text_x, row_y, text_w, font.line_height),
            default_fg,
            font.font_size,
        )
        .with_font_metrics(font),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_toolbar_button(
    scene: &mut Scene,
    rect: Rect,
    label: &str,
    font_size: f32,
    active: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    let bg = if active {
        theme.chrome.option_active_bg
    } else {
        theme.command_palette_selected_bg
    };
    let fg = if active {
        theme.chrome.option_active_fg
    } else {
        theme.editor_foreground
    };
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(bg)
            .with_border_edges(theme.panel_border, Edges::all(1.0))
            .with_corner_radius(3.0),
    );
    let lw = font.text_width_sized(label, font_size).min(rect.width());
    let lx = rect.min_x() + ((rect.width() - lw) / 2.0).max(2.0);
    let ly = rect.min_y() + ((rect.height() - font.line_height) / 2.0).max(0.0);
    scene.push_finite_text(
        GlyphRun::new(
            label.to_string(),
            Point::new(lx, ly),
            Rect::from_xywh(lx, ly, lw, font.line_height),
            fg,
            font_size,
        )
        .with_font_metrics(font),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{SceneNode, ScrollEvent, Size};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_diff_editor_view_non_finite_bounds_scroll_and_events_safe() {
        let mut diff = DiffEditorView::new(
            "test.rs",
            "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7",
            "line 1\nline 2 modified\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8",
        );
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let assert_scene_finite = |scene: &Scene, label: &str| {
            let mut clip_depth = 0isize;
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(r) => {
                        clip_depth += 1;
                        assert!(r.is_finite(), "{}: non-finite PushClip {:?}", label, r);
                    }
                    SceneNode::PopClip => {
                        clip_depth -= 1;
                        assert!(clip_depth >= 0, "{}: clip stack underflow", label);
                    }
                    SceneNode::Quad(q) => {
                        assert!(q.bounds.is_finite(), "{}: non-finite Quad {:?}", label, q.bounds);
                    }
                    SceneNode::GlyphRun(g) => {
                        assert!(
                            g.origin.x.is_finite() && g.origin.y.is_finite(),
                            "{}: non-finite GlyphRun origin {:?}",
                            label,
                            g.origin
                        );
                        assert!(
                            g.bounds.is_finite(),
                            "{}: non-finite GlyphRun bounds {:?}",
                            label,
                            g.bounds
                        );
                    }
                    SceneNode::Shadow(s) => {
                        assert!(s.bounds.is_finite(), "{}: non-finite Shadow {:?}", label, s.bounds);
                    }
                    SceneNode::RoundedShadow(rs) => {
                        assert!(
                            rs.shadow.bounds.is_finite(),
                            "{}: non-finite RoundedShadow {:?}",
                            label,
                            rs.shadow.bounds
                        );
                    }
                    SceneNode::Image(img) => {
                        assert!(img.bounds.is_finite(), "{}: non-finite Image {:?}", label, img.bounds);
                    }
                    SceneNode::Path(p) => {
                        assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                    }
                    SceneNode::PushTransform(t) => {
                        assert!(t.m.iter().all(|v| v.is_finite()));
                    }
                    SceneNode::PopTransform => {}
                }
            }
            assert_eq!(clip_depth, 0, "{}: unbalanced clip stack", label);
        };

        for bad_bounds in [
            Rect::from_xywh(0.0, 0.0, 800.0, f32::INFINITY),
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(f32::NAN, 0.0, 800.0, 600.0),
            Rect::from_xywh(0.0, 0.0, 0.0, 600.0),
        ] {
            let mut scene = Scene::new();
            diff.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty(), "expected empty scene for {:?}", bad_bounds);
        }

        let valid_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        for bad_font in [
            FontMetrics {
                line_height: 0.0,
                ..font.clone()
            },
            FontMetrics {
                line_height: f32::NAN,
                ..font.clone()
            },
            FontMetrics {
                char_width: -1.0,
                ..font.clone()
            },
            FontMetrics {
                font_size: f32::INFINITY,
                ..font.clone()
            },
        ] {
            let mut scene = Scene::new();
            diff.render(valid_bounds, &theme, &bad_font, &mut scene);
            assert!(scene.is_empty());
        }

        for mode in [DiffViewMode::SideBySide, DiffViewMode::Inline] {
            diff.set_mode(mode);
            for st in [1e38_f32, f32::NAN, f32::INFINITY, -1e38_f32] {
                diff.scroll_top = st;
                let mut scene = Scene::new();
                diff.render(valid_bounds, &theme, &font, &mut scene);
                assert_scene_finite(&scene, &format!("mode={:?} st={}", mode, st));
                assert!(!scene.is_empty());
            }
        }

        diff.scroll_top = 2.0;
        for bad_dy in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            diff.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(400.0, 300.0), 0.0, bad_dy)),
                valid_bounds,
            );
            assert!(diff.scroll_top.is_finite() && diff.scroll_top >= 0.0);
        }

        let res = diff.handle_event(
            &InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
                Point::new(f32::NAN, 10.0),
                rustcode_platform::render::MouseButton::Left,
            )),
            valid_bounds,
        );
        assert_eq!(res, EventResult::Ignored);
    }

    #[test]
    fn test_editable_diff_editing_undo_redo_and_original_editability() {
        let mut diff = DiffEditorView::new("main.rs", "fn main() {\n    let x = 1;\n}\n", "fn main() {\n    let x = 2;\n}\n");
        let change_count = Arc::new(AtomicUsize::new(0));
        let cc = Arc::clone(&change_count);
        diff.set_on_modified_change(Arc::new(move |_| {
            cc.fetch_add(1, Ordering::SeqCst);
        }));

        // Default: modified pane is editable, original is read-only
        diff.set_active_pane(DiffPane::Original);
        assert!(!diff.insert_text("// nope"));
        diff.set_original_editable(true);
        assert!(diff.insert_text("// orig\n"));
        assert!(diff.original_text.starts_with("// orig\n"));
        assert!(diff.undo());
        assert!(diff.original_text.starts_with("fn main()"));

        // Edit modified pane via keyboard events
        diff.set_cursor_position(DiffPane::Modified, Position::new(1, 13));
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let res = diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('0'), Modifiers::none())),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(diff.modified_text.contains("let x = 20;"));
        assert!(change_count.load(Ordering::SeqCst) >= 1);

        // Undo and redo
        assert!(diff.undo());
        assert!(diff.modified_text.contains("let x = 2;"));
        assert!(diff.redo());
        assert!(diff.modified_text.contains("let x = 20;"));
    }

    #[test]
    fn test_editable_diff_hunk_nav_stage_revert_collapse_and_moved_code() {
        let orig = "\
fn alpha() {
    let a = compute_one();
    let b = compute_two();
    a + b
}

// c1
// c2
// c3
// c4
// c5
// c6
// c7
// c8
// c9
// c10
// c11
fn main() {
    let x = 1;
}
";
        let modi = "\
// c1
// c2
// c3
// c4
// c5
// c6
// c7
// c8
// c9
// c10
// c11
fn main() {
    let x = 42;
}

fn alpha() {
    let a = compute_one();
    let b = compute_two();
    a + b
}
";
        let mut diff = DiffEditorView::new("lib.rs", orig, modi);
        assert!(diff.hunk_count() >= 2);
        assert_eq!(diff.moved_blocks().len(), 1);
        assert!(!diff.model.hidden_regions.is_empty());

        // Collapse unchanged regions reduces visible rows; expanding restores them
        let full_rows = diff.visible_display_row_count();
        diff.set_hide_unchanged_regions(true);
        let collapsed_rows = diff.visible_display_row_count();
        assert!(collapsed_rows < full_rows);
        assert!(diff.expand_unchanged_region(0));
        assert_eq!(diff.visible_display_row_count(), full_rows);

        // Hunk navigation
        assert_eq!(diff.active_hunk, Some(0));
        assert_eq!(diff.next_hunk(), Some(1));
        assert_eq!(diff.prev_hunk(), Some(0));

        // Stage callback + patch
        let staged = Arc::new(AtomicUsize::new(0));
        let st = Arc::clone(&staged);
        diff.set_on_stage_hunk(Arc::new(move |patch| {
            assert!(patch.unified_patch.contains("@@"));
            st.fetch_add(1, Ordering::SeqCst);
        }));
        let patch = diff.stage_hunk(0).expect("stage patch");
        assert_eq!(patch.hunk_index, 0);
        assert_eq!(staged.load(Ordering::SeqCst), 1);

        // Revert a hunk updates modified text and recomputes diff
        let before_hunks = diff.hunk_count();
        assert!(diff.revert_hunk(0));
        assert!(diff.hunk_count() < before_hunks || diff.modified_text != modi);
    }

    #[test]
    fn test_diff_editor_emoji_cursor_backspace_and_inline_delete_highlighter_isolation() {
        // Emoji UTF-16 surrogate pair navigation & Backspace/Delete must never land mid-surrogate
        let mut diff = DiffEditorView::new("emoji.rs", "🚀a\r\nb", "🚀a\r\nb");
        diff.modified_cursor.set_primary(Position::new(0, 0));
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let font = FontMetrics::default_monospace();

        // ArrowRight over "🚀" (2 UTF-16 code units) must jump straight from col 0 to col 2
        diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(diff.modified_cursor.primary().active, Position::new(0, 2));

        // ArrowRight over 'a' -> col 3, then over CRLF -> line 1 col 0
        diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(diff.modified_cursor.primary().active, Position::new(0, 3));
        diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(diff.modified_cursor.primary().active, Position::new(1, 0));

        // ArrowLeft across CRLF -> (0, 3), then over 'a' -> (0, 2), then over "🚀" -> (0, 0)
        diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        assert_eq!(diff.modified_cursor.primary().active, Position::new(0, 3));
        diff.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        assert_eq!(diff.modified_cursor.primary().active, Position::new(0, 2));
        // Backspace at col 2 deletes the entire 4-byte emoji cleanly
        assert!(diff.backspace());
        assert_eq!(diff.modified_text, "a\r\nb");
        assert_eq!(diff.modified_cursor.primary().active, Position::new(0, 0));

        // Delete forward across CRLF deletes both `\r\n` bytes together
        diff.modified_cursor.set_primary(Position::new(0, 1));
        assert!(diff.delete_forward());
        assert_eq!(diff.modified_text, "ab");

        // Inline diff Delete row opening a block comment must NOT poison mod_highlighter state!
        let orig_rust = "/* unclosed in deleted line\nlet old = 1;\n*/\nlet kept = 2;\n";
        let mod_rust = "let kept = 2;\n";
        let mut inline_diff = DiffEditorView::new("lib.rs", orig_rust, mod_rust);
        inline_diff.set_mode(DiffViewMode::Inline);
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        inline_diff.render(bounds, &theme, &font, &mut scene);

        // Verify `mod_highlighter` still tokenizes line 0 (`let kept = 2;`) as Rust code,
        // NOT as a block comment leaked from the deleted original line `/* ...`.
        let mut mod_hl_guard = inline_diff.mod_highlighter.lock();
        let mod_hl = mod_hl_guard.as_mut().expect("rust highlighter");
        let tokens = mod_hl.get_line_tokens(0, "let kept = 2;");
        assert!(
            tokens.len() >= 2,
            "modified line should be tokenized as Rust code, not a single leaked block comment"
        );
    }

    #[test]
    fn diff_editor_ignores_f7_and_navigates_hunks_with_alt_f5() {
        let mut diff = DiffEditorView::new(
            "demo.rs",
            "a\nb\nc\nd\ne\n",
            "a\nB\nc\nd\nE\n",
        );
        assert_eq!(diff.model.hunks.len(), 2);
        assert_eq!(diff.active_hunk, Some(0));

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let f7 = InputEvent::KeyDown(KeyEvent::new(KeyCode::F7, Modifiers::none()));
        let shift_f7 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F7,
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        ));
        let alt_f5 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F5,
            Modifiers {
                alt: true,
                ..Modifiers::none()
            },
        ));
        let shift_alt_f5 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F5,
            Modifiers {
                shift: true,
                alt: true,
                ..Modifiers::none()
            },
        ));

        assert_eq!(diff.handle_event(&f7, bounds), EventResult::Ignored);
        assert_eq!(diff.active_hunk, Some(0));
        assert_eq!(diff.handle_event(&shift_f7, bounds), EventResult::Ignored);
        assert_eq!(diff.active_hunk, Some(0));

        assert_eq!(diff.handle_event(&alt_f5, bounds), EventResult::Consumed);
        assert_eq!(diff.active_hunk, Some(1));
        assert_eq!(diff.handle_event(&shift_alt_f5, bounds), EventResult::Consumed);
        assert_eq!(diff.active_hunk, Some(0));
    }

    #[test]
    fn accessible_diff_viewer_navigation_wrapping_keyboard_mouse_and_rendering() {
        use crate::diff::AccessibleDiffLineKind;
        use rustcode_platform::render::MouseEvent;

        let orig = "line1\nold_a\nold_b\nmid1\nmid2\nmid3\nmid4\nold_tail\nend\n";
        let modi = "line1\nnew_a\nnew_b\nnew_c\nmid1\nmid2\nmid3\nmid4\nnew_tail\nend\n";
        let mut diff = DiffEditorView::new("sample.rs", orig, modi);
        assert_eq!(diff.hunk_count(), 2);
        assert!(!diff.is_accessible_diff_viewer_visible());

        // Opening with next selects hunk 0 and focuses the first changed line (`- old_a`).
        let ann1 = diff.open_accessible_diff_viewer_next();
        assert!(diff.is_accessible_diff_viewer_visible());
        assert_eq!(diff.accessible_viewer.current_diff_index, 0);
        assert_eq!(diff.active_hunk, Some(0));
        assert!(ann1.contains("Difference 1 of 2"), "got: {ann1}");
        assert!(ann1.contains("original lines 2-3"), "got: {ann1}");
        assert!(ann1.contains("modified lines 2-4"), "got: {ann1}");
        assert!(ann1.contains("- old_a"), "got: {ann1}");

        // Unified lines include context before, `-` deleted, `+` inserted, and context after.
        assert_eq!(
            diff.accessible_viewer.lines[0].kind,
            AccessibleDiffLineKind::Unchanged
        );
        assert_eq!(diff.accessible_viewer.lines[0].orig_line, Some(1));
        assert_eq!(diff.accessible_viewer.lines[0].mod_line, Some(1));
        assert_eq!(diff.accessible_viewer.focused_line_index, 1);
        assert_eq!(
            diff.accessible_diff_viewer_focused_line().unwrap().kind,
            AccessibleDiffLineKind::Deleted
        );
        assert_eq!(
            diff.accessible_diff_viewer_focused_line().unwrap().prefix,
            '-'
        );

        // Next wraps 0 -> 1 -> 0; prev wraps 0 -> 1 -> 0.
        let ann2 = diff.open_accessible_diff_viewer_next();
        assert_eq!(diff.accessible_viewer.current_diff_index, 1);
        assert_eq!(diff.active_hunk, Some(1));
        assert!(ann2.contains("Difference 2 of 2"), "got: {ann2}");
        assert!(ann2.contains("old_tail"), "got: {ann2}");

        let ann_wrap_next = diff.open_accessible_diff_viewer_next();
        assert_eq!(diff.accessible_viewer.current_diff_index, 0);
        assert!(ann_wrap_next.contains("Difference 1 of 2"));

        let ann_wrap_prev = diff.open_accessible_diff_viewer_prev();
        assert_eq!(diff.accessible_viewer.current_diff_index, 1);
        assert!(ann_wrap_prev.contains("Difference 2 of 2"));

        let ann_back_0 = diff.open_accessible_diff_viewer_prev();
        assert_eq!(diff.accessible_viewer.current_diff_index, 0);
        assert!(ann_back_0.contains("Difference 1 of 2"));

        // Render overlay and verify header, keyboard hint, close button, and line content.
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        diff.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Difference 1 of 2"));
        assert!(scene.contains_text("F7 / Shift+F7 / Esc"));
        assert!(scene.contains_text("×"));
        assert!(scene.contains_text("old_a"));
        assert!(scene.contains_text("new_a"));

        // Up / Down navigation updates focused_line_index & screen-reader announcements;
        // regular typing is consumed without mutating the underlying modified text.
        let before_text = diff.modified_text.clone();
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(diff.modified_text, before_text);

        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(diff.accessible_viewer.focused_line_index, 0);
        assert!(diff
            .take_pending_accessible_announcement()
            .unwrap()
            .contains("unchanged"));

        // Move down to `+ new_a` (index 3: [0]=line1, [1]=-old_a, [2]=-old_b, [3]=+new_a).
        for _ in 0..3 {
            assert_eq!(
                diff.handle_event(
                    &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
                    bounds,
                ),
                EventResult::Consumed
            );
        }
        assert_eq!(diff.accessible_viewer.focused_line_index, 3);
        let added_ann = diff.take_pending_accessible_announcement().unwrap();
        assert!(added_ann.starts_with("+ new_a"), "got: {added_ann}");
        assert!(added_ann.contains("added"), "got: {added_ann}");

        // Enter jumps the modified cursor to `new_a` (0-based line 1) and closes the viewer.
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!diff.is_accessible_diff_viewer_visible());
        assert_eq!(diff.active_pane, DiffPane::Modified);
        assert_eq!(diff.modified_cursor_position(), Position::new(1, 0));

        // Cursor-relative opening: placing cursor between hunks (line 5) opens hunk 1 on next
        // and hunk 0 on prev.
        diff.set_cursor_position(DiffPane::Modified, Position::new(5, 0));
        diff.open_accessible_diff_viewer_next();
        assert_eq!(diff.accessible_viewer.current_diff_index, 1);
        assert!(diff.close_accessible_diff_viewer());
        assert!(!diff.close_accessible_diff_viewer());

        diff.set_cursor_position(DiffPane::Modified, Position::new(5, 0));
        diff.open_accessible_diff_viewer_prev();
        assert_eq!(diff.accessible_viewer.current_diff_index, 0);

        // Escape closes the viewer, queues the close announcement, and is consumed.
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!diff.is_accessible_diff_viewer_visible());
        assert_eq!(
            diff.take_pending_accessible_announcement().as_deref(),
            Some("Accessible Diff Viewer closed")
        );

        // Mouse click on a row focuses it; mouse click on `×` closes the overlay.
        diff.open_accessible_diff_viewer_next();
        assert_eq!(diff.accessible_viewer.current_diff_index, 1);
        assert_eq!(diff.accessible_viewer.focused_line_index, 3);
        let mut scene2 = Scene::new();
        diff.render(bounds, &theme, &font, &mut scene2);
        let (target_row_pt, close_pt) = {
            let hr = diff.hit_regions.read();
            let row_rect = hr
                .accessible
                .line_rects
                .iter()
                .find(|(idx, _)| *idx == 4)
                .map(|(_, r)| *r)
                .expect("line 4 rect");
            let close_rect = hr.accessible.close_btn.expect("close button rect");
            (
                Point::new(
                    row_rect.min_x() + row_rect.width() * 0.5,
                    row_rect.min_y() + row_rect.height() * 0.5,
                ),
                Point::new(
                    close_rect.min_x() + close_rect.width() * 0.5,
                    close_rect.min_y() + close_rect.height() * 0.5,
                ),
            )
        };
        assert_eq!(
            diff.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(target_row_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(diff.accessible_viewer.focused_line_index, 4);
        assert!(diff.is_accessible_diff_viewer_visible());

        assert_eq!(
            diff.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!diff.is_accessible_diff_viewer_visible());
        assert_eq!(
            diff.take_pending_accessible_announcement().as_deref(),
            Some("Accessible Diff Viewer closed")
        );
    }

    #[test]
    fn accessible_diff_viewer_handles_zero_differences_gracefully() {
        let mut diff = DiffEditorView::new("same.rs", "alpha\nbeta\n", "alpha\nbeta\n");
        assert_eq!(diff.hunk_count(), 0);

        let ann = diff.open_accessible_diff_viewer_next();
        assert_eq!(ann, "No differences");
        assert!(diff.is_accessible_diff_viewer_visible());
        assert!(diff.accessible_viewer.lines.is_empty());

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 480.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        diff.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("No differences"));

        // Navigation keys and Enter/Escape never panic when there are zero differences.
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(diff.open_accessible_diff_viewer_prev(), "No differences");
        assert_eq!(
            diff.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!diff.is_accessible_diff_viewer_visible());
    }
}
