//! Editable 3-Way Merge Conflict Editor model & view (M6.3).
//!
//! Wraps Wave 1's `/rust-anything`-gated `rustcode_editor::merge` conflict parser and
//! true 3-way conflict-marker synthesizer with:
//! - Embedded editable, syntax-highlighted Result [`EditorView`] (full typing/cursor/selection/
//!   undo/redo, automatically switching affected conflict(s) to [`ConflictResolution::Manual`])
//! - Base pane toggle (`show_base`: 3-pane vs 4-pane) & Compare with Base mode
//! - Independent Current & Incoming combination checkboxes per conflict (Current-first / Incoming-first)
//! - Live handled/remaining conflict counter (`"2 of 5 conflicts handled"`, `all_handled()`)
//! - Per-conflict Reset action (`Reset to Unresolved / Base`)
//! - Synchronized / per-pane horizontal scrolling across all panes
//! - Draggable resizable vertical & horizontal splitters

use parking_lot::Mutex;
use rustcode_editor::diff::compute_word_diff;
use rustcode_editor::merge::{
    apply_merge_resolutions, synthesize_conflict_markers as editor_synthesize_conflict_markers,
    synthesize_conflict_markers_with_labels, ConflictResolution as EditorConflictResolution,
};
use rustcode_editor::{
    parse_merge_conflicts, ConflictParseResult, ConflictRegion, EditorView, GrammarRegistry,
    Position, Range, RangeEdit,
};
use rustcode_platform::render::{
    CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton,
    Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::{ColorTheme, ThemeService};
use rustcode_protocols::git::GitBackend;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Resolution chosen for a single merge conflict region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictResolution {
    Unresolved,
    AcceptCurrent,
    AcceptIncoming,
    AcceptBoth,
    AcceptBothIncomingFirst,
    AcceptBase,
    Manual(String),
}

impl ConflictResolution {
    pub fn is_resolved(&self) -> bool {
        !matches!(self, Self::Unresolved)
    }

    pub fn is_handled(&self) -> bool {
        self.is_resolved()
    }

    pub fn includes_current(&self) -> bool {
        matches!(
            self,
            Self::AcceptCurrent | Self::AcceptBoth | Self::AcceptBothIncomingFirst
        )
    }

    pub fn includes_incoming(&self) -> bool {
        matches!(
            self,
            Self::AcceptIncoming | Self::AcceptBoth | Self::AcceptBothIncomingFirst
        )
    }

    pub fn to_editor_resolution(&self) -> EditorConflictResolution {
        match self {
            Self::Unresolved => EditorConflictResolution::Unresolved,
            Self::AcceptCurrent => EditorConflictResolution::AcceptCurrent,
            Self::AcceptIncoming => EditorConflictResolution::AcceptIncoming,
            Self::AcceptBoth => EditorConflictResolution::AcceptBoth,
            Self::AcceptBothIncomingFirst => EditorConflictResolution::AcceptBothIncomingFirst,
            Self::AcceptBase => EditorConflictResolution::AcceptBase,
            Self::Manual(s) => EditorConflictResolution::Manual(s.clone()),
        }
    }
}

#[derive(Debug)]
pub enum MergeError {
    Io(std::io::Error),
    Git(String),
    InvalidConflictId(usize),
    UnresolvedConflicts(usize),
}

impl std::fmt::Display for MergeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Git(s) => write!(f, "Git error: {s}"),
            Self::InvalidConflictId(id) => write!(f, "Invalid conflict index {id}"),
            Self::UnresolvedConflicts(n) => write!(f, "{n} unresolved conflict(s) remaining"),
        }
    }
}

impl std::error::Error for MergeError {}

impl From<std::io::Error> for MergeError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Interactive state for resolving conflicts in a single file.
#[derive(Debug, Clone)]
pub struct MergeEditorModel {
    pub file_path: PathBuf,
    pub relative_path: String,
    pub working_text: String,
    pub base_full_text: Option<String>,
    pub current_full_text: Option<String>,
    pub incoming_full_text: Option<String>,
    pub current_label: String,
    pub incoming_label: String,
    pub parse_result: ConflictParseResult,
    pub resolutions: Vec<ConflictResolution>,
    pub active_conflict: Option<usize>,
    /// Optional full-document text override when the user edits non-conflict context lines
    /// directly inside the Result `EditorView`.
    pub manual_full_result_override: Option<String>,
    undo_stack: Vec<Vec<(usize, ConflictResolution)>>,
}

