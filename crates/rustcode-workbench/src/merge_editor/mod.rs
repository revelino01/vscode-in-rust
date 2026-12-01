//! 3-Way Merge Conflict Editor model & view.
//!
//! Wraps `rustcode_editor::merge::parse_merge_conflicts` with interactive resolution
//! state, index-stage fallback (`:1:`/`:2:`/`:3:`), undo, navigation, disk+index
//! merge completion, and a 3-pane `View` (Incoming | Current on top, Result below).

use parking_lot::Mutex;
use rustcode_editor::{
    myers_diff, parse_merge_conflicts, ConflictParseResult, ConflictRegion, EditOp,
};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, MouseButton, Point, Quad, Rect, Rgba,
    Scene, View, WorkbenchThemeStyles,
};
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
    Manual(String),
}

impl ConflictResolution {
    pub fn is_resolved(&self) -> bool {
        !matches!(self, Self::Unresolved)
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
            undo_stack: Vec::new(),
        }
    }

    /// Opens a conflicted file using the real working tree file plus git index stages 1/2/3.
    ///
    /// When the working tree text lacks conflict markers, base/ours/theirs stages are
    /// diffed to synthesize conflict regions automatically.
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

    pub fn resolved_count(&self) -> usize {
        self.conflict_count().saturating_sub(self.unresolved_count())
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
        }
        self.active_conflict = Some(conflict_id);
        Ok(())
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

    /// Computes the resulting merged text according to all current resolutions,
    /// preserving original line endings (CRLF vs LF) and trailing newline.
    pub fn compute_result_text(&self) -> String {
        compute_resolved_text(&self.parse_result, &self.resolutions)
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
    Some((compute_resolved_text(&parsed, &resolutions), landing_line))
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
    Some(compute_resolved_text(&parsed, &resolutions))
}

fn compute_resolved_text(
    parsed: &ConflictParseResult,
    resolutions: &[ConflictResolution],
) -> String {
    let mut out_lines: Vec<String> = Vec::with_capacity(parsed.lines.len());
    let mut cursor = 0usize;

    for (idx, region) in parsed.regions.iter().enumerate() {
        if region.header_line > cursor {
            let end = region.header_line.min(parsed.lines.len());
            out_lines.extend(parsed.lines[cursor..end].iter().cloned());
        }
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
            ConflictResolution::Manual(manual) => {
                if !manual.is_empty() {
                    let trimmed = manual.strip_suffix("\r\n").or_else(|| manual.strip_suffix('\n')).unwrap_or(manual);
                    if !trimmed.is_empty() || manual == "\n" || manual == "\r\n" {
                        for line in trimmed.split('\n') {
                            out_lines.push(line.strip_suffix('\r').unwrap_or(line).to_string());
                        }
                    }
                }
            }
        }
        cursor = (region.end_marker_line + 1).min(parsed.lines.len());
    }

    if cursor < parsed.lines.len() {
        out_lines.extend(parsed.lines[cursor..].iter().cloned());
    }

    let mut result = out_lines.join(&parsed.line_ending);
    if parsed.has_trailing_newline && !out_lines.is_empty() {
        result.push_str(&parsed.line_ending);
    }
    result
}

/// Synthesizes marker-delimited text from base/current/incoming stage texts when working
/// text lacks conflict markers.
pub fn synthesize_conflict_markers(
    base: Option<&str>,
    current: &str,
    incoming: &str,
) -> String {
    let cur_lines: Vec<&str> = current.lines().collect();
    let inc_lines: Vec<&str> = incoming.lines().collect();
    let ops = myers_diff(&cur_lines, &inc_lines);

    let mut out = String::new();
    let mut i = 0usize;
    let base_hint = base.map(|b| format!("||||||| base\n{}", b));
    let mut base_emitted = false;

    while i < ops.len() {
        match &ops[i] {
            EditOp::Keep(line) => {
                out.push_str(line);
                out.push('\n');
                i += 1;
            }
            EditOp::Delete(_) | EditOp::Insert(_) => {
                let mut cur_hunk = Vec::new();
                let mut inc_hunk = Vec::new();
                while i < ops.len() && !matches!(ops[i], EditOp::Keep(_)) {
                    match &ops[i] {
                        EditOp::Delete(s) => cur_hunk.push(*s),
                        EditOp::Insert(s) => inc_hunk.push(*s),
                        EditOp::Keep(_) => {}
                    }
                    i += 1;
                }
                out.push_str("<<<<<<< Current\n");
                for l in cur_hunk {
                    out.push_str(l);
                    out.push('\n');
                }
                if !base_emitted {
                    if let Some(ref b) = base_hint {
                        out.push_str(b);
                        if !b.ends_with('\n') {
                            out.push('\n');
                        }
                        base_emitted = true;
                    }
                }
                out.push_str("=======\n");
                for l in inc_hunk {
                    out.push_str(l);
                    out.push('\n');
                }
                out.push_str(">>>>>>> Incoming\n");
            }
        }
    }

    if !current.ends_with('\n') && !incoming.ends_with('\n') && out.ends_with('\n') && parsed_trailing_is_only_marker_newline(&out) == false {
        // Keep trailing newline around markers so parse_merge_conflicts handles cleanly.
    }
    out
}