impl MergeEditorModel {
    /// Creates a model from conflicted document text already in memory/on disk.
    pub fn from_conflict_text(
        file_path: PathBuf,
        relative_path: impl Into<String>,
        text: &str,
    ) -> Self {
        let parse_result = parse_merge_conflicts(text);
        let resolutions = vec![ConflictResolution::Unresolved; parse_result.regions.len()];
        let active_conflict = if parse_result.regions.is_empty() {
            None
        } else {
            Some(0)
        };
        let current_label = parse_result
            .regions
            .first()
            .map(|r| r.current_label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Current (ours)".to_string());
        let incoming_label = parse_result
            .regions
            .first()
            .map(|r| r.incoming_label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Incoming (theirs)".to_string());

        Self {
            file_path,
            relative_path: relative_path.into(),
            working_text: text.to_string(),
            base_full_text: None,
            current_full_text: None,
            incoming_full_text: None,
            current_label,
            incoming_label,
            parse_result,
            resolutions,
            active_conflict,
            manual_full_result_override: None,
            undo_stack: Vec::new(),
        }
    }

    /// Opens a conflicted file using the real working tree file plus git index stages 1/2/3.
    ///
    /// When the working tree text lacks conflict markers, Wave 1's `/rust-anything`-gated
    /// `rustcode_editor::merge::synthesize_conflict_markers` diffs base/ours/theirs cleanly.
    pub fn open_with_backend(
        backend: &dyn GitBackend,
        repo_root: &Path,
        relative_path: &str,
    ) -> Result<Self, MergeError> {
        let file_path = repo_root.join(relative_path);
        let working_text = if file_path.exists() {
            std::fs::read_to_string(&file_path)?
        } else {
            String::new()
        };

        let rel_path = Path::new(relative_path);
        let base_full_text = backend.show_stage(rel_path, 1).ok().flatten();
        let current_full_text = backend.show_stage(rel_path, 2).ok().flatten();
        let incoming_full_text = backend.show_stage(rel_path, 3).ok().flatten();

        let effective_text = {
            let parsed = parse_merge_conflicts(&working_text);
            if !parsed.regions.is_empty() {
                working_text.clone()
            } else if current_full_text.is_some() || incoming_full_text.is_some() {
                synthesize_conflict_markers(
                    base_full_text.as_deref(),
                    current_full_text.as_deref().unwrap_or(&working_text),
                    incoming_full_text.as_deref().unwrap_or(""),
                )
            } else {
                working_text.clone()
            }
        };

        let mut model = Self::from_conflict_text(file_path, relative_path, &effective_text);
        model.working_text = working_text;
        model.base_full_text = base_full_text;
        model.current_full_text = current_full_text;
        model.incoming_full_text = incoming_full_text;
        Ok(model)
    }

    /// Re-synthesizes clean 3-way conflict markers (applying current resolutions) using Wave 1's
    /// `rustcode_editor::merge::synthesize_conflict_markers_with_labels` and `apply_merge_resolutions`.
    pub fn resynthesize_with_resolutions(&self) -> String {
        if let (Some(cur), Some(inc)) = (
            self.current_full_text.as_deref(),
            self.incoming_full_text.as_deref(),
        ) {
            let syn = synthesize_conflict_markers_with_labels(
                self.base_full_text.as_deref(),
                cur,
                inc,
                &self.current_label,
                "base",
                &self.incoming_label,
            );
            let editor_res: Vec<EditorConflictResolution> = self
                .resolutions
                .iter()
                .map(ConflictResolution::to_editor_resolution)
                .collect();
            return apply_merge_resolutions(
                &syn.chunks,
                &editor_res,
                &syn.line_ending,
                syn.has_trailing_newline,
                &self.current_label,
                "base",
                &self.incoming_label,
            );
        }
        self.compute_result_text()
    }

    pub fn conflict_count(&self) -> usize {
        self.parse_result.regions.len()
    }

    pub fn unresolved_count(&self) -> usize {
        self.resolutions
            .iter()
            .filter(|r| !r.is_resolved())
            .count()
    }

    pub fn is_all_resolved(&self) -> bool {
        self.unresolved_count() == 0
    }

    pub fn all_handled(&self) -> bool {
        self.is_all_resolved()
    }

    pub fn resolved_count(&self) -> usize {
        self.conflict_count().saturating_sub(self.unresolved_count())
    }

    pub fn handled_count(&self) -> usize {
        self.resolved_count()
    }

    /// Live status text such as `"2 of 5 conflicts handled"`.
    pub fn handled_summary(&self) -> String {
        format!(
            "{} of {} conflicts handled",
            self.handled_count(),
            self.conflict_count()
        )
    }

    pub fn regions(&self) -> &[ConflictRegion] {
        &self.parse_result.regions
    }

    pub fn active_region(&self) -> Option<&ConflictRegion> {
        self.active_conflict
            .and_then(|idx| self.parse_result.regions.get(idx))
    }

    pub fn set_resolution(
        &mut self,
        conflict_id: usize,
        resolution: ConflictResolution,
    ) -> Result<(), MergeError> {
        let Some(slot) = self.resolutions.get_mut(conflict_id) else {
            return Err(MergeError::InvalidConflictId(conflict_id));
        };
        if *slot != resolution {
            self.undo_stack.push(vec![(conflict_id, slot.clone())]);
            *slot = resolution;
            self.manual_full_result_override = None;
        }
        self.active_conflict = Some(conflict_id);
        Ok(())
    }

    /// Toggle the independent `Current` checkbox for `conflict_id`.
    /// Combines cleanly with `Incoming` (preserving check order: Incoming-first if Incoming was already checked).
    pub fn toggle_current_checkbox(
        &mut self,
        conflict_id: usize,
    ) -> Result<ConflictResolution, MergeError> {
        let cur = self
            .resolutions
            .get(conflict_id)
            .cloned()
            .ok_or(MergeError::InvalidConflictId(conflict_id))?;
        let next = match cur {
            ConflictResolution::Unresolved | ConflictResolution::AcceptBase | ConflictResolution::Manual(_) => {
                ConflictResolution::AcceptCurrent
            }
            ConflictResolution::AcceptCurrent => ConflictResolution::Unresolved,
            ConflictResolution::AcceptIncoming => ConflictResolution::AcceptBothIncomingFirst,
            ConflictResolution::AcceptBoth | ConflictResolution::AcceptBothIncomingFirst => {
                ConflictResolution::AcceptIncoming
            }
        };
        self.set_resolution(conflict_id, next.clone())?;
        Ok(next)
    }

    /// Toggle the independent `Incoming` checkbox for `conflict_id`.
    /// Combines cleanly with `Current` (preserving check order: Current-first if Current was already checked).
    pub fn toggle_incoming_checkbox(
        &mut self,
        conflict_id: usize,
    ) -> Result<ConflictResolution, MergeError> {
        let cur = self
            .resolutions
            .get(conflict_id)
            .cloned()
            .ok_or(MergeError::InvalidConflictId(conflict_id))?;
        let next = match cur {
            ConflictResolution::Unresolved | ConflictResolution::AcceptBase | ConflictResolution::Manual(_) => {
                ConflictResolution::AcceptIncoming
            }
            ConflictResolution::AcceptIncoming => ConflictResolution::Unresolved,
            ConflictResolution::AcceptCurrent => ConflictResolution::AcceptBoth,
            ConflictResolution::AcceptBoth | ConflictResolution::AcceptBothIncomingFirst => {
                ConflictResolution::AcceptCurrent
            }
        };
        self.set_resolution(conflict_id, next.clone())?;
        Ok(next)
    }

    /// Reset a single conflict back to `ConflictResolution::Unresolved`.
    pub fn reset_conflict(&mut self, conflict_id: usize) -> Result<(), MergeError> {
        self.set_resolution(conflict_id, ConflictResolution::Unresolved)
    }

    /// Reset a single conflict to common Base lines (when diff3 base exists), or `Unresolved` otherwise.
    pub fn reset_conflict_to_base(&mut self, conflict_id: usize) -> Result<(), MergeError> {
        let has_base = self
            .parse_result
            .regions
            .get(conflict_id)
            .is_some_and(|r| r.base_lines.is_some());
        if has_base {
            self.set_resolution(conflict_id, ConflictResolution::AcceptBase)
        } else {
            self.set_resolution(conflict_id, ConflictResolution::Unresolved)
        }
    }

    pub fn accept_all_current(&mut self) -> usize {
        self.apply_all_resolution(ConflictResolution::AcceptCurrent)
    }

    pub fn accept_all_incoming(&mut self) -> usize {
        self.apply_all_resolution(ConflictResolution::AcceptIncoming)
    }

    fn apply_all_resolution(&mut self, target: ConflictResolution) -> usize {
        let mut prev_batch = Vec::new();
        for (idx, slot) in self.resolutions.iter_mut().enumerate() {
            if *slot != target {
                prev_batch.push((idx, slot.clone()));
                *slot = target.clone();
            }
        }
        let changed = prev_batch.len();
        if !prev_batch.is_empty() {
            self.undo_stack.push(prev_batch);
            self.manual_full_result_override = None;
        }
        changed
    }

    pub fn undo(&mut self) -> bool {
        let Some(batch) = self.undo_stack.pop() else {
            return false;
        };
        let mut focus = None;
        for (idx, prev) in batch {
            if let Some(slot) = self.resolutions.get_mut(idx) {
                *slot = prev;
                if focus.is_none() {
                    focus = Some(idx);
                }
            }
        }
        self.manual_full_result_override = None;
        if focus.is_some() {
            self.active_conflict = focus;
        }
        true
    }

    pub fn next_unresolved(&mut self) -> Option<usize> {
        let total = self.resolutions.len();
        if total == 0 {
            return None;
        }
        let start = self.active_conflict.map_or(0, |idx| (idx + 1) % total);
        for offset in 0..total {
            let candidate = (start + offset) % total;
            if !self.resolutions[candidate].is_resolved() {
                self.active_conflict = Some(candidate);
                return Some(candidate);
            }
        }
        None
    }

    pub fn previous_unresolved(&mut self) -> Option<usize> {
        let total = self.resolutions.len();
        if total == 0 {
            return None;
        }
        let start = self
            .active_conflict
            .map_or(total - 1, |idx| (idx + total - 1) % total);
        for offset in 0..total {
            let candidate = (start + total - offset) % total;
            if !self.resolutions[candidate].is_resolved() {
                self.active_conflict = Some(candidate);
                return Some(candidate);
            }
        }
        None
    }

    /// Computes the resulting merged text AND 0-based `[start_line, end_line)` spans for every
    /// conflict region in the Result output.
    pub fn compute_result_text_with_ranges(&self) -> (String, Vec<(usize, usize)>) {
        compute_resolved_text_and_ranges(&self.parse_result, &self.resolutions)
    }

    /// Computes the resulting merged text according to all current resolutions,
    /// preserving original line endings (CRLF vs LF), trailing newline, and any manual edits.
    pub fn compute_result_text(&self) -> String {
        if let Some(ref manual_full) = self.manual_full_result_override {
            return manual_full.clone();
        }
        compute_resolved_text_and_ranges(&self.parse_result, &self.resolutions).0
    }

    /// Writes the resolved file to disk and stages it via `backend.stage`.
    pub fn complete_merge(&self, backend: &dyn GitBackend) -> Result<(), MergeError> {
        let remaining = self.unresolved_count();
        if remaining > 0 {
            return Err(MergeError::UnresolvedConflicts(remaining));
        }
        let result = self.compute_result_text();
        if let Some(parent) = self.file_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(&self.file_path, result.as_bytes())?;
        backend
            .stage(Path::new(&self.relative_path))
            .map_err(|e| MergeError::Git(e.to_string()))?;
        Ok(())
    }
}

/// Applies a single resolution inside raw text containing conflict markers.
/// Returns `(updated_text, landing_line)` if `conflict_idx` was valid.
pub fn resolve_conflict_in_text(
    input: &str,
    conflict_idx: usize,
    resolution: &ConflictResolution,
) -> Option<(String, usize)> {
    let parsed = parse_merge_conflicts(input);
    let region = parsed.regions.get(conflict_idx)?;
    let landing_line = region.header_line;
    let mut resolutions = vec![ConflictResolution::Unresolved; parsed.regions.len()];
    resolutions[conflict_idx] = resolution.clone();
    Some((
        compute_resolved_text_and_ranges(&parsed, &resolutions).0,
        landing_line,
    ))
}

/// Applies `resolution` to every conflict inside `input`.
pub fn resolve_all_conflicts_in_text(
    input: &str,
    resolution: &ConflictResolution,
) -> Option<String> {
    let parsed = parse_merge_conflicts(input);
    if parsed.regions.is_empty() {
        return None;
    }
    let resolutions = vec![resolution.clone(); parsed.regions.len()];
    Some(compute_resolved_text_and_ranges(&parsed, &resolutions).0)
}

fn compute_resolved_text_and_ranges(
    parsed: &ConflictParseResult,
    resolutions: &[ConflictResolution],
) -> (String, Vec<(usize, usize)>) {
    let mut out_lines: Vec<String> = Vec::with_capacity(parsed.lines.len());
    let mut conflict_ranges: Vec<(usize, usize)> = Vec::with_capacity(parsed.regions.len());
    let mut cursor = 0usize;

    for (idx, region) in parsed.regions.iter().enumerate() {
        if region.header_line > cursor {
            let end = region.header_line.min(parsed.lines.len());
            out_lines.extend(parsed.lines[cursor..end].iter().cloned());
        }
        let range_start = out_lines.len();
        let res = resolutions
            .get(idx)
            .unwrap_or(&ConflictResolution::Unresolved);
        match res {
            ConflictResolution::Unresolved => {
                let end = (region.end_marker_line + 1).min(parsed.lines.len());
                if region.header_line < end {
                    out_lines.extend(parsed.lines[region.header_line..end].iter().cloned());
                }
            }
            ConflictResolution::AcceptCurrent => {
                out_lines.extend(region.current_lines.iter().cloned());
            }
            ConflictResolution::AcceptIncoming => {
                out_lines.extend(region.incoming_lines.iter().cloned());
            }
            ConflictResolution::AcceptBoth => {
                out_lines.extend(region.current_lines.iter().cloned());
                out_lines.extend(region.incoming_lines.iter().cloned());
            }
            ConflictResolution::AcceptBothIncomingFirst => {
                out_lines.extend(region.incoming_lines.iter().cloned());
                out_lines.extend(region.current_lines.iter().cloned());
            }
            ConflictResolution::AcceptBase => {
                if let Some(ref bl) = region.base_lines {
                    out_lines.extend(bl.iter().cloned());
                }
            }
            ConflictResolution::Manual(manual) => {
                if !manual.is_empty() {
                    let trimmed = manual
                        .strip_suffix("\r\n")
                        .or_else(|| manual.strip_suffix('\n'))
                        .unwrap_or(manual);
                    if !trimmed.is_empty() || manual == "\n" || manual == "\r\n" {
                        for line in trimmed.split('\n') {
                            out_lines.push(line.strip_suffix('\r').unwrap_or(line).to_string());
                        }
                    }
                }
            }
        }
        let range_end = out_lines.len();
        conflict_ranges.push((range_start, range_end));
        cursor = (region.end_marker_line + 1).min(parsed.lines.len());
    }

    if cursor < parsed.lines.len() {
        out_lines.extend(parsed.lines[cursor..].iter().cloned());
    }

    let mut result = out_lines.join(&parsed.line_ending);
    if parsed.has_trailing_newline && !out_lines.is_empty() {
        result.push_str(&parsed.line_ending);
    }
    (result, conflict_ranges)
}

/// Synthesizes marker-delimited text from base/current/incoming stage texts using Wave 1's
/// `/rust-anything`-gated `rustcode_editor::merge::synthesize_conflict_markers`.
pub fn synthesize_conflict_markers(
    base: Option<&str>,
    current: &str,
    incoming: &str,
) -> String {
    editor_synthesize_conflict_markers(base, current, incoming)
}

/// One rendered row: `(line number, text, Some((conflict index, is_active, is_first_row)))`.
type MergeDisplayRow = (usize, String, Option<(usize, bool, bool)>);

/// Action emitted by `MergeEditorView` when user clicks buttons or completes the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeEditorAction {
    CompareConflict {
        relative_path: String,
        current_label: String,
        incoming_label: String,
        current_text: String,
        incoming_text: String,
    },
    CompleteMerge {
        relative_path: String,
        file_path: PathBuf,
    },
    ResolutionChanged {
        relative_path: String,
        unresolved: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopPaneKind {
    Incoming,
    Base,
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeSplitterKind {
    VerticalLeft,
    VerticalRight,
    Horizontal,
}

#[derive(Debug, Clone)]
enum MergeClickCommand {
    PrevUnresolved,
    NextUnresolved,
    AcceptAllCurrent,
    AcceptAllIncoming,
    ToggleBasePane,
    ToggleCompareWithBase,
    CompareActive,
    Undo,
    CompleteMerge,
    ToggleCurrentCheckbox(usize),
    ToggleIncomingCheckbox(usize),
    AcceptConflict(usize, ConflictResolution),
    ResetConflict(usize),
    FocusConflict(usize),
}

#[derive(Debug, Clone)]
struct MergeHitTarget {
    rect: Rect,
    command: MergeClickCommand,
}

#[derive(Debug, Default)]
struct MergeViewLayoutCache {
    targets: Vec<MergeHitTarget>,
    top_bounds: Option<Rect>,
    bottom_bounds: Option<Rect>,
    result_editor_bounds: Option<Rect>,
    vertical_splitter_left: Option<Rect>,
    vertical_splitter_right: Option<Rect>,
    horizontal_splitter: Option<Rect>,
}

#[derive(Debug, Default)]
struct MergeResultSyncState {
    last_synced_text: String,
    last_synced_resolutions: Vec<ConflictResolution>,
    conflict_ranges: Vec<(usize, usize)>,
}

/// Interactive 3-way (or 4-pane with Base) Merge Conflict Editor view with an embedded
/// editable, syntax-highlighted Result [`EditorView`].
pub struct MergeEditorView {
    pub model: MergeEditorModel,
    /// Real editable, syntax-highlighted Result editor pane.
    pub result_editor: EditorView,
    pub top_scroll_top: f32,
    pub top_scroll_left: f32,
    pub bottom_scroll_top: f32,
    /// Synchronize horizontal scrolling across top panes and Result editor.
    pub sync_horizontal_scroll: bool,
    /// Toggle between 3-pane (`Incoming | Current` over `Result`) and 4-pane (`Incoming | Base | Current` over `Result`).
    pub show_base: bool,
    /// Highlight word/line differences relative to Base inside Incoming and Current panes.
    pub compare_with_base: bool,
    /// Resizable vertical splitter position (0.15..=0.85).
    pub vertical_split_ratio: f32,
    /// Secondary vertical splitter when `show_base == true` (between Base and Current).
    pub base_right_split_ratio: f32,
    /// Resizable horizontal splitter between top Inputs and bottom Result (0.20..=0.82).
    pub horizontal_split_ratio: f32,
    pub result_focused: bool,
    pub last_action: Option<MergeEditorAction>,
    dragging_splitter: Option<MergeSplitterKind>,
    layout_cache: Mutex<MergeViewLayoutCache>,
    sync_state: Mutex<MergeResultSyncState>,
}

impl MergeEditorView {
    pub const TOOLBAR_HEIGHT: f32 = 34.0;
    pub const PANE_HEADER_HEIGHT: f32 = 24.0;
    pub const SPLITTER_HIT_SIZE: f32 = 6.0;

    pub fn new(model: MergeEditorModel) -> Self {
        let (initial_text, conflict_ranges) = model.compute_result_text_with_ranges();
        let mut result_editor = EditorView::from_str(&initial_text);
        let registry = GrammarRegistry::new();
        let grammar = registry.get_for_path(&model.file_path);
        let theme = ThemeService::default_dark_theme();
        result_editor.set_language(grammar.language_id(), theme, &registry);
        result_editor.minimap_enabled = false;
        result_editor.is_focused = false;

        let sync = MergeResultSyncState {
            last_synced_text: initial_text,
            last_synced_resolutions: model.resolutions.clone(),
            conflict_ranges,
        };

        Self {
            model,
            result_editor,
            top_scroll_top: 0.0,
            top_scroll_left: 0.0,
            bottom_scroll_top: 0.0,
            sync_horizontal_scroll: true,
            show_base: false,
            compare_with_base: false,
            vertical_split_ratio: 0.5,
            base_right_split_ratio: 0.67,
            horizontal_split_ratio: 0.52,
            result_focused: false,
            last_action: None,
            dragging_splitter: None,
            layout_cache: Mutex::new(MergeViewLayoutCache::default()),
            sync_state: Mutex::new(sync),
        }
    }

    /// Update syntax highlighting color theme on the embedded Result `EditorView`.
    pub fn set_result_theme(&mut self, theme: &ColorTheme, registry: &GrammarRegistry) {
        let grammar = registry.get_for_path(&self.model.file_path);
        self.result_editor
            .set_language(grammar.language_id(), theme.clone(), registry);
    }

    pub fn take_last_action(&mut self) -> Option<MergeEditorAction> {
        self.last_action.take()
    }

    pub fn toggle_base_pane(&mut self) {
        self.show_base = !self.show_base;
        if self.show_base {
            self.vertical_split_ratio = self.vertical_split_ratio.clamp(0.20, 0.45);
            self.base_right_split_ratio =
                self.base_right_split_ratio.clamp(self.vertical_split_ratio + 0.18, 0.82);
        } else {
            self.vertical_split_ratio = 0.5;
        }
    }

    pub fn toggle_compare_with_base(&mut self) {
        self.compare_with_base = !self.compare_with_base;
        if self.compare_with_base {
            self.show_base = true;
        }
    }

    /// Cursor shape for resizable splitter hover feedback.
    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let cache = self.layout_cache.lock();
        if cache.horizontal_splitter.is_some_and(|r| r.contains(pos)) {
            return CursorShape::RowResize;
        }
        if cache.vertical_splitter_left.is_some_and(|r| r.contains(pos))
            || cache.vertical_splitter_right.is_some_and(|r| r.contains(pos))
        {
            return CursorShape::ColResize;
        }
        if cache.result_editor_bounds.is_some_and(|r| r.contains(pos)) {
            return CursorShape::Text;
        }
        CursorShape::Default
    }

    pub fn emit_compare_for_conflict(&mut self, conflict_id: usize) {
        let Some(region) = self.model.regions().get(conflict_id).cloned() else {
            return;
        };
        self.model.active_conflict = Some(conflict_id);
        if self.compare_with_base {
            let base_txt = region
                .base_text
                .or_else(|| self.model.base_full_text.clone())
                .unwrap_or_default();
            self.last_action = Some(MergeEditorAction::CompareConflict {
                relative_path: self.model.relative_path.clone(),
                current_label: "Base".to_string(),
                incoming_label: self.model.current_label.clone(),
                current_text: base_txt,
                incoming_text: region.current_text,
            });
        } else {
            self.last_action = Some(MergeEditorAction::CompareConflict {
                relative_path: self.model.relative_path.clone(),
                current_label: self.model.current_label.clone(),
                incoming_label: self.model.incoming_label.clone(),
                current_text: region.current_text,
                incoming_text: region.incoming_text,
            });
        }
    }

    /// Replace the embedded Result `EditorView`'s buffer from `self.model` (preserving syntax
    /// highlighting and pushing an undoable edit group).
    pub fn sync_result_editor_from_model(&mut self) {
        let (new_text, ranges) = self.model.compute_result_text_with_ranges();
        let current_text = self.result_editor.text();
        if current_text != new_text {
            let line_count = self.result_editor.buffer.read().line_count();
            let last_line_idx = line_count.saturating_sub(1);
            let last_line_len = self
                .result_editor
                .buffer
                .read()
                .get_line_content(last_line_idx)
                .map(|s| s.encode_utf16().count())
                .unwrap_or(0);
            let full_range = Range::new(
                Position::new(0, 0),
                Position::new(last_line_idx, last_line_len),
            );
            let _ = self.result_editor.apply_text_edits(&[RangeEdit {
                range: full_range,
                new_text: new_text.clone(),
            }]);
        }
        let mut sync = self.sync_state.lock();
        sync.last_synced_text = self.result_editor.text();
        sync.last_synced_resolutions = self.model.resolutions.clone();
        sync.conflict_ranges = ranges;
    }

    /// Detect if external code mutated `self.model.resolutions` directly (e.g. `window.rs` command)
    /// and pull the updated text into `self.result_editor`.
    fn sync_if_model_drifted_mut(&mut self) {
        let drifted = self.sync_state.lock().last_synced_resolutions != self.model.resolutions;
        if drifted {
            self.sync_result_editor_from_model();
        }
    }

    /// Interior-mutable sync used inside `View::render(&self)` if external code mutated `self.model`.
    fn sync_if_model_drifted_readonly(&self) {
        let mut sync = self.sync_state.lock();
        if sync.last_synced_resolutions == self.model.resolutions {
            return;
        }
        let (new_text, ranges) = self.model.compute_result_text_with_ranges();
        {
            let mut buf = self.result_editor.buffer.write();
            *buf = rustcode_editor::PieceTable::from_str(&new_text);
        }
        if let Some(sh) = self.result_editor.syntax_highlighter.lock().as_mut() {
            sh.invalidate_all();
        }
        sync.last_synced_text = new_text;
        sync.last_synced_resolutions = self.model.resolutions.clone();
        sync.conflict_ranges = ranges;
    }

    /// Reconcile direct user edits in `self.result_editor` back into `self.model`:
    /// automatically transitions affected conflict(s) to [`ConflictResolution::Manual`]!
    pub fn reconcile_result_editor_edits(&mut self) -> bool {
        let new_text = self.result_editor.text();
        let (old_text, old_ranges) = {
            let sync = self.sync_state.lock();
            if sync.last_synced_text == new_text {
                return false;
            }
            (sync.last_synced_text.clone(), sync.conflict_ranges.clone())
        };

        let old_lines = split_lines_no_eol(&old_text);
        let new_lines = split_lines_no_eol(&new_text);

        // Compute minimal changed line interval [prefix..old_suffix) -> [prefix..new_suffix)
        let mut prefix = 0usize;
        while prefix < old_lines.len()
            && prefix < new_lines.len()
            && old_lines[prefix] == new_lines[prefix]
        {
            prefix += 1;
        }
        let mut old_end = old_lines.len();
        let mut new_end = new_lines.len();
        while old_end > prefix
            && new_end > prefix
            && old_lines[old_end - 1] == new_lines[new_end - 1]
        {
            old_end -= 1;
            new_end -= 1;
        }

        let line_delta = new_lines.len() as isize - old_lines.len() as isize;
        let cursor_line = self.result_editor.primary_position().line;
        let mut updated_ranges = old_ranges.clone();
        let mut any_conflict_changed = false;

        for (cid, &(r_start, r_end)) in old_ranges.iter().enumerate() {
            let overlaps = if old_end > prefix {
                prefix < r_end && old_end > r_start
            } else {
                // Pure insertion at `prefix`
                prefix >= r_start && prefix <= r_end
            };
            let cursor_inside = cursor_line >= r_start && cursor_line <= r_end;

            if overlaps || (old_end == prefix && cursor_inside) {
                let new_r_start = r_start.min(new_lines.len());
                let new_r_end = ((r_end as isize + line_delta).max(new_r_start as isize) as usize)
                    .min(new_lines.len());
                updated_ranges[cid] = (new_r_start, new_r_end);

                let extracted = new_lines[new_r_start..new_r_end].join(&self.model.parse_result.line_ending);
                if self.model.resolutions.get(cid)
                    != Some(&ConflictResolution::Manual(extracted.clone()))
                {
                    let _ = self
                        .model
                        .set_resolution(cid, ConflictResolution::Manual(extracted));
                    any_conflict_changed = true;
                }
            } else if r_start >= old_end {
                let shifted_start = ((r_start as isize + line_delta).max(0) as usize).min(new_lines.len());
                let shifted_end = ((r_end as isize + line_delta).max(shifted_start as isize) as usize)
                    .min(new_lines.len());
                updated_ranges[cid] = (shifted_start, shifted_end);
            }
        }

        // Preserve exact text if user also edited non-conflict context lines
        let computed = compute_resolved_text_and_ranges(&self.model.parse_result, &self.model.resolutions).0;
        if computed != new_text {
            self.model.manual_full_result_override = Some(new_text.clone());
        } else {
            self.model.manual_full_result_override = None;
        }

        {
            let mut sync = self.sync_state.lock();
            sync.last_synced_text = new_text;
            sync.last_synced_resolutions = self.model.resolutions.clone();
            sync.conflict_ranges = updated_ranges;
        }

        if any_conflict_changed {
            self.last_action = Some(MergeEditorAction::ResolutionChanged {
                relative_path: self.model.relative_path.clone(),
                unresolved: self.model.unresolved_count(),
            });
        }
        true
    }

    fn execute_click(&mut self, cmd: MergeClickCommand) {
        self.sync_if_model_drifted_mut();
        match cmd {
            MergeClickCommand::PrevUnresolved => {
                self.model.previous_unresolved();
            }
            MergeClickCommand::NextUnresolved => {
                self.model.next_unresolved();
            }
            MergeClickCommand::AcceptAllCurrent => {
                self.model.accept_all_current();
                self.sync_result_editor_from_model();
                self.last_action = Some(MergeEditorAction::ResolutionChanged {
                    relative_path: self.model.relative_path.clone(),
                    unresolved: self.model.unresolved_count(),
                });
            }
            MergeClickCommand::AcceptAllIncoming => {
                self.model.accept_all_incoming();
                self.sync_result_editor_from_model();
                self.last_action = Some(MergeEditorAction::ResolutionChanged {
                    relative_path: self.model.relative_path.clone(),
                    unresolved: self.model.unresolved_count(),
                });
            }
            MergeClickCommand::ToggleBasePane => {
                self.toggle_base_pane();
            }
            MergeClickCommand::ToggleCompareWithBase => {
                self.toggle_compare_with_base();
            }
            MergeClickCommand::Undo => {
                if self.model.undo() {
                    self.sync_result_editor_from_model();
                    self.last_action = Some(MergeEditorAction::ResolutionChanged {
                        relative_path: self.model.relative_path.clone(),
                        unresolved: self.model.unresolved_count(),
                    });
                }
            }
            MergeClickCommand::CompareActive => {
                let idx = self.model.active_conflict.unwrap_or(0);
                self.emit_compare_for_conflict(idx);
            }
            MergeClickCommand::CompleteMerge => {
                self.last_action = Some(MergeEditorAction::CompleteMerge {
                    relative_path: self.model.relative_path.clone(),
                    file_path: self.model.file_path.clone(),
                });
            }
            MergeClickCommand::ToggleCurrentCheckbox(id) => {
                if self.model.toggle_current_checkbox(id).is_ok() {
                    self.sync_result_editor_from_model();
                    self.last_action = Some(MergeEditorAction::ResolutionChanged {
                        relative_path: self.model.relative_path.clone(),
                        unresolved: self.model.unresolved_count(),
                    });
                }
            }
            MergeClickCommand::ToggleIncomingCheckbox(id) => {
                if self.model.toggle_incoming_checkbox(id).is_ok() {
                    self.sync_result_editor_from_model();
                    self.last_action = Some(MergeEditorAction::ResolutionChanged {
                        relative_path: self.model.relative_path.clone(),
                        unresolved: self.model.unresolved_count(),
                    });
                }
            }
            MergeClickCommand::AcceptConflict(id, res) => {
                if self.model.set_resolution(id, res).is_ok() {
                    self.sync_result_editor_from_model();
                    self.last_action = Some(MergeEditorAction::ResolutionChanged {
                        relative_path: self.model.relative_path.clone(),
                        unresolved: self.model.unresolved_count(),
                    });
                }
            }
            MergeClickCommand::ResetConflict(id) => {
                if self.model.reset_conflict(id).is_ok() {
                    self.sync_result_editor_from_model();
                    self.last_action = Some(MergeEditorAction::ResolutionChanged {
                        relative_path: self.model.relative_path.clone(),
                        unresolved: self.model.unresolved_count(),
                    });
                }
            }
            MergeClickCommand::FocusConflict(id) => {
                if id < self.model.conflict_count() {
                    self.model.active_conflict = Some(id);
                }
            }
        }
    }
}

fn split_lines_no_eol(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let trailing = text.ends_with('\n');
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    if trailing && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn push_button_pill(
    scene: &mut Scene,
    targets: &mut Vec<MergeHitTarget>,
    x: f32,
    y: f32,
    h: f32,
    label: &str,
    bg: Rgba,
    fg: Rgba,
    font: &FontMetrics,
    command: MergeClickCommand,
) -> f32 {
    let w = (font.text_width(label) + 14.0).max(32.0);
    let rect = Rect::from_xywh(x, y, w, h);
    if rect.is_finite_positive() {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(bg)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(GlyphRun::new(
            label.to_string(),
            Point::new(x + 7.0, y + ((h - font.line_height) * 0.5).max(0.0)),
            rect,
            fg,
            font.font_size * 0.85,
        ));
        targets.push(MergeHitTarget { rect, command });
    }
    w
}

impl View for MergeEditorView {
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
        self.sync_if_model_drifted_readonly();

        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let mut cache = self.layout_cache.lock();
        cache.targets.clear();

        let toolbar_h = Self::TOOLBAR_HEIGHT.min(bounds.height());
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let status_summary = format!(
            "3-Way Merge: {}  ({})",
            self.model.relative_path,
            self.model.handled_summary()
        );
        let title_rect = Rect::from_xywh(
            bounds.min_x() + 10.0,
            bounds.min_y() + 6.0,
            (bounds.width() * 0.36).max(80.0),
            (toolbar_h - 10.0).max(12.0),
        );
        if title_rect.is_finite_positive() {
            scene.push_finite_text(GlyphRun::new(
                status_summary,
                Point::new(title_rect.min_x(), bounds.min_y() + 8.0),
                title_rect,
                theme.editor_foreground,
                font.font_size * 0.88,
            ));
        }

        let btn_h = 22.0;
        let btn_y = bounds.min_y() + (toolbar_h - btn_h) * 0.5;
        let mut bx = bounds.max_x() - 10.0;
        let complete_bg = if self.model.all_handled() {
            Rgba::new(0.16, 0.55, 0.34, 1.0)
        } else {
            Rgba::new(0.24, 0.27, 0.31, 1.0)
        };
        let base_bg = if self.show_base {
            Rgba::new(0.32, 0.42, 0.58, 1.0)
        } else {
            Rgba::new(0.25, 0.26, 0.29, 1.0)
        };
        let cmp_base_bg = if self.compare_with_base {
            Rgba::new(0.45, 0.36, 0.18, 1.0)
        } else {
            Rgba::new(0.25, 0.26, 0.29, 1.0)
        };
        let buttons = [
            ("Complete Merge", complete_bg, MergeClickCommand::CompleteMerge),
            ("Compare", Rgba::new(0.22, 0.30, 0.44, 1.0), MergeClickCommand::CompareActive),
            ("Compare Base", cmp_base_bg, MergeClickCommand::ToggleCompareWithBase),
            ("Base", base_bg, MergeClickCommand::ToggleBasePane),
            ("Undo", Rgba::new(0.25, 0.26, 0.29, 1.0), MergeClickCommand::Undo),
            ("Accept All Incoming", Rgba::new(0.18, 0.36, 0.62, 1.0), MergeClickCommand::AcceptAllIncoming),
            ("Accept All Current", Rgba::new(0.14, 0.46, 0.36, 1.0), MergeClickCommand::AcceptAllCurrent),
            ("Next >", Rgba::new(0.25, 0.26, 0.29, 1.0), MergeClickCommand::NextUnresolved),
            ("< Prev", Rgba::new(0.25, 0.26, 0.29, 1.0), MergeClickCommand::PrevUnresolved),
        ];
        for (label, bg, cmd) in buttons {
            let w = (font.text_width(label) + 14.0).max(32.0);
            if bx - w < bounds.min_x() + 180.0 {
                break;
            }
            bx -= w;
            push_button_pill(
                scene,
                &mut cache.targets,
                bx,
                btn_y,
                btn_h,
                label,
                bg,
                theme.editor_foreground,
                font,
                cmd,
            );
            bx -= 6.0;
        }

        let body_y = bounds.min_y() + toolbar_h;
        let body_h = (bounds.height() - toolbar_h).max(0.0);
        if body_h < 20.0 {
            return;
        }

        let h_ratio = if self.horizontal_split_ratio.is_finite() {
            self.horizontal_split_ratio.clamp(0.20, 0.82)
        } else {
            0.52
        };
        let top_h = (body_h * h_ratio).floor();
        let bottom_h = (body_h - top_h).max(0.0);
        let top_rect = Rect::from_xywh(bounds.min_x(), body_y, bounds.width(), top_h);
        let result_rect = Rect::from_xywh(bounds.min_x(), body_y + top_h, bounds.width(), bottom_h);

        cache.top_bounds = Some(top_rect);
        cache.bottom_bounds = Some(result_rect);
        cache.horizontal_splitter = Some(Rect::from_xywh(
            bounds.min_x(),
            body_y + top_h - Self::SPLITTER_HIT_SIZE * 0.5,
            bounds.width(),
            Self::SPLITTER_HIT_SIZE,
        ));

        let v_left = if self.vertical_split_ratio.is_finite() {
            self.vertical_split_ratio.clamp(0.15, 0.85)
        } else {
            0.5
        };

        if self.show_base {
            let v1 = v_left.clamp(0.18, 0.65);
            let v2 = if self.base_right_split_ratio.is_finite() {
                self.base_right_split_ratio.clamp(v1 + 0.15, 0.85)
            } else {
                0.67
            };
            let w1 = (bounds.width() * v1).floor();
            let w2 = (bounds.width() * (v2 - v1)).floor();
            let w3 = (bounds.width() - w1 - w2).max(0.0);

            let inc_rect = Rect::from_xywh(bounds.min_x(), body_y, w1, top_h);
            let base_rect = Rect::from_xywh(bounds.min_x() + w1, body_y, w2, top_h);
            let cur_rect = Rect::from_xywh(bounds.min_x() + w1 + w2, body_y, w3, top_h);

            cache.vertical_splitter_left = Some(Rect::from_xywh(
                bounds.min_x() + w1 - Self::SPLITTER_HIT_SIZE * 0.5,
                body_y,
                Self::SPLITTER_HIT_SIZE,
                top_h,
            ));
            cache.vertical_splitter_right = Some(Rect::from_xywh(
                bounds.min_x() + w1 + w2 - Self::SPLITTER_HIT_SIZE * 0.5,
                body_y,
                Self::SPLITTER_HIT_SIZE,
                top_h,
            ));

            render_side_pane(
                scene,
                &mut cache.targets,
                inc_rect,
                &format!("Incoming ({})", self.model.incoming_label),
                TopPaneKind::Incoming,
                &self.model,
                self.top_scroll_top,
                self.top_scroll_left,
                self.compare_with_base,
                theme,
                font,
            );
            render_side_pane(
                scene,
                &mut cache.targets,
                base_rect,
                "Base (common ancestor)",
                TopPaneKind::Base,
                &self.model,
                self.top_scroll_top,
                self.top_scroll_left,
                false,
                theme,
                font,
            );
            render_side_pane(
                scene,
                &mut cache.targets,
                cur_rect,
                &format!("Current ({})", self.model.current_label),
                TopPaneKind::Current,
                &self.model,
                self.top_scroll_top,
                self.top_scroll_left,
                self.compare_with_base,
                theme,
                font,
            );
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(bounds.min_x() + w1, body_y, 1.0, top_h))
                    .with_background(theme.panel_border),
            );
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(bounds.min_x() + w1 + w2, body_y, 1.0, top_h))
                    .with_background(theme.panel_border),
            );
        } else {
            let left_w = (bounds.width() * v_left).floor();
            let right_w = (bounds.width() - left_w).max(0.0);
            let left_rect = Rect::from_xywh(bounds.min_x(), body_y, left_w, top_h);
            let right_rect = Rect::from_xywh(bounds.min_x() + left_w, body_y, right_w, top_h);

            cache.vertical_splitter_left = Some(Rect::from_xywh(
                bounds.min_x() + left_w - Self::SPLITTER_HIT_SIZE * 0.5,
                body_y,
                Self::SPLITTER_HIT_SIZE,
                top_h,
            ));
            cache.vertical_splitter_right = None;

            render_side_pane(
                scene,
                &mut cache.targets,
                left_rect,
                &format!("Incoming ({})", self.model.incoming_label),
                TopPaneKind::Incoming,
                &self.model,
                self.top_scroll_top,
                self.top_scroll_left,
                self.compare_with_base,
                theme,
                font,
            );
            render_side_pane(
                scene,
                &mut cache.targets,
                right_rect,
                &format!("Current ({})", self.model.current_label),
                TopPaneKind::Current,
                &self.model,
                self.top_scroll_top,
                self.top_scroll_left,
                self.compare_with_base,
                theme,
                font,
            );
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(bounds.min_x() + left_w, body_y, 1.0, top_h))
                    .with_background(theme.panel_border),
            );
        }

        // Bottom: Result Header + Embedded Editable Syntax-Highlighted Result `EditorView`
        let r_header_h = Self::PANE_HEADER_HEIGHT.min(result_rect.height());
        let r_header_rect = Rect::from_xywh(
            result_rect.min_x(),
            result_rect.min_y(),
            result_rect.width(),
            r_header_h,
        );
        scene.push_finite_quad(
            Quad::new(r_header_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::symmetric(1.0, 0.0)),
        );
        scene.push_finite_text(GlyphRun::new(
            format!(
                "Result — {} ({} remaining)  [Editable]",
                self.model.handled_summary(),
                self.model.unresolved_count()
            ),
            Point::new(r_header_rect.min_x() + 8.0, r_header_rect.min_y() + 4.0),
            r_header_rect,
            theme.editor_foreground,
            font.font_size * 0.88,
        ));

        let editor_rect = Rect::from_xywh(
            result_rect.min_x(),
            result_rect.min_y() + r_header_h,
            result_rect.width(),
            (result_rect.height() - r_header_h).max(0.0),
        );
        cache.result_editor_bounds = Some(editor_rect);
        drop(cache);

        if editor_rect.is_finite_positive() {
            scene.push_clip(editor_rect);
            self.result_editor.render(editor_rect, theme, font, scene);
            scene.pop_clip();
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        self.sync_if_model_drifted_mut();

        match event {
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !mouse.position.x.is_finite() || !mouse.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                let (h_split, v_left_split, v_right_split, res_rect, matched_cmd) = {
                    let cache = self.layout_cache.lock();
                    let cmd = cache
                        .targets
                        .iter()
                        .rev()
                        .find(|t| t.rect.contains(mouse.position))
                        .map(|t| t.command.clone());
                    (
                        cache.horizontal_splitter,
                        cache.vertical_splitter_left,
                        cache.vertical_splitter_right,
                        cache.result_editor_bounds,
                        cmd,
                    )
                };

                // 1. Splitter drags take priority
                if h_split.is_some_and(|r| r.contains(mouse.position)) {
                    self.dragging_splitter = Some(MergeSplitterKind::Horizontal);
                    return EventResult::Consumed;
                }
                if v_left_split.is_some_and(|r| r.contains(mouse.position)) {
                    self.dragging_splitter = Some(MergeSplitterKind::VerticalLeft);
                    return EventResult::Consumed;
                }
                if v_right_split.is_some_and(|r| r.contains(mouse.position)) {
                    self.dragging_splitter = Some(MergeSplitterKind::VerticalRight);
                    return EventResult::Consumed;
                }

                // 2. Click inside embedded Result `EditorView` focuses and delegates to it
                if let Some(er) = res_rect {
                    if er.contains(mouse.position) {
                        self.result_focused = true;
                        self.result_editor.is_focused = true;
                        let r = self.result_editor.handle_event(event, er);
                        self.reconcile_result_editor_edits();
                        return r;
                    }
                }

                // 3. Toolbar / conflict action buttons & checkboxes
                self.result_focused = false;
                self.result_editor.is_focused = false;
                if let Some(cmd) = matched_cmd {
                    self.execute_click(cmd);
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::MouseMove(mouse) => {
                if !mouse.position.x.is_finite() || !mouse.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                if let Some(kind) = self.dragging_splitter {
                    let toolbar_h = Self::TOOLBAR_HEIGHT.min(bounds.height());
                    let body_h = (bounds.height() - toolbar_h).max(1.0);
                    match kind {
                        MergeSplitterKind::Horizontal => {
                            let ratio =
                                ((mouse.position.y - (bounds.min_y() + toolbar_h)) / body_h)
                                    .clamp(0.20, 0.82);
                            if ratio.is_finite() {
                                self.horizontal_split_ratio = ratio;
                            }
                        }
                        MergeSplitterKind::VerticalLeft => {
                            let max_r = if self.show_base {
                                (self.base_right_split_ratio - 0.15).max(0.20)
                            } else {
                                0.85
                            };
                            let ratio = ((mouse.position.x - bounds.min_x()) / bounds.width())
                                .clamp(0.15, max_r);
                            if ratio.is_finite() {
                                self.vertical_split_ratio = ratio;
                            }
                        }
                        MergeSplitterKind::VerticalRight => {
                            let min_r = (self.vertical_split_ratio + 0.15).min(0.80);
                            let ratio = ((mouse.position.x - bounds.min_x()) / bounds.width())
                                .clamp(min_r, 0.85);
                            if ratio.is_finite() {
                                self.base_right_split_ratio = ratio;
                            }
                        }
                    }
                    return EventResult::Consumed;
                }
                if self.result_focused {
                    let er = self.layout_cache.lock().result_editor_bounds;
                    if let Some(er) = er {
                        let r = self.result_editor.handle_event(event, er);
                        self.reconcile_result_editor_edits();
                        return r;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if self.dragging_splitter.is_some() {
                    self.dragging_splitter = None;
                    return EventResult::Consumed;
                }
                if self.result_focused {
                    let er = self.layout_cache.lock().result_editor_bounds;
                    if let Some(er) = er {
                        return self.result_editor.handle_event(event, er);
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_x.is_finite()
                    || !scroll.delta_y.is_finite()
                {
                    return EventResult::Ignored;
                }
                let (in_top, in_bottom, editor_rect) = {
                    let cache = self.layout_cache.lock();
                    (
                        cache.top_bounds.is_some_and(|r| r.contains(scroll.position)),
                        cache.bottom_bounds.is_some_and(|r| r.contains(scroll.position)),
                        cache.result_editor_bounds,
                    )
                };

                // Horizontal scroll via `delta_x` or `Shift + delta_y`
                let horiz_delta = if scroll.delta_x.abs() > 0.0 {
                    -scroll.delta_x
                } else if scroll.modifiers.shift {
                    -scroll.delta_y
                } else {
                    0.0
                };

                if in_top {
                    if horiz_delta.abs() > 0.0 {
                        let next_x = (self.top_scroll_left + horiz_delta).max(0.0);
                        if next_x.is_finite() {
                            self.top_scroll_left = next_x;
                            if self.sync_horizontal_scroll {
                                self.result_editor.scroll_left = next_x;
                            }
                        }
                    } else {
                        let step = -scroll.delta_y / 12.0;
                        let next_y = (self.top_scroll_top + step).max(0.0);
                        if next_y.is_finite() {
                            self.top_scroll_top = next_y;
                        }
                    }
                    return EventResult::Consumed;
                }
                if in_bottom {
                    if horiz_delta.abs() > 0.0 {
                        let next_x = (self.result_editor.scroll_left + horiz_delta).max(0.0);
                        if next_x.is_finite() {
                            self.result_editor.scroll_left = next_x;
                            if self.sync_horizontal_scroll {
                                self.top_scroll_left = next_x;
                            }
                        }
                        return EventResult::Consumed;
                    }
                    if let Some(er) = editor_rect {
                        let r = self.result_editor.handle_event(event, er);
                        self.bottom_scroll_top = self.result_editor.scroll_top;
                        return r;
                    }
                    let step = -scroll.delta_y / 12.0;
                    let next_y = (self.bottom_scroll_top + step).max(0.0);
                    if next_y.is_finite() {
                        self.bottom_scroll_top = next_y;
                    }
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                if self.result_focused {
                    let er = self
                        .layout_cache
                        .lock()
                        .result_editor_bounds
                        .unwrap_or(bounds);
                    let res = self.result_editor.handle_event(event, er);
                    if res == EventResult::Consumed {
                        self.reconcile_result_editor_edits();
                        if self.sync_horizontal_scroll {
                            self.top_scroll_left = self.result_editor.scroll_left;
                        }
                        return EventResult::Consumed;
                    }
                }
                // Keyboard shortcuts when top pane / merge view is active
                let primary = key.modifiers.ctrl || key.modifiers.meta;
                if primary && matches!(key.key, KeyCode::Char('z') | KeyCode::Char('Z')) {
                    self.execute_click(MergeClickCommand::Undo);
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::ImePreedit { .. }
            | InputEvent::ImeCommit(_)
            | InputEvent::ImeDisabled => {
                if self.result_focused {
                    let er = self
                        .layout_cache
                        .lock()
                        .result_editor_bounds
                        .unwrap_or(bounds);
                    let res = self.result_editor.handle_event(event, er);
                    self.reconcile_result_editor_edits();
                    return res;
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
}

fn utf16_to_byte_offset(s: &str, utf16_col: usize) -> usize {
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= utf16_col {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

#[allow(clippy::too_many_arguments)]
fn render_side_pane(
    scene: &mut Scene,
    targets: &mut Vec<MergeHitTarget>,
    rect: Rect,
    header_title: &str,
    pane_kind: TopPaneKind,
    model: &MergeEditorModel,
    scroll_top: f32,
    scroll_left: f32,
    compare_with_base: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() {
        return;
    }
    let header_h = MergeEditorView::PANE_HEADER_HEIGHT.min(rect.height());
    let header_rect = Rect::from_xywh(rect.min_x(), rect.min_y(), rect.width(), header_h);
    let accent = match pane_kind {
        TopPaneKind::Incoming => Rgba::new(0.18, 0.38, 0.65, 0.30),
        TopPaneKind::Base => Rgba::new(0.45, 0.38, 0.20, 0.30),
        TopPaneKind::Current => Rgba::new(0.14, 0.48, 0.36, 0.30),
    };
    scene.push_finite_quad(
        Quad::new(header_rect)
            .with_background(accent)
            .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
    );
    scene.push_finite_text(GlyphRun::new(
        header_title.to_string(),
        Point::new(rect.min_x() + 8.0, rect.min_y() + 4.0),
        header_rect,
        theme.editor_foreground,
        font.font_size * 0.88,
    ));

    let code_rect = Rect::from_xywh(
        rect.min_x(),
        rect.min_y() + header_h,
        rect.width(),
        (rect.height() - header_h).max(0.0),
    );
    if !code_rect.is_finite_positive() {
        return;
    }

    // Build visual lines mapping conflict lines directly for side-by-side sync
    let mut rows: Vec<MergeDisplayRow> = Vec::new();
    let parsed = &model.parse_result;
    let mut cursor = 0usize;
    let mut disp_line = 1usize;

    for (idx, region) in parsed.regions.iter().enumerate() {
        while cursor < region.header_line && cursor < parsed.lines.len() {
            rows.push((disp_line, parsed.lines[cursor].clone(), None));
            disp_line += 1;
            cursor += 1;
        }
        let is_active = model.active_conflict == Some(idx);
        let side_lines: &[String] = match pane_kind {
            TopPaneKind::Incoming => &region.incoming_lines,
            TopPaneKind::Current => &region.current_lines,
            TopPaneKind::Base => region.base_lines.as_deref().unwrap_or(&[]),
        };
        if side_lines.is_empty() {
            rows.push((disp_line, "<empty>".to_string(), Some((idx, is_active, true))));
            disp_line += 1;
        } else {
            for (li, l) in side_lines.iter().enumerate() {
                rows.push((disp_line, l.clone(), Some((idx, is_active, li == 0))));
                disp_line += 1;
            }
        }
        cursor = (region.end_marker_line + 1).min(parsed.lines.len());
    }
    while cursor < parsed.lines.len() {
        rows.push((disp_line, parsed.lines[cursor].clone(), None));
        disp_line += 1;
        cursor += 1;
    }

    scene.push_clip(code_rect);
    let line_h = font.line_height.max(14.0);
    let safe_top = if scroll_top.is_finite() {
        scroll_top.max(0.0)
    } else {
        0.0
    };
    let safe_left = if scroll_left.is_finite() {
        scroll_left.max(0.0)
    } else {
        0.0
    };
    let start_row = (safe_top.floor() as usize).min(rows.len());
    let max_vis = (code_rect.height() / line_h).ceil() as usize + 1;
    let end_row = (start_row + max_vis).min(rows.len());
    let gutter_w = 40.0;
    let text_clip = Rect::from_xywh(
        code_rect.min_x() + gutter_w,
        code_rect.min_y(),
        (code_rect.width() - gutter_w).max(0.0),
        code_rect.height(),
    );

    for (offset, (ln, text, conflict_meta)) in rows[start_row..end_row].iter().enumerate() {
        let row_y = code_rect.min_y() + (offset as f32) * line_h;
        if let Some((cid, is_active, is_first_row)) = *conflict_meta {
            let tint = match pane_kind {
                TopPaneKind::Incoming => {
                    Rgba::new(0.18, 0.38, 0.65, if is_active { 0.30 } else { 0.16 })
                }
                TopPaneKind::Base => {
                    Rgba::new(0.45, 0.38, 0.20, if is_active { 0.28 } else { 0.14 })
                }
                TopPaneKind::Current => {
                    Rgba::new(0.14, 0.48, 0.36, if is_active { 0.30 } else { 0.16 })
                }
            };
            let hl = Rect::from_xywh(code_rect.min_x(), row_y, code_rect.width(), line_h);
            scene.push_finite_quad(Quad::new(hl).with_background(tint));
            targets.push(MergeHitTarget {
                rect: hl,
                command: MergeClickCommand::FocusConflict(cid),
            });

            // Optional word-level Compare-with-Base highlight
            if compare_with_base && pane_kind != TopPaneKind::Base {
                if let Some(base_line) = model
                    .regions()
                    .get(cid)
                    .and_then(|r| r.base_lines.as_ref())
                    .and_then(|bl| bl.first())
                {
                    let spans = compute_word_diff(base_line, text);
                    for s in spans {
                        if s.mod_end > s.mod_start {
                            let bs = utf16_to_byte_offset(text, s.mod_start);
                            let be = utf16_to_byte_offset(text, s.mod_end);
                            if be > bs {
                                let x0 = code_rect.min_x() + gutter_w + 6.0 - safe_left
                                    + font.text_width(&text[..bs]);
                                let x1 = code_rect.min_x() + gutter_w + 6.0 - safe_left
                                    + font.text_width(&text[..be]);
                                let wr = Rect::from_xywh(x0, row_y + 1.0, (x1 - x0).max(2.0), line_h - 2.0)
                                    .clamp_to_bounds(text_clip);
                                if wr.is_finite_positive() {
                                    scene.push_finite_quad(
                                        Quad::new(wr).with_background(Rgba::new(0.85, 0.65, 0.18, 0.35)),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if is_first_row && pane_kind != TopPaneKind::Base {
                let res = model
                    .resolutions
                    .get(cid)
                    .unwrap_or(&ConflictResolution::Unresolved);
                let (checked, chk_label, chk_cmd, bg) = match pane_kind {
                    TopPaneKind::Incoming => (
                        res.includes_incoming(),
                        if res.includes_incoming() {
                            "[x] Incoming"
                        } else {
                            "[ ] Incoming"
                        },
                        MergeClickCommand::ToggleIncomingCheckbox(cid),
                        Rgba::new(0.20, 0.44, 0.72, 0.95),
                    ),
                    TopPaneKind::Current => (
                        res.includes_current(),
                        if res.includes_current() {
                            "[x] Current"
                        } else {
                            "[ ] Current"
                        },
                        MergeClickCommand::ToggleCurrentCheckbox(cid),
                        Rgba::new(0.16, 0.54, 0.40, 0.95),
                    ),
                    TopPaneKind::Base => unreachable!(),
                };
                let _ = checked;
                let bw = font.text_width(chk_label) + 14.0;
                let both_w = font.text_width("Both") + 14.0;
                let reset_w = font.text_width("Reset") + 14.0;
                let pill_x = (code_rect.max_x() - bw - both_w - reset_w - 18.0)
                    .max(code_rect.min_x() + 100.0);
                let w1 = push_button_pill(
                    scene,
                    targets,
                    pill_x,
                    row_y + 1.0,
                    (line_h - 2.0).max(12.0),
                    chk_label,
                    bg,
                    theme.editor_foreground,
                    font,
                    chk_cmd,
                );
                let both_res = if pane_kind == TopPaneKind::Incoming {
                    ConflictResolution::AcceptBothIncomingFirst
                } else {
                    ConflictResolution::AcceptBoth
                };
                let w2 = push_button_pill(
                    scene,
                    targets,
                    pill_x + w1 + 4.0,
                    row_y + 1.0,
                    (line_h - 2.0).max(12.0),
                    "Both",
                    Rgba::new(0.32, 0.34, 0.38, 0.95),
                    theme.editor_foreground,
                    font,
                    MergeClickCommand::AcceptConflict(cid, both_res),
                );
                push_button_pill(
                    scene,
                    targets,
                    pill_x + w1 + w2 + 8.0,
                    row_y + 1.0,
                    (line_h - 2.0).max(12.0),
                    "Reset",
                    Rgba::new(0.42, 0.24, 0.24, 0.95),
                    theme.editor_foreground,
                    font,
                    MergeClickCommand::ResetConflict(cid),
                );
            }
        }

        let ln_str = ln.to_string();
        scene.push_finite_text(GlyphRun::new(
            ln_str,
            Point::new(code_rect.min_x() + 6.0, row_y),
            Rect::from_xywh(code_rect.min_x() + 2.0, row_y, gutter_w - 6.0, line_h),
            theme.editor_line_number,
            font.font_size * 0.9,
        ));
        scene.push_finite_text(GlyphRun::new(
            text.clone(),
            Point::new(code_rect.min_x() + gutter_w + 6.0 - safe_left, row_y),
            Rect::from_xywh(
                code_rect.min_x() + gutter_w,
                row_y,
                (code_rect.width() - gutter_w).max(0.0),
                line_h,
            ),
            theme.editor_foreground,
            font.font_size,
        ));
    }

    scene.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, MouseMoveEvent, ScrollEvent};
    use rustcode_protocols::git::{GitCliBackend, InMemoryGitBackend};
    use std::process::Command;

    struct TempRepoGuard(PathBuf);
    impl TempRepoGuard {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "{}_{}_{}",
                prefix,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempRepoGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git_ok(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git failed to spawn")
    }

    #[test]
    fn test_merge_model_resolution_combinations_navigation_undo_and_crlf() {
        let src = "top\r\n<<<<<<< HEAD\r\nours1\r\n=======\r\ntheirs1\r\n>>>>>>> feat\r\nmid\r\n<<<<<<< HEAD\r\nours2\r\n||||||| base\r\nbase2\r\n=======\r\ntheirs2\r\n>>>>>>> feat\r\nend\r\n";
        let mut model = MergeEditorModel::from_conflict_text(
            PathBuf::from("conflict.txt"),
            "conflict.txt",
            src,
        );
        assert_eq!(model.conflict_count(), 2);
        assert_eq!(model.unresolved_count(), 2);
        assert_eq!(model.handled_summary(), "0 of 2 conflicts handled");
        assert!(!model.all_handled());
        assert_eq!(model.active_conflict, Some(0));

        // Independent combination checkboxes: check Current -> AcceptCurrent; check Incoming -> AcceptBoth
        assert_eq!(
            model.toggle_current_checkbox(0).unwrap(),
            ConflictResolution::AcceptCurrent
        );
        assert_eq!(model.handled_summary(), "1 of 2 conflicts handled");
        assert_eq!(
            model.toggle_incoming_checkbox(0).unwrap(),
            ConflictResolution::AcceptBoth
        );
        // Uncheck Incoming -> back to AcceptCurrent
        assert_eq!(
            model.toggle_incoming_checkbox(0).unwrap(),
            ConflictResolution::AcceptCurrent
        );

        // On conflict 1, check Incoming first, then Current -> AcceptBothIncomingFirst!
        assert_eq!(
            model.toggle_incoming_checkbox(1).unwrap(),
            ConflictResolution::AcceptIncoming
        );
        assert_eq!(
            model.toggle_current_checkbox(1).unwrap(),
            ConflictResolution::AcceptBothIncomingFirst
        );
        assert!(model.all_handled());
        assert_eq!(model.handled_summary(), "2 of 2 conflicts handled");
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\ntheirs2\r\nours2\r\nend\r\n"
        );

        // Per-conflict Reset to Base & Reset to Unresolved
        model.reset_conflict_to_base(1).unwrap();
        assert_eq!(model.resolutions[1], ConflictResolution::AcceptBase);
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\nbase2\r\nend\r\n"
        );
        model.reset_conflict(1).unwrap();
        assert_eq!(model.resolutions[1], ConflictResolution::Unresolved);
        assert_eq!(model.unresolved_count(), 1);

        // Undo reverts reset back to AcceptBase
        assert!(model.undo());
        assert_eq!(model.resolutions[1], ConflictResolution::AcceptBase);

        // Manual resolution & Accept all current + undo batch
        model
            .set_resolution(1, ConflictResolution::Manual("custom1\ncustom2".into()))
            .unwrap();
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\ncustom1\r\ncustom2\r\nend\r\n"
        );

        let changed = model.accept_all_current();
        assert_eq!(changed, 1);
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\nours2\r\nend\r\n"
        );
        assert!(model.undo());
        assert_eq!(
            model.resolutions[1],
            ConflictResolution::Manual("custom1\ncustom2".into())
        );

        // Unresolved fails complete_merge
        model
            .set_resolution(1, ConflictResolution::Unresolved)
            .unwrap();
        let mem = InMemoryGitBackend::new(rustcode_protocols::git::ScmRepository::empty(
            PathBuf::from("/repo"),
        ));
        assert!(matches!(
            model.complete_merge(&mem),
            Err(MergeError::UnresolvedConflicts(1))
        ));
    }

    #[test]
    fn test_merge_editor_editable_result_auto_manual_base_toggle_hscroll_and_splitters() {
        let src = "fn main() {\n<<<<<<< HEAD\n    let x = 1;\n||||||| base\n    let x = 0;\n=======\n    let x = 2;\n>>>>>>> feat\n}\n";
        let model = MergeEditorModel::from_conflict_text(PathBuf::from("main.rs"), "main.rs", src);
        let mut view = MergeEditorView::new(model);
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 640.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Result EditorView has syntax highlighting enabled for `.rs`
        assert!(view.result_editor.syntax_highlighter.lock().is_some());

        // Accept Current first -> Result editor syncs cleanly
        view.execute_click(MergeClickCommand::AcceptConflict(
            0,
            ConflictResolution::AcceptCurrent,
        ));
        assert_eq!(view.result_editor.text(), "fn main() {\n    let x = 1;\n}\n");

        // Render to populate layout cache
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("1 of 1 conflicts handled"));

        // Focus embedded Result editor and edit line 1 ("let x = 1;" -> "let x = 1; // manual")
        let er = view.layout_cache.lock().result_editor_bounds.unwrap();
        view.result_focused = true;
        view.result_editor.is_focused = true;
        view.result_editor.set_primary_position(Position::new(1, 14));
        for ch in [' ', '/', '/', ' ', 'm'] {
            let ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()));
            assert_eq!(view.handle_event(&ev, bounds), EventResult::Consumed);
        }
        assert!(view.result_editor.text().contains("let x = 1; // m"));
        // Affected conflict MUST automatically transition to ConflictResolution::Manual!
        assert!(matches!(
            view.model.resolutions[0],
            ConflictResolution::Manual(ref s) if s.contains("let x = 1; // m")
        ));
        assert_eq!(view.model.compute_result_text(), view.result_editor.text());

        // Base pane toggle + Compare with Base mode renders 4-pane layout
        view.toggle_compare_with_base();
        assert!(view.show_base);
        assert!(view.compare_with_base);
        let mut scene4 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene4);
        assert!(scene4.contains_text("Base (common ancestor)"));

        // Horizontal scroll synchronizes top panes & Result editor
        let top_pt = Point::new(200.0, 100.0);
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(top_pt, -60.0, 0.0)),
            bounds,
        );
        assert!(view.top_scroll_left > 0.0);
        assert_eq!(view.result_editor.scroll_left, view.top_scroll_left);

        // Draggable horizontal & vertical splitters resize ratios smoothly
        let h_split = view.layout_cache.lock().horizontal_splitter.unwrap();
        let h_center = Point::new(h_split.min_x() + 50.0, h_split.min_y() + h_split.height() * 0.5);
        assert_eq!(view.cursor_shape_at(h_center, bounds), CursorShape::RowResize);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(h_center, MouseButton::Left)), bounds);
        view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(h_center.x, 420.0),
            }),
            bounds,
        );
        view.handle_event(
            &InputEvent::MouseUp(MouseEvent::new(Point::new(h_center.x, 420.0), MouseButton::Left)),
            bounds,
        );
        assert!(view.horizontal_split_ratio > 0.55);

        // NaN wheel & move safety
        let _ = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(top_pt, f32::NAN, f32::INFINITY)),
            bounds,
        );
        assert!(view.top_scroll_left.is_finite());
        let _ = er;
    }

    #[test]
    fn test_merge_editor_view_renders_and_handles_clicks() {
        let src = "a\n<<<<<<< HEAD\nb\n=======\nc\n>>>>>>> feat\nd\n";
        let model = MergeEditorModel::from_conflict_text(PathBuf::from("f.rs"), "f.rs", src);
        let mut view = MergeEditorView::new(model);
        let bounds = Rect::from_xywh(0.0, 0.0, 1100.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Incoming (feat)")));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Current (HEAD)")));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Accept All Current")));

        let target_pt = {
            let cache = view.layout_cache.lock();
            let rect = cache
                .targets
                .iter()
                .find(|t| matches!(t.command, MergeClickCommand::AcceptAllCurrent))
                .unwrap()
                .rect;
            Point::new(
                rect.min_x() + rect.width() * 0.5,
                rect.min_y() + rect.height() * 0.5,
            )
        };
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(target_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(view.model.is_all_resolved());
        assert_eq!(view.model.compute_result_text(), "a\nb\nd\n");
        assert_eq!(view.result_editor.text(), "a\nb\nd\n");
    }

    #[test]
    fn test_wave1_synthesize_conflict_markers_three_way_auto_merge() {
        let base = "line1\nline2\nline3\nline4\nline5\n";
        let current = "line1_cur\nline2\nline3_cur\nline4\nline5\n";
        let incoming = "line1\nline2\nline3_inc\nline4\nline5_inc\n";
        let syn = synthesize_conflict_markers(Some(base), current, incoming);
        let parsed = parse_merge_conflicts(&syn);
        // Non-overlapping line1 (cur only) and line5 (inc only) auto-merge; only line3 conflicts!
        assert_eq!(parsed.regions.len(), 1);
        assert!(syn.contains("line1_cur"));
        assert!(syn.contains("line5_inc"));
        assert_eq!(parsed.regions[0].base_lines.as_deref(), Some(&["line3".to_string()][..]));

        // Re-synthesizing from model produces valid parseable conflict markers
        let mut model = MergeEditorModel::from_conflict_text(
            PathBuf::from("src/app.rs"),
            "src/app.rs",
            &syn,
        );
        model.base_full_text = Some(base.to_string());
        model.current_full_text = Some(current.to_string());
        model.incoming_full_text = Some(incoming.to_string());
        let resyn = model.resynthesize_with_resolutions();
        let reparsed = parse_merge_conflicts(&resyn);
        assert_eq!(reparsed.regions.len(), 1);
        assert_eq!(reparsed.regions[0].current_lines, vec!["line3_cur"]);
        assert_eq!(reparsed.regions[0].incoming_lines, vec!["line3_inc"]);
    }

    #[test]
    fn test_merge_editor_result_editor_undo_redo_and_manual_reconcile() {
        let src = "top\n<<<<<<< HEAD\ncur_val\n=======\ninc_val\n>>>>>>> feat\nbottom\n";
        let model = MergeEditorModel::from_conflict_text(
            PathBuf::from("src/lib.rs"),
            "src/lib.rs",
            src,
        );
        let mut view = MergeEditorView::new(model);
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 640.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Focus Result editor and type directly via key events
        let er = view.layout_cache.lock().result_editor_bounds.unwrap();
        let click_pt = Point::new(er.min_x() + 60.0, er.min_y() + 28.0);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left)), bounds);
        assert!(view.result_focused);

        let before_edit = view.result_editor.text();
        let key_x = KeyEvent::new(KeyCode::Char('X'), Modifiers::none()).with_text("X".to_string());
        assert_eq!(view.handle_event(&InputEvent::KeyDown(key_x), bounds), EventResult::Consumed);
        let after_edit = view.result_editor.text();
        assert_ne!(after_edit, before_edit);
        assert!(after_edit.contains('X'));
        assert!(matches!(view.model.resolutions[0], ConflictResolution::Manual(_)));

        // Ctrl+Z undo restores text before edit inside the embedded Result EditorView
        let undo_ev = KeyEvent::new(
            KeyCode::Char('z'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        );
        assert_eq!(view.handle_event(&InputEvent::KeyDown(undo_ev), bounds), EventResult::Consumed);
        assert_eq!(view.result_editor.text(), before_edit);

        // Ctrl+Y redo re-applies the typed character
        let redo_ev = KeyEvent::new(
            KeyCode::Char('y'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        );
        assert_eq!(view.handle_event(&InputEvent::KeyDown(redo_ev), bounds), EventResult::Consumed);
        assert_eq!(view.result_editor.text(), after_edit);
    }

    #[test]
    fn test_real_git_conflict_resolve_and_complete_merge_stages_cleanly() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let repo = TempRepoGuard::new("rustcode_real_merge_int");
        assert!(git_ok(&repo.0, &["init"]).status.success());
        git_ok(&repo.0, &["config", "user.name", "Test"]);
        git_ok(&repo.0, &["config", "user.email", "test@example.com"]);
        git_ok(&repo.0, &["config", "core.autocrlf", "false"]);

        let f = repo.0.join("shared.txt");
        std::fs::write(&f, "line1\noriginal\nline3\n").unwrap();
        assert!(git_ok(&repo.0, &["add", "shared.txt"]).status.success());
        assert!(git_ok(&repo.0, &["commit", "-m", "base"]).status.success());

        assert!(git_ok(&repo.0, &["checkout", "-b", "topic"]).status.success());
        std::fs::write(&f, "line1\ntopic_change\nline3\n").unwrap();
        assert!(git_ok(&repo.0, &["commit", "-am", "topic"]).status.success());

        let default_branch = if git_ok(&repo.0, &["rev-parse", "--verify", "main"])
            .status
            .success()
        {
            "main"
        } else {
            "master"
        };
        assert!(git_ok(&repo.0, &["checkout", default_branch]).status.success());
        std::fs::write(&f, "line1\nmain_change\nline3\n").unwrap();
        assert!(git_ok(&repo.0, &["commit", "-am", "main"]).status.success());

        let merge_out = git_ok(&repo.0, &["merge", "topic"]);
        assert!(!merge_out.status.success());

        let backend = GitCliBackend::new(&repo.0);
        let snap_before = backend.status().unwrap();
        assert!(snap_before.changes.iter().any(|c| c.path.as_path() == Path::new("shared.txt")
            && c.status == rustcode_protocols::git::GitStatusKind::Conflicted));

        let mut model =
            MergeEditorModel::open_with_backend(&backend, &repo.0, "shared.txt").unwrap();
        assert_eq!(model.conflict_count(), 1);
        assert!(model
            .base_full_text
            .as_deref()
            .unwrap_or("")
            .contains("original"));
        assert!(model
            .current_full_text
            .as_deref()
            .unwrap_or("")
            .contains("main_change"));
        assert!(model
            .incoming_full_text
            .as_deref()
            .unwrap_or("")
            .contains("topic_change"));

        model
            .set_resolution(0, ConflictResolution::AcceptBoth)
            .unwrap();
        model.complete_merge(&backend).unwrap();

        let disk_text = std::fs::read_to_string(&f).unwrap();
        assert_eq!(disk_text, "line1\nmain_change\ntopic_change\nline3\n");

        let porcelain =
            String::from_utf8_lossy(&git_ok(&repo.0, &["status", "--porcelain"]).stdout)
                .into_owned();
        assert!(!porcelain.contains("UU"), "expected no UU in: {porcelain}");
        let snap_after = backend.status().unwrap();
        assert!(!snap_after
            .changes
            .iter()
            .any(|c| c.status == rustcode_protocols::git::GitStatusKind::Conflicted));
    }
}