fn parsed_trailing_is_only_marker_newline(_s: &str) -> bool {
    true
}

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

#[derive(Debug, Clone)]
enum MergeClickCommand {
    PrevUnresolved,
    NextUnresolved,
    AcceptAllCurrent,
    AcceptAllIncoming,
    CompareActive,
    Undo,
    CompleteMerge,
    AcceptConflict(usize, ConflictResolution),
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
}

/// Interactive 3-pane Merge Conflict Editor view implementing `View`.
pub struct MergeEditorView {
    pub model: MergeEditorModel,
    pub top_scroll_top: f32,
    pub bottom_scroll_top: f32,
    pub last_action: Option<MergeEditorAction>,
    layout_cache: Mutex<MergeViewLayoutCache>,
}

impl MergeEditorView {
    pub fn new(model: MergeEditorModel) -> Self {
        Self {
            model,
            top_scroll_top: 0.0,
            bottom_scroll_top: 0.0,
            last_action: None,
            layout_cache: Mutex::new(MergeViewLayoutCache::default()),
        }
    }

    pub fn take_last_action(&mut self) -> Option<MergeEditorAction> {
        self.last_action.take()
    }

    pub fn emit_compare_for_conflict(&mut self, conflict_id: usize) {
        let Some((current_text, incoming_text)) = self
            .model
            .regions()
            .get(conflict_id)
            .map(|r| (r.current_text.clone(), r.incoming_text.clone()))
        else {
            return;
        };
        self.model.active_conflict = Some(conflict_id);
        self.last_action = Some(MergeEditorAction::CompareConflict {
            relative_path: self.model.relative_path.clone(),
            current_label: self.model.current_label.clone(),
            incoming_label: self.model.incoming_label.clone(),
            current_text,
            incoming_text,
        });
    }

    fn execute_click(&mut self, cmd: MergeClickCommand) {
        match cmd {
            MergeClickCommand::PrevUnresolved => {
                self.model.previous_unresolved();
            }
            MergeClickCommand::NextUnresolved => {
                self.model.next_unresolved();
            }
            MergeClickCommand::AcceptAllCurrent => {
                self.model.accept_all_current();
                self.last_action = Some(MergeEditorAction::ResolutionChanged {
                    relative_path: self.model.relative_path.clone(),
                    unresolved: self.model.unresolved_count(),
                });
            }
            MergeClickCommand::AcceptAllIncoming => {
                self.model.accept_all_incoming();
                self.last_action = Some(MergeEditorAction::ResolutionChanged {
                    relative_path: self.model.relative_path.clone(),
                    unresolved: self.model.unresolved_count(),
                });
            }
            MergeClickCommand::Undo => {
                if self.model.undo() {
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
            MergeClickCommand::AcceptConflict(id, res) => {
                if self.model.set_resolution(id, res).is_ok() {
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
        if !bounds.is_finite_positive() {
            return;
        }
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let mut cache = self.layout_cache.lock();
        cache.targets.clear();

        let toolbar_h = 34.0_f32.min(bounds.height());
        let toolbar_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let status_summary = format!(
            "3-Way Merge: {}  ({}/{} resolved)",
            self.model.relative_path,
            self.model.resolved_count(),
            self.model.conflict_count()
        );
        let title_rect = Rect::from_xywh(
            bounds.min_x() + 10.0,
            bounds.min_y() + 6.0,
            (bounds.width() * 0.42).max(80.0),
            toolbar_h - 10.0,
        );
        if title_rect.is_finite_positive() {
            scene.push_finite_text(GlyphRun::new(
                status_summary,
                Point::new(title_rect.min_x(), bounds.min_y() + 8.0),
                title_rect,
                theme.editor_foreground,
                font.font_size * 0.9,
            ));
        }

        let btn_h = 22.0;
        let btn_y = bounds.min_y() + (toolbar_h - btn_h) * 0.5;
        let mut bx = bounds.max_x() - 10.0;
        let complete_bg = if self.model.is_all_resolved() {
            Rgba::new(0.16, 0.55, 0.34, 1.0)
        } else {
            Rgba::new(0.24, 0.27, 0.31, 1.0)
        };
        let buttons = [
            ("Complete Merge", complete_bg, MergeClickCommand::CompleteMerge),
            ("Compare", Rgba::new(0.22, 0.30, 0.44, 1.0), MergeClickCommand::CompareActive),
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

        let top_h = (body_h * 0.52).floor();
        let bottom_h = (body_h - top_h).max(0.0);
        let half_w = (bounds.width() * 0.5).floor();
        let right_w = (bounds.width() - half_w).max(0.0);

        let top_rect = Rect::from_xywh(bounds.min_x(), body_y, bounds.width(), top_h);
        let left_rect = Rect::from_xywh(bounds.min_x(), body_y, half_w, top_h);
        let right_rect = Rect::from_xywh(bounds.min_x() + half_w, body_y, right_w, top_h);
        let result_rect = Rect::from_xywh(bounds.min_x(), body_y + top_h, bounds.width(), bottom_h);
        cache.top_bounds = Some(top_rect);
        cache.bottom_bounds = Some(result_rect);

        // Top-Left: Incoming (theirs) | Top-Right: Current (ours)
        render_side_pane(
            scene,
            &mut cache.targets,
            left_rect,
            &format!("Incoming ({})", self.model.incoming_label),
            true,
            &self.model,
            self.top_scroll_top,
            theme,
            font,
        );
        render_side_pane(
            scene,
            &mut cache.targets,
            right_rect,
            &format!("Current ({})", self.model.current_label),
            false,
            &self.model,
            self.top_scroll_top,
            theme,
            font,
        );
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(bounds.min_x() + half_w, body_y, 1.0, top_h))
                .with_background(theme.panel_border),
        );

        // Bottom: Result pane
        render_result_pane(
            scene,
            result_rect,
            &self.model,
            self.bottom_scroll_top,
            theme,
            font,
        );
    }

    fn handle_event(&mut self, event: &InputEvent, _bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                let matched = {
                    let cache = self.layout_cache.lock();
                    cache
                        .targets
                        .iter()
                        .rev()
                        .find(|t| t.rect.contains(mouse.position))
                        .map(|t| t.command.clone())
                };
                if let Some(cmd) = matched {
                    self.execute_click(cmd);
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                let (in_top, in_bottom) = {
                    let cache = self.layout_cache.lock();
                    (
                        cache.top_bounds.is_some_and(|r| r.contains(scroll.position)),
                        cache.bottom_bounds.is_some_and(|r| r.contains(scroll.position)),
                    )
                };
                let step = -scroll.delta_y / 12.0;
                if in_top {
                    self.top_scroll_top = (self.top_scroll_top + step).max(0.0);
                    return EventResult::Consumed;
                }
                if in_bottom {
                    self.bottom_scroll_top = (self.bottom_scroll_top + step).max(0.0);
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_side_pane(
    scene: &mut Scene,
    targets: &mut Vec<MergeHitTarget>,
    rect: Rect,
    header_title: &str,
    is_incoming: bool,
    model: &MergeEditorModel,
    scroll_top: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() {
        return;
    }
    let header_h = 24.0_f32.min(rect.height());
    let header_rect = Rect::from_xywh(rect.min_x(), rect.min_y(), rect.width(), header_h);
    let accent = if is_incoming {
        Rgba::new(0.18, 0.38, 0.65, 0.30)
    } else {
        Rgba::new(0.14, 0.48, 0.36, 0.30)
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
    let mut rows: Vec<(usize, String, Option<(usize, bool, bool)>)> = Vec::new();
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
        let side_lines = if is_incoming {
            &region.incoming_lines
        } else {
            &region.current_lines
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
    let start_row = (scroll_top.floor().max(0.0) as usize).min(rows.len());
    let max_vis = (code_rect.height() / line_h).ceil() as usize + 1;
    let end_row = (start_row + max_vis).min(rows.len());
    let gutter_w = 40.0;

    for (offset, (ln, text, conflict_meta)) in rows[start_row..end_row].iter().enumerate() {
        let row_y = code_rect.min_y() + (offset as f32) * line_h;
        if let Some((cid, is_active, is_first_row)) = *conflict_meta {
            let tint = if is_incoming {
                Rgba::new(0.18, 0.38, 0.65, if is_active { 0.30 } else { 0.16 })
            } else {
                Rgba::new(0.14, 0.48, 0.36, if is_active { 0.30 } else { 0.16 })
            };
            let hl = Rect::from_xywh(code_rect.min_x(), row_y, code_rect.width(), line_h);
            scene.push_finite_quad(Quad::new(hl).with_background(tint));
            targets.push(MergeHitTarget {
                rect: hl,
                command: MergeClickCommand::FocusConflict(cid),
            });

            if is_first_row {
                let (btn_label, btn_res) = if is_incoming {
                    ("Accept Incoming", ConflictResolution::AcceptIncoming)
                } else {
                    ("Accept Current", ConflictResolution::AcceptCurrent)
                };
                let bw = font.text_width(btn_label) + 12.0;
                let both_w = font.text_width("Both") + 12.0;
                let pill_x = (code_rect.max_x() - bw - both_w - 14.0).max(code_rect.min_x() + 120.0);
                let w1 = push_button_pill(
                    scene,
                    targets,
                    pill_x,
                    row_y + 1.0,
                    (line_h - 2.0).max(12.0),
                    btn_label,
                    if is_incoming {
                        Rgba::new(0.20, 0.44, 0.72, 0.95)
                    } else {
                        Rgba::new(0.16, 0.54, 0.40, 0.95)
                    },
                    theme.editor_foreground,
                    font,
                    MergeClickCommand::AcceptConflict(cid, btn_res),
                );
                push_button_pill(
                    scene,
                    targets,
                    pill_x + w1 + 4.0,
                    row_y + 1.0,
                    (line_h - 2.0).max(12.0),
                    "Both",
                    Rgba::new(0.32, 0.34, 0.38, 0.95),
                    theme.editor_foreground,
                    font,
                    MergeClickCommand::AcceptConflict(cid, ConflictResolution::AcceptBoth),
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
            Point::new(code_rect.min_x() + gutter_w + 6.0, row_y),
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

fn render_result_pane(
    scene: &mut Scene,
    rect: Rect,
    model: &MergeEditorModel,
    scroll_top: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() {
        return;
    }
    let header_h = 24.0_f32.min(rect.height());
    let header_rect = Rect::from_xywh(rect.min_x(), rect.min_y(), rect.width(), header_h);
    scene.push_finite_quad(
        Quad::new(header_rect)
            .with_background(theme.panel_bg)
            .with_border_edges(theme.panel_border, Edges::symmetric(1.0, 0.0)),
    );
    scene.push_finite_text(GlyphRun::new(
        format!(
            "Result ({} remaining)",
            model.unresolved_count()
        ),
        Point::new(rect.min_x() + 8.0, rect.min_y() + 4.0),
        header_rect,
        theme.editor_foreground,
        font.font_size * 0.88,
    ));

    let body_rect = Rect::from_xywh(
        rect.min_x(),
        rect.min_y() + header_h,
        rect.width(),
        (rect.height() - header_h).max(0.0),
    );
    if !body_rect.is_finite_positive() {
        return;
    }

    let result_text = model.compute_result_text();
    let lines: Vec<&str> = result_text.lines().collect();
    scene.push_clip(body_rect);

    let line_h = font.line_height.max(14.0);
    let start = (scroll_top.floor().max(0.0) as usize).min(lines.len());
    let max_vis = (body_rect.height() / line_h).ceil() as usize + 1;
    let end = (start + max_vis).min(lines.len());
    let gutter_w = 40.0;

    for (offset, text) in lines[start..end].iter().enumerate() {
        let row_y = body_rect.min_y() + (offset as f32) * line_h;
        let is_marker = text.starts_with("<<<<<<<")
            || text.starts_with("|||||||")
            || text.starts_with("=======")
            || text.starts_with(">>>>>>>");
        if is_marker {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(body_rect.min_x(), row_y, body_rect.width(), line_h))
                    .with_background(Rgba::new(0.65, 0.22, 0.22, 0.28)),
            );
        }
        scene.push_finite_text(GlyphRun::new(
            (start + offset + 1).to_string(),
            Point::new(body_rect.min_x() + 6.0, row_y),
            Rect::from_xywh(body_rect.min_x() + 2.0, row_y, gutter_w - 6.0, line_h),
            theme.editor_line_number,
            font.font_size * 0.9,
        ));
        scene.push_finite_text(GlyphRun::new(
            (*text).to_string(),
            Point::new(body_rect.min_x() + gutter_w + 6.0, row_y),
            Rect::from_xywh(
                body_rect.min_x() + gutter_w,
                row_y,
                (body_rect.width() - gutter_w).max(0.0),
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
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git failed to spawn");
        out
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
        assert_eq!(model.active_conflict, Some(0));

        // AcceptCurrent on 0, AcceptIncoming on 1
        model
            .set_resolution(0, ConflictResolution::AcceptCurrent)
            .unwrap();
        assert_eq!(model.next_unresolved(), Some(1));
        model
            .set_resolution(1, ConflictResolution::AcceptIncoming)
            .unwrap();
        assert_eq!(model.unresolved_count(), 0);
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\ntheirs2\r\nend\r\n"
        );

        // Undo reverts 1 -> unresolved
        assert!(model.undo());
        assert_eq!(model.unresolved_count(), 1);
        assert_eq!(model.active_conflict, Some(1));

        // AcceptBoth + AcceptBothIncomingFirst + Manual
        model
            .set_resolution(1, ConflictResolution::AcceptBoth)
            .unwrap();
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\nours2\r\ntheirs2\r\nend\r\n"
        );
        model
            .set_resolution(1, ConflictResolution::AcceptBothIncomingFirst)
            .unwrap();
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\ntheirs2\r\nours2\r\nend\r\n"
        );
        model
            .set_resolution(1, ConflictResolution::Manual("custom1\ncustom2".into()))
            .unwrap();
        assert_eq!(
            model.compute_result_text(),
            "top\r\nours1\r\nmid\r\ncustom1\r\ncustom2\r\nend\r\n"
        );

        // Accept all current + undo batch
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
    fn test_merge_editor_view_renders_and_handles_clicks() {
        let src = "a\n<<<<<<< HEAD\nb\n=======\nc\n>>>>>>> feat\nd\n";
        let model = MergeEditorModel::from_conflict_text(PathBuf::from("f.rs"), "f.rs", src);
        let mut view = MergeEditorView::new(model);
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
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

        // Click "Accept All Current" button in toolbar
        let target_pt = {
            let cache = view.layout_cache.lock();
            let rect = cache
                .targets
                .iter()
                .find(|t| matches!(t.command, MergeClickCommand::AcceptAllCurrent))
                .unwrap()
                .rect;
            Point::new(rect.min_x() + rect.width() * 0.5, rect.min_y() + rect.height() * 0.5)
        };
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
                    target_pt,
                    MouseButton::Left
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(view.model.is_all_resolved());
        assert_eq!(view.model.compute_result_text(), "a\nb\nd\n");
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

        // Checkout previous branch (master/main)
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

        // Merge topic -> must produce conflict in shared.txt
        let merge_out = git_ok(&repo.0, &["merge", "topic"]);
        assert!(!merge_out.status.success());

        let backend = GitCliBackend::new(&repo.0);
        let snap_before = backend.status().unwrap();
        assert!(snap_before.changes.iter().any(|c| c.path.as_path() == Path::new("shared.txt")
            && c.status == rustcode_protocols::git::GitStatusKind::Conflicted));

        let mut model = MergeEditorModel::open_with_backend(&backend, &repo.0, "shared.txt").unwrap();
        assert_eq!(model.conflict_count(), 1);
        assert!(model.base_full_text.as_deref().unwrap_or("").contains("original"));
        assert!(model.current_full_text.as_deref().unwrap_or("").contains("main_change"));
        assert!(model.incoming_full_text.as_deref().unwrap_or("").contains("topic_change"));

        model
            .set_resolution(0, ConflictResolution::AcceptBoth)
            .unwrap();
        model.complete_merge(&backend).unwrap();

        let disk_text = std::fs::read_to_string(&f).unwrap();
        assert_eq!(disk_text, "line1\nmain_change\ntopic_change\nline3\n");

        // git status must have zero unmerged paths now
        let porcelain = String::from_utf8_lossy(&git_ok(&repo.0, &["status", "--porcelain"]).stdout).into_owned();
        assert!(!porcelain.contains("UU"), "expected no UU in: {porcelain}");
        let snap_after = backend.status().unwrap();
        assert!(!snap_after
            .changes
            .iter()
            .any(|c| c.status == rustcode_protocols::git::GitStatusKind::Conflicted));
    }
}
