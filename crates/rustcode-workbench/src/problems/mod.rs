//! Problems panel view rendering grouped diagnostics, Tree vs Table view modes,
//! interactive `TextInputState` filter (with `!exclude` negation), severity & active-file
//! filters, full keyboard navigation (`Up`/`Down`/`Left`/`Right`/`Enter`/`F8`), Quick Fix
//! lightbulb triggers, and Copy Message / Copy JSON actions.

use crate::text_input::{TextInputRenderStyle, TextInputState};
use parking_lot::RwLock;
use rustcode_editor::cursor::Position;
use rustcode_editor::viewmodel::{DiagnosticSeverity, EditorDiagnostic};
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, View, WorkbenchThemeStyles,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemEntry {
    pub uri: String,
    pub diagnostic: EditorDiagnostic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProblemsViewMode {
    #[default]
    Tree,
    Table,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemsAction {
    JumpToLocation {
        uri: String,
        position: Position,
    },
    ToggleFile {
        uri: String,
        collapsed: bool,
    },
    FilterChanged(String),
    TriggerQuickFix {
        uri: String,
        diagnostic: EditorDiagnostic,
    },
    CopyMessage(String),
    CopyJson(String),
    ViewModeChanged(ProblemsViewMode),
    SeverityFilterChanged,
    ActiveFileOnlyChanged(bool),
}

pub type ProblemRowBound = (String, Option<usize>, Rect);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProblemsToolbarTarget {
    FilterInput,
    ToggleErrors,
    ToggleWarnings,
    ToggleInfos,
    ToggleActiveFileOnly,
    ToggleViewMode,
    CopyMessage,
    CopyJson,
}

#[derive(Debug, Default)]
struct ProblemsControlBounds {
    toolbar: Vec<(Rect, ProblemsToolbarTarget)>,
    quick_fixes: Vec<(Rect, String, usize)>,
    filter_text_rect: Option<Rect>,
    last_font: Option<FontMetrics>,
}

pub struct ProblemsPanel {
    /// Diagnostics grouped by file/URI
    pub files: BTreeMap<String, Vec<EditorDiagnostic>>,
    /// Files whose group rows are collapsed
    pub collapsed_files: HashSet<String>,
    /// Selected problem: (file, index)
    pub selected: Option<(String, usize)>,
    /// Selected file header in Tree mode when navigating file headers with keyboard
    pub selected_file_header: Option<String>,
    /// Filter query text (supports positive terms and `!exclude` negation tokens)
    pub filter: String,
    /// Interactive `TextInputState` backing the toolbar filter input box
    pub filter_input_state: TextInputState,
    pub filter_focused: bool,
    pub view_mode: ProblemsViewMode,
    pub show_errors: bool,
    pub show_warnings: bool,
    pub show_infos: bool,
    pub active_file_only: bool,
    pub active_file_uri: Option<String>,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    pub last_action: Option<ProblemsAction>,
    pub scroll_top: f32,
    /// Cached layout rows for mouse hit testing: (file, maybe_diag_index, row_rect)
    pub row_bounds: Arc<RwLock<Vec<ProblemRowBound>>>,
    control_bounds: RwLock<ProblemsControlBounds>,
    /// Workspace folders, so a file's folder is shown relative to the one that holds it.
    pub workspace_roots: Vec<PathBuf>,
}

/// The name and the dimmed folder that a Problems file row shows, as VS Code does:
/// `index.html` and `web` for `file:///…/project/web/index.html`. The folder is relative
/// to the workspace folder that holds the file, and empty for a file at its top.
pub fn problem_file_label(uri: &str, roots: &[PathBuf]) -> (String, String) {
    if !rustcode_platform::is_file_uri(uri) && uri.contains("://") {
        let name = uri.trim_end_matches('/').rsplit('/').next().unwrap_or(uri);
        return (name.to_string(), String::new());
    }
    let path = rustcode_platform::strip_windows_verbatim_prefix(
        rustcode_platform::file_uri_to_path(uri),
    );
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| uri.to_string());
    let Some(parent) = path.parent() else {
        return (name, String::new());
    };
    let folder = roots
        .iter()
        .filter_map(|root| rustcode_platform::path_strip_prefix(parent, root))
        .min_by_key(|rel| rel.components().count())
        .map(|rel| rel.display().to_string())
        .unwrap_or_else(|| Path::new(parent).display().to_string());
    (name, folder)
}

impl Default for ProblemsPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl ProblemsPanel {
    pub const TOOLBAR_HEIGHT: f32 = 24.0;
    pub const ROW_HEIGHT: f32 = 22.0;

    pub fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            collapsed_files: HashSet::new(),
            selected: None,
            selected_file_header: None,
            filter: String::new(),
            filter_input_state: TextInputState::new(),
            filter_focused: false,
            view_mode: ProblemsViewMode::Tree,
            show_errors: true,
            show_warnings: true,
            show_infos: true,
            active_file_only: false,
            active_file_uri: None,
            clipboard: None,
            last_action: None,
            scroll_top: 0.0,
            row_bounds: Arc::new(RwLock::new(Vec::new())),
            control_bounds: RwLock::new(ProblemsControlBounds::default()),
            workspace_roots: Vec::new(),
        }
    }

    pub fn set_clipboard_backend(&mut self, clipboard: Arc<dyn ClipboardBackend>) {
        self.clipboard = Some(clipboard);
    }

    pub fn set_active_file(&mut self, uri: Option<String>) {
        self.active_file_uri = uri;
    }

    pub fn toggle_view_mode(&mut self) {
        self.view_mode = match self.view_mode {
            ProblemsViewMode::Tree => ProblemsViewMode::Table,
            ProblemsViewMode::Table => ProblemsViewMode::Tree,
        };
        self.scroll_top = 0.0;
        self.last_action = Some(ProblemsAction::ViewModeChanged(self.view_mode));
    }

    pub fn toggle_active_file_only(&mut self) {
        self.active_file_only = !self.active_file_only;
        self.scroll_top = 0.0;
        self.last_action = Some(ProblemsAction::ActiveFileOnlyChanged(self.active_file_only));
    }

    pub fn set_file_diagnostics(&mut self, uri: &str, diags: Vec<EditorDiagnostic>) {
        if diags.is_empty() {
            self.files.remove(uri);
            self.collapsed_files.remove(uri);
        } else {
            self.files.insert(uri.to_string(), diags);
        }
    }

    pub fn set_lsp_diagnostics(
        &mut self,
        uri: &str,
        diags: &[rustcode_protocols::lsp::types::LspDiagnostic],
    ) {
        let editor_diags: Vec<EditorDiagnostic> =
            diags.iter().map(lsp_diagnostic_to_editor).collect();
        self.set_file_diagnostics(uri, editor_diags);
    }

    pub fn clear_file_diagnostics(&mut self, uri: &str) {
        self.files.remove(uri);
        self.collapsed_files.remove(uri);
    }

    pub fn clear_all(&mut self) {
        self.files.clear();
        self.collapsed_files.clear();
        self.selected = None;
        self.selected_file_header = None;
    }

    pub fn total_errors(&self) -> usize {
        self.files
            .values()
            .flat_map(|list| list.iter())
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count()
    }

    pub fn total_warnings(&self) -> usize {
        self.files
            .values()
            .flat_map(|list| list.iter())
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count()
    }

    pub fn total_infos(&self) -> usize {
        self.files
            .values()
            .flat_map(|list| list.iter())
            .filter(|d| d.severity == DiagnosticSeverity::Information)
            .count()
    }

    pub fn total_count(&self) -> usize {
        self.files.values().map(|list| list.len()).sum()
    }

    pub fn status_badge_text(&self) -> String {
        let errs = self.total_errors();
        let warns = self.total_warnings();
        format!("$(error) {}  $(warning) {}", errs, warns)
    }

    pub fn toggle_file_collapsed(&mut self, uri: &str) {
        if self.collapsed_files.contains(uri) {
            self.collapsed_files.remove(uri);
        } else {
            self.collapsed_files.insert(uri.to_string());
        }
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
        self.filter_input_state.reset_to_end(&self.filter);
        self.scroll_top = 0.0;
    }

    fn matches_severity(&self, sev: DiagnosticSeverity) -> bool {
        match sev {
            DiagnosticSeverity::Error => self.show_errors,
            DiagnosticSeverity::Warning => self.show_warnings,
            DiagnosticSeverity::Information | DiagnosticSeverity::Hint => self.show_infos,
        }
    }

    fn matches_filter_query(&self, uri: &str, diag: &EditorDiagnostic) -> bool {
        let trimmed = self.filter.trim();
        if trimmed.is_empty() {
            return true;
        }
        let uri_l = uri.to_lowercase();
        let msg_l = diag.message.to_lowercase();
        let src_l = diag.source.as_deref().unwrap_or("").to_lowercase();
        let code_l = diag.code.as_deref().unwrap_or("").to_lowercase();
        let sev_l = match diag.severity {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Information => "info",
            DiagnosticSeverity::Hint => "hint",
        };

        let mut include_terms = Vec::new();
        let mut exclude_terms = Vec::new();
        for raw_token in trimmed.split(|c: char| c == ',' || c.is_whitespace()) {
            let tok = raw_token.trim();
            if tok.is_empty() {
                continue;
            }
            if let Some(neg) = tok.strip_prefix('!') {
                let neg_l = neg.trim().to_lowercase();
                if !neg_l.is_empty() {
                    exclude_terms.push(neg_l);
                }
            } else {
                include_terms.push(tok.to_lowercase());
            }
        }

        let contains_term = |term: &str| {
            uri_l.contains(term)
                || msg_l.contains(term)
                || src_l.contains(term)
                || code_l.contains(term)
                || sev_l.contains(term)
        };

        if exclude_terms.iter().any(|t| contains_term(t)) {
            return false;
        }
        if include_terms.is_empty() {
            return true;
        }
        include_terms.iter().all(|t| contains_term(t))
    }

    /// Return diagnostics matching current severity, active-file, and text/`!exclude` filters,
    /// grouped by file while retaining original per-file indices.
    pub fn filtered_files(&self) -> BTreeMap<String, Vec<(usize, &EditorDiagnostic)>> {
        let mut map = BTreeMap::new();

        for (uri, list) in &self.files {
            if self.active_file_only {
                let Some(active) = self.active_file_uri.as_deref() else {
                    continue;
                };
                if uri != active {
                    continue;
                }
            }

            let matched: Vec<(usize, &EditorDiagnostic)> = list
                .iter()
                .enumerate()
                .filter(|(_, d)| {
                    self.matches_severity(d.severity) && self.matches_filter_query(uri, d)
                })
                .collect();

            if !matched.is_empty() {
                map.insert(uri.clone(), matched);
            }
        }
        map
    }

    /// Returns flattened navigable rows: `(uri, None)` for file headers (Tree mode) and
    /// `(uri, Some(orig_idx))` for diagnostics.
    pub fn navigable_rows(&self) -> Vec<(String, Option<usize>)> {
        let filtered = self.filtered_files();
        let mut rows = Vec::new();
        match self.view_mode {
            ProblemsViewMode::Tree => {
                for (uri, diags) in filtered {
                    rows.push((uri.clone(), None));
                    if !self.collapsed_files.contains(&uri) {
                        for (idx, _) in diags {
                            rows.push((uri.clone(), Some(idx)));
                        }
                    }
                }
            }
            ProblemsViewMode::Table => {
                for (uri, diags) in filtered {
                    for (idx, _) in diags {
                        rows.push((uri.clone(), Some(idx)));
                    }
                }
            }
        }
        rows
    }

    /// Returns flat list of all filtered diagnostic locations regardless of collapse state (used by `F8`).
    fn all_filtered_diagnostics(&self) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        for (uri, diags) in self.filtered_files() {
            for (idx, _) in diags {
                out.push((uri.clone(), idx));
            }
        }
        out
    }

    pub fn selected_problem_entry(&self) -> Option<ProblemEntry> {
        let (uri, idx) = self.selected.as_ref()?;
        let diag = self.files.get(uri)?.get(*idx)?.clone();
        Some(ProblemEntry {
            uri: uri.clone(),
            diagnostic: diag,
        })
    }

    /// Copy formatted message of the currently selected diagnostic (or first filtered diagnostic).
    pub fn copy_selected_message(&mut self) -> Option<String> {
        let entry = self.selected_problem_entry().or_else(|| {
            let (uri, idx) = self.all_filtered_diagnostics().into_iter().next()?;
            let diagnostic = self.files.get(&uri)?.get(idx)?.clone();
            Some(ProblemEntry { uri, diagnostic })
        })?;
        let d = &entry.diagnostic;
        let formatted = format!(
            "{} [{}:{}] {}",
            entry.uri,
            d.range.start.line + 1,
            d.range.start.column + 1,
            d.message
        );
        if let Some(cb) = &self.clipboard {
            let _ = cb.write_text(&formatted);
        }
        self.last_action = Some(ProblemsAction::CopyMessage(formatted.clone()));
        Some(formatted)
    }

    /// Copy JSON representation of the selected diagnostic (or all filtered diagnostics if none selected).
    pub fn copy_selected_json(&mut self) -> Option<String> {
        let json = if let Some(entry) = self.selected_problem_entry() {
            serde_json::to_string_pretty(&entry).ok()?
        } else {
            let all: Vec<ProblemEntry> = self
                .all_filtered_diagnostics()
                .into_iter()
                .filter_map(|(uri, idx)| {
                    self.files.get(&uri)?.get(idx).cloned().map(|diagnostic| {
                        ProblemEntry { uri, diagnostic }
                    })
                })
                .collect();
            if all.is_empty() {
                return None;
            }
            serde_json::to_string_pretty(&all).ok()?
        };
        if let Some(cb) = &self.clipboard {
            let _ = cb.write_text(&json);
        }
        self.last_action = Some(ProblemsAction::CopyJson(json.clone()));
        Some(json)
    }

    /// Trigger Quick Fix lightbulb action for a specific diagnostic.
    pub fn trigger_quick_fix(&mut self, uri: &str, diag_idx: usize) -> bool {
        let Some(diag) = self.files.get(uri).and_then(|v| v.get(diag_idx)).cloned() else {
            return false;
        };
        self.selected = Some((uri.to_string(), diag_idx));
        self.selected_file_header = None;
        self.last_action = Some(ProblemsAction::TriggerQuickFix {
            uri: uri.to_string(),
            diagnostic: diag,
        });
        true
    }

    /// Jump to next (`forward == true`, `F8`) or previous (`Shift+F8`) filtered problem.
    pub fn cycle_problem(&mut self, forward: bool, bounds: Rect) -> bool {
        let all = self.all_filtered_diagnostics();
        if all.is_empty() {
            return false;
        }
        let next_pos = match &self.selected {
            Some(cur) => match all.iter().position(|item| item == cur) {
                Some(idx) if forward => (idx + 1) % all.len(),
                Some(idx) => {
                    if idx == 0 {
                        all.len() - 1
                    } else {
                        idx - 1
                    }
                }
                None => 0,
            },
            None => {
                if forward {
                    0
                } else {
                    all.len() - 1
                }
            }
        };
        let (uri, orig_idx) = all[next_pos].clone();
        self.collapsed_files.remove(&uri);
        self.selected = Some((uri.clone(), orig_idx));
        self.selected_file_header = None;
        if let Some(diag) = self.files.get(&uri).and_then(|v| v.get(orig_idx)) {
            self.last_action = Some(ProblemsAction::JumpToLocation {
                uri: uri.clone(),
                position: diag.range.start,
            });
        }
        self.ensure_selection_visible(bounds);
        true
    }

    fn current_nav_index(&self, rows: &[(String, Option<usize>)]) -> Option<usize> {
        if let Some((ref uri, idx)) = self.selected {
            if let Some(pos) = rows.iter().position(|(u, i)| u == uri && *i == Some(idx)) {
                return Some(pos);
            }
        }
        if let Some(ref hdr) = self.selected_file_header {
            if let Some(pos) = rows.iter().position(|(u, i)| u == hdr && i.is_none()) {
                return Some(pos);
            }
        }
        None
    }

    fn apply_nav_selection(&mut self, row: &(String, Option<usize>)) {
        match row.1 {
            Some(idx) => {
                self.selected = Some((row.0.clone(), idx));
                self.selected_file_header = None;
            }
            None => {
                self.selected = None;
                self.selected_file_header = Some(row.0.clone());
            }
        }
    }

    fn ensure_selection_visible(&mut self, bounds: Rect) {
        let rows = self.navigable_rows();
        let Some(pos) = self.current_nav_index(&rows) else {
            return;
        };
        let header_extra = if self.view_mode == ProblemsViewMode::Table {
            Self::ROW_HEIGHT
        } else {
            0.0
        };
        let visible_h = (bounds.height() - Self::TOOLBAR_HEIGHT - header_extra).max(0.0);
        let total_h = rows.len() as f32 * Self::ROW_HEIGHT;
        let max_scroll = (total_h - visible_h).max(0.0);
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        let row_top = pos as f32 * Self::ROW_HEIGHT;
        let row_bottom = row_top + Self::ROW_HEIGHT;
        let next = if row_top < safe_scroll {
            row_top
        } else if row_bottom > safe_scroll + visible_h {
            row_bottom - visible_h
        } else {
            safe_scroll
        };
        self.scroll_top = next.clamp(0.0, max_scroll);
    }
}

pub fn lsp_diagnostic_to_editor(
    diag: &rustcode_protocols::lsp::types::LspDiagnostic,
) -> EditorDiagnostic {
    let sev = match diag.severity {
        Some(rustcode_protocols::lsp::types::DiagnosticSeverity::Error) => {
            DiagnosticSeverity::Error
        }
        Some(rustcode_protocols::lsp::types::DiagnosticSeverity::Warning) => {
            DiagnosticSeverity::Warning
        }
        Some(rustcode_protocols::lsp::types::DiagnosticSeverity::Information) => {
            DiagnosticSeverity::Information
        }
        Some(rustcode_protocols::lsp::types::DiagnosticSeverity::Hint) => DiagnosticSeverity::Hint,
        None => DiagnosticSeverity::Error,
    };
    let mut ed = EditorDiagnostic::new(
        rustcode_editor::cursor::Range::new(
            rustcode_editor::cursor::Position::new(
                diag.range.start.line as usize,
                diag.range.start.character as usize,
            ),
            rustcode_editor::cursor::Position::new(
                diag.range.end.line as usize,
                diag.range.end.character as usize,
            ),
        ),
        sev,
        &diag.message,
    );
    if let Some(src) = &diag.source {
        ed = ed.with_source(src);
    }
    if let Some(code) = &diag.code {
        ed = ed.with_code(code.to_string());
    }
    ed
}

#[allow(clippy::too_many_arguments)]
fn push_toolbar_pill(
    scene: &mut Scene,
    controls: &mut Vec<(Rect, ProblemsToolbarTarget)>,
    x: f32,
    y: f32,
    h: f32,
    label: &str,
    active: bool,
    fg: Rgba,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    target: ProblemsToolbarTarget,
) -> f32 {
    let size = font.font_size * 0.8;
    let w = (font.text_width_sized(label, size) + 10.0).max(26.0);
    let rect = Rect::from_xywh(x, y, w, h);
    if rect.is_finite_positive() {
        // Neutral, so the severity colours of the labels stay readable on it.
        let bg = if active {
            theme.interactive.toolbar_hover_bg
        } else {
            theme.panel_bg
        };
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(bg)
                .with_border_edges(theme.panel_border, Edges::all(1.0))
                .with_corner_radius(theme.modern.item_radius().max(3.0)),
        );
        scene.push_finite_text(
            GlyphRun::new(
                label.to_string(),
                Point::new(x + 5.0, y + 2.0),
                rect,
                if active { fg } else { theme.editor_line_number },
                size,
            )
            .with_font_metrics(font),
        );
        controls.push((rect, target));
    }
    w
}

impl View for ProblemsPanel {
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

        // 1. Panel base background
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.panel_bg));

        let toolbar_h = Self::TOOLBAR_HEIGHT;
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let mut toolbar_targets = Vec::new();
        let pill_y = bounds.min_y() + 2.0;
        let pill_h = toolbar_h - 4.0;
        let mut lx = bounds.min_x() + 8.0;

        // Clickable severity filter pills on left
        let err_label = format!("{} Errors", self.total_errors());
        lx += push_toolbar_pill(
            scene,
            &mut toolbar_targets,
            lx,
            pill_y,
            pill_h,
            &err_label,
            self.show_errors,
            theme.editor_error_foreground,
            theme,
            font,
            ProblemsToolbarTarget::ToggleErrors,
        ) + 4.0;

        let warn_label = format!("{} Warnings", self.total_warnings());
        lx += push_toolbar_pill(
            scene,
            &mut toolbar_targets,
            lx,
            pill_y,
            pill_h,
            &warn_label,
            self.show_warnings,
            theme.editor_warning_foreground,
            theme,
            font,
            ProblemsToolbarTarget::ToggleWarnings,
        ) + 4.0;

        let info_label = format!("{} Info", self.total_infos());
        lx += push_toolbar_pill(
            scene,
            &mut toolbar_targets,
            lx,
            pill_y,
            pill_h,
            &info_label,
            self.show_infos,
            theme.editor_info_foreground,
            theme,
            font,
            ProblemsToolbarTarget::ToggleInfos,
        ) + 8.0;

        // Right-side action pills (placed from right to left so filter box takes remaining center space)
        let mut rx = bounds.max_x() - 8.0;
        let mode_label = match self.view_mode {
            ProblemsViewMode::Tree => "Tree",
            ProblemsViewMode::Table => "Table",
        };
        let right_pills = [
            ("JSON", false, ProblemsToolbarTarget::CopyJson),
            ("Copy", false, ProblemsToolbarTarget::CopyMessage),
            (mode_label, true, ProblemsToolbarTarget::ToggleViewMode),
            (
                "Active File",
                self.active_file_only,
                ProblemsToolbarTarget::ToggleActiveFileOnly,
            ),
        ];
        for (label, active, target) in right_pills {
            let size = font.font_size * 0.8;
            let w = (font.text_width_sized(label, size) + 10.0).max(26.0);
            if rx - w < lx + 60.0 {
                break;
            }
            rx -= w;
            push_toolbar_pill(
                scene,
                &mut toolbar_targets,
                rx,
                pill_y,
                pill_h,
                label,
                active,
                theme.editor_foreground,
                theme,
                font,
                target,
            );
            rx -= 4.0;
        }

        // Interactive filter TextInputState box in remaining center toolbar width
        let filter_w = (rx - lx - 4.0).clamp(0.0, 260.0);
        let mut filter_text_rect = None;
        if filter_w >= 48.0 {
            let filter_rect = Rect::from_xywh(lx, pill_y, filter_w, pill_h);
            let border = if self.filter_focused {
                theme.focus_border
            } else {
                theme.widgets.input_border
            };
            scene.push_finite_quad(
                Quad::new(filter_rect)
                    .with_background(theme.widgets.input_bg)
                    .with_border_edges(border, Edges::all(1.0))
                    .with_corner_radius(2.0),
            );
            toolbar_targets.push((filter_rect, ProblemsToolbarTarget::FilterInput));
            let text_rect = Rect::from_xywh(
                filter_rect.min_x() + 5.0,
                filter_rect.min_y() + 1.0,
                (filter_rect.width() - 10.0).max(1.0),
                (filter_rect.height() - 2.0).max(1.0),
            );
            let style = TextInputRenderStyle {
                placeholder: "Filter (e.g. text, !exclude)",
                font_size: font.font_size * 0.82,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: theme.widgets.input_fg,
                caret_color: theme.editor_cursor,
                focused: self.filter_focused,
                caret_visible: true,
            };
            self.filter_input_state
                .render(&self.filter, text_rect, font, &style, scene);
            filter_text_rect = Some(text_rect);
        }

        // 2. Diagnostics list (Tree or Table mode)
        let mut row_cache = Vec::new();
        let mut quick_fix_targets = Vec::new();
        let row_h = Self::ROW_HEIGHT;
        let content_w = bounds.width();
        let content_top = bounds.min_y() + toolbar_h;
        let content_bottom = bounds.max_y();

        let filtered = self.filtered_files();

        if filtered.is_empty() {
            let empty_text = if self.files.is_empty() {
                "No problems have been detected in the workspace."
            } else {
                "No problems match the current filter."
            };
            scene.push_finite_text(
                GlyphRun::new(
                    empty_text.to_string(),
                    Point::new(bounds.min_x() + 16.0, content_top + 8.0),
                    Rect::from_xywh(
                        bounds.min_x() + 16.0,
                        content_top + 8.0,
                        400.0,
                        font.line_height,
                    ),
                    theme.editor_line_number,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
            *self.row_bounds.write() = row_cache;
            let mut ctrl = self.control_bounds.write();
            ctrl.toolbar = toolbar_targets;
            ctrl.quick_fixes = quick_fix_targets;
            ctrl.filter_text_rect = filter_text_rect;
            ctrl.last_font = Some(font.clone());
            return;
        }

        match self.view_mode {
            ProblemsViewMode::Tree => {
                let total_rows: usize = filtered
                    .iter()
                    .map(|(uri, diags)| {
                        1 + if self.collapsed_files.contains(uri) {
                            0
                        } else {
                            diags.len()
                        }
                    })
                    .sum();
                let visible_h = (bounds.height() - toolbar_h).max(0.0);
                let max_scroll = ((total_rows as f32 * row_h) - visible_h).max(0.0);
                let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top
                } else {
                    0.0
                };
                let clamped_scroll = safe_scroll.clamp(0.0, max_scroll);
                let mut cur_y = content_top + 4.0 - clamped_scroll;
                if !cur_y.is_finite() {
                    *self.row_bounds.write() = row_cache;
                    return;
                }

                for (uri, diags) in filtered {
                    if !cur_y.is_finite() || !(cur_y + row_h).is_finite() {
                        break;
                    }
                    let is_collapsed = self.collapsed_files.contains(&uri);
                    let file_row_rect = Rect::from_xywh(bounds.min_x(), cur_y, content_w, row_h);

                    if cur_y + row_h >= content_top && cur_y < content_bottom {
                        if file_row_rect.is_finite_positive() {
                            row_cache.push((uri.clone(), None, file_row_rect));
                        }
                        if self.selected_file_header.as_deref() == Some(uri.as_str()) {
                            crate::hover::push_list_selection(scene, file_row_rect, theme);
                        }

                        crate::section::push_twistie(
                            scene,
                            Rect::from_xywh(
                                file_row_rect.min_x() + 4.0,
                                file_row_rect.min_y(),
                                16.0,
                                file_row_rect.height(),
                            ),
                            !is_collapsed,
                            theme.sidebar_header_fg,
                            font,
                        );
                        let (name, folder) = problem_file_label(&uri, &self.workspace_roots);
                        let label_size = font.font_size * 0.9;
                        let badge_size = font.font_size * 0.85;
                        let badge = diags.len().to_string();
                        let badge_w =
                            font.text_width_sized(&badge, badge_size) + font.line_height * 0.6;
                        // The count sits at the right edge; name and folder stop short of it.
                        let badge_x = (file_row_rect.max_x() - badge_w - 8.0)
                            .max(bounds.min_x() + 8.0);
                        let text_x = bounds.min_x() + 24.0;
                        let text_room = (badge_x - 6.0 - text_x).max(0.0);
                        let name_label = crate::editor_area::truncate_plain_text_to_width(
                            &name,
                            text_room,
                            font,
                            label_size,
                        );
                        let name_w = font.text_width_sized(&name_label, label_size);

                        scene.push_finite_text(
                            GlyphRun::new(
                                name_label,
                                Point::new(text_x, cur_y + 3.0),
                                Rect::from_xywh(text_x, cur_y + 3.0, name_w, font.line_height),
                                theme.editor_foreground,
                                label_size,
                            )
                            .with_style(true, false, false)
                            .with_font_metrics(font),
                        );

                        let folder_x = text_x + name_w + 6.0;
                        let folder_label = crate::editor_area::truncate_plain_text_to_width(
                            &folder,
                            (badge_x - 6.0 - folder_x).max(0.0),
                            font,
                            label_size,
                        );
                        if !folder_label.is_empty() {
                            let folder_w = font.text_width_sized(&folder_label, label_size);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    folder_label,
                                    Point::new(folder_x, cur_y + 3.0),
                                    Rect::from_xywh(
                                        folder_x,
                                        cur_y + 3.0,
                                        folder_w,
                                        font.line_height,
                                    ),
                                    theme.chrome.description_fg,
                                    label_size,
                                )
                                .with_font_metrics(font),
                            );
                        }

                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(
                                badge_x,
                                cur_y + 3.0,
                                badge_w,
                                font.line_height,
                            ))
                            .with_background(theme.chrome.badge_bg)
                            .with_corner_radius(font.line_height / 2.0),
                        );
                        let count_w = font.text_width_sized(&badge, badge_size);
                        let count_x = badge_x + (badge_w - count_w) / 2.0;
                        scene.push_finite_text(
                            GlyphRun::new(
                                badge,
                                Point::new(count_x, cur_y + 3.0),
                                Rect::from_xywh(count_x, cur_y + 3.0, count_w, font.line_height),
                                theme.chrome.badge_fg,
                                badge_size,
                            )
                            .with_font_metrics(font),
                        );
                    }

                    cur_y += row_h;

                    if !is_collapsed {
                        for (orig_idx, diag) in diags {
                            if !cur_y.is_finite() || !(cur_y + row_h).is_finite() {
                                break;
                            }
                            let diag_rect =
                                Rect::from_xywh(bounds.min_x(), cur_y, content_w, row_h);

                            if cur_y + row_h >= content_top && cur_y < content_bottom {
                                if diag_rect.is_finite_positive() {
                                    row_cache.push((uri.clone(), Some(orig_idx), diag_rect));
                                }

                                let is_selected = self
                                    .selected
                                    .as_ref()
                                    .is_some_and(|(u, i)| u == &uri && *i == orig_idx);
                                if is_selected {
                                    crate::hover::push_list_selection(scene, diag_rect, theme);
                                }

                                // Quick Fix lightbulb pill at right side of row
                                let qf_rect = Rect::from_xywh(
                                    bounds.max_x() - 34.0,
                                    cur_y + 2.0,
                                    24.0,
                                    row_h - 4.0,
                                );
                                if qf_rect.is_finite_positive() {
                                    scene.push_finite_quad(
                                        Quad::new(qf_rect)
                                            .with_background(theme.activity_bar_bg)
                                            .with_corner_radius(2.0),
                                    );
                                    scene.push_finite_text(
                                        GlyphRun::new(
                                            "QF".to_string(),
                                            Point::new(qf_rect.min_x() + 4.0, qf_rect.min_y() + 1.0),
                                            qf_rect,
                                            theme.editor_warning_foreground,
                                            font.font_size * 0.75,
                                        )
                                        .with_font_metrics(font),
                                    );
                                    quick_fix_targets.push((qf_rect, uri.clone(), orig_idx));
                                }

                                let (sev_str, sev_color) = match diag.severity {
                                    DiagnosticSeverity::Error => {
                                        ("[Error] ", theme.editor_error_foreground)
                                    }
                                    DiagnosticSeverity::Warning => {
                                        ("[Warning] ", theme.editor_warning_foreground)
                                    }
                                    DiagnosticSeverity::Information => {
                                        ("[Info] ", theme.editor_info_foreground)
                                    }
                                    DiagnosticSeverity::Hint => {
                                        ("[Hint] ", theme.editor_hint_foreground)
                                    }
                                };

                                let pos_str = format!(
                                    "[{}:{}] ",
                                    diag.range.start.line + 1,
                                    diag.range.start.column + 1
                                );
                                let source_str = diag.formatted_header();

                                let sev_w = font.text_width_sized(sev_str, font.font_size * 0.85);
                                let pos_w = font.text_width_sized(&pos_str, font.font_size * 0.85);
                                let msg_w =
                                    font.text_width_sized(&diag.message, font.font_size * 0.85);
                                let src_w =
                                    font.text_width_sized(&source_str, font.font_size * 0.8);

                                let mut item_x = bounds.min_x() + 24.0;
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        sev_str.to_string(),
                                        Point::new(item_x, cur_y + 3.0),
                                        Rect::from_xywh(
                                            item_x,
                                            cur_y + 3.0,
                                            sev_w,
                                            font.line_height,
                                        ),
                                        sev_color,
                                        font.font_size * 0.85,
                                    )
                                    .with_style(true, false, false)
                                    .with_font_metrics(font),
                                );
                                item_x += sev_w;

                                scene.push_finite_text(
                                    GlyphRun::new(
                                        pos_str,
                                        Point::new(item_x, cur_y + 3.0),
                                        Rect::from_xywh(
                                            item_x,
                                            cur_y + 3.0,
                                            pos_w,
                                            font.line_height,
                                        ),
                                        theme.editor_line_number,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                                item_x += pos_w;

                                let msg_color = if is_selected {
                                    Rgba::from_hex("#ffffff").unwrap_or(theme.editor_foreground)
                                } else {
                                    theme.editor_foreground
                                };
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        diag.message.clone(),
                                        Point::new(item_x, cur_y + 3.0),
                                        Rect::from_xywh(
                                            item_x,
                                            cur_y + 3.0,
                                            msg_w,
                                            font.line_height,
                                        ),
                                        msg_color,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                                item_x += msg_w + 8.0;

                                scene.push_finite_text(
                                    GlyphRun::new(
                                        source_str,
                                        Point::new(item_x, cur_y + 3.0),
                                        Rect::from_xywh(
                                            item_x,
                                            cur_y + 3.0,
                                            src_w,
                                            font.line_height,
                                        ),
                                        theme.editor_line_number,
                                        font.font_size * 0.8,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                            cur_y += row_h;
                        }
                    }
                }

                theme.push_scrollbar(
                    scene,
                    Rect::from_xywh(bounds.min_x(), content_top, bounds.width(), visible_h),
                    total_rows as f32 * row_h,
                    clamped_scroll,
                );
            }
            ProblemsViewMode::Table => {
                // Column header row
                let hdr_rect = Rect::from_xywh(bounds.min_x(), content_top, content_w, row_h);
                scene.push_finite_quad(
                    Quad::new(hdr_rect)
                        .with_background(theme.chrome.side_section_bg)
                        .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
                );
                let col_sev = bounds.min_x() + 8.0;
                let col_code = bounds.min_x() + 76.0;
                let col_msg = bounds.min_x() + 160.0;
                let col_file = (bounds.max_x() - 230.0).max(col_msg + 120.0);
                let col_pos = (bounds.max_x() - 90.0).max(col_file + 80.0);

                for (col_x, label) in [
                    (col_sev, "Severity"),
                    (col_code, "Code"),
                    (col_msg, "Message"),
                    (col_file, "File"),
                    (col_pos, "Line:Col"),
                ] {
                    scene.push_finite_text(
                        GlyphRun::new(
                            label.to_string(),
                            Point::new(col_x, content_top + 3.0),
                            hdr_rect,
                            theme.sidebar_header_fg,
                            font.font_size * 0.8,
                        )
                        .with_style(true, false, false)
                        .with_font_metrics(font),
                    );
                }

                let rows_top = content_top + row_h;
                let flat: Vec<(String, usize, &EditorDiagnostic)> = filtered
                    .into_iter()
                    .flat_map(|(uri, list)| {
                        list.into_iter().map(move |(idx, d)| (uri.clone(), idx, d))
                    })
                    .collect();
                let visible_h = (bounds.max_y() - rows_top).max(0.0);
                let max_scroll = ((flat.len() as f32 * row_h) - visible_h).max(0.0);
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll.max(0.0))
                } else {
                    0.0
                };
                let mut cur_y = rows_top - safe_scroll;

                for (uri, orig_idx, diag) in &flat {
                    let rrect = Rect::from_xywh(bounds.min_x(), cur_y, content_w, row_h);
                    if cur_y + row_h >= rows_top && cur_y < content_bottom {
                        if rrect.is_finite_positive() {
                            row_cache.push((uri.clone(), Some(*orig_idx), rrect));
                        }
                        let is_selected = self
                            .selected
                            .as_ref()
                            .is_some_and(|(u, i)| u == uri && *i == *orig_idx);
                        if is_selected {
                            crate::hover::push_list_selection(scene, rrect, theme);
                        }
                        let (sev_str, sev_color) = match diag.severity {
                            DiagnosticSeverity::Error => ("Error", theme.editor_error_foreground),
                            DiagnosticSeverity::Warning => {
                                ("Warning", theme.editor_warning_foreground)
                            }
                            DiagnosticSeverity::Information => {
                                ("Info", theme.editor_info_foreground)
                            }
                            DiagnosticSeverity::Hint => ("Hint", theme.editor_hint_foreground),
                        };
                        let code_str = diag.code.as_deref().unwrap_or("-");
                        let pos_str = format!(
                            "{}:{}",
                            diag.range.start.line + 1,
                            diag.range.start.column + 1
                        );

                        scene.push_finite_text(
                            GlyphRun::new(
                                sev_str.to_string(),
                                Point::new(col_sev, cur_y + 3.0),
                                Rect::from_xywh(col_sev, cur_y, 64.0, row_h),
                                sev_color,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                code_str.to_string(),
                                Point::new(col_code, cur_y + 3.0),
                                Rect::from_xywh(col_code, cur_y, 80.0, row_h),
                                theme.editor_line_number,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                diag.message.clone(),
                                Point::new(col_msg, cur_y + 3.0),
                                Rect::from_xywh(
                                    col_msg,
                                    cur_y,
                                    (col_file - col_msg - 8.0).max(20.0),
                                    row_h,
                                ),
                                theme.editor_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                problem_file_label(uri, &self.workspace_roots).0,
                                Point::new(col_file, cur_y + 3.0),
                                Rect::from_xywh(
                                    col_file,
                                    cur_y,
                                    (col_pos - col_file - 6.0).max(20.0),
                                    row_h,
                                ),
                                theme.editor_line_number,
                                font.font_size * 0.8,
                            )
                            .with_font_metrics(font),
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                pos_str,
                                Point::new(col_pos, cur_y + 3.0),
                                Rect::from_xywh(col_pos, cur_y, 52.0, row_h),
                                theme.editor_line_number,
                                font.font_size * 0.8,
                            )
                            .with_font_metrics(font),
                        );

                        let qf_rect =
                            Rect::from_xywh(bounds.max_x() - 32.0, cur_y + 2.0, 24.0, row_h - 4.0);
                        if qf_rect.is_finite_positive() {
                            scene.push_finite_quad(
                                Quad::new(qf_rect)
                                    .with_background(theme.activity_bar_bg)
                                    .with_corner_radius(2.0),
                            );
                            scene.push_finite_text(
                                GlyphRun::new(
                                    "QF".to_string(),
                                    Point::new(qf_rect.min_x() + 4.0, qf_rect.min_y() + 1.0),
                                    qf_rect,
                                    theme.editor_warning_foreground,
                                    font.font_size * 0.75,
                                )
                                .with_font_metrics(font),
                            );
                            quick_fix_targets.push((qf_rect, uri.clone(), *orig_idx));
                        }
                    }
                    cur_y += row_h;
                }

                theme.push_scrollbar(
                    scene,
                    Rect::from_xywh(bounds.min_x(), rows_top, bounds.width(), visible_h),
                    flat.len() as f32 * row_h,
                    safe_scroll,
                );
            }
        }

        *self.row_bounds.write() = row_cache;
        let mut ctrl = self.control_bounds.write();
        ctrl.toolbar = toolbar_targets;
        ctrl.quick_fixes = quick_fix_targets;
        ctrl.filter_text_rect = filter_text_rect;
        ctrl.last_font = Some(font.clone());
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.max(0.0)
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll;
                    return EventResult::Ignored;
                }
                let next = (safe_scroll - scroll.delta_y).max(0.0);
                self.scroll_top = if next.is_finite() { next } else { safe_scroll };
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }

                // 1. Check toolbar controls first
                let (toolbar_hit, filter_rect, font_opt) = {
                    let ctrl = self.control_bounds.read();
                    let hit = ctrl
                        .toolbar
                        .iter()
                        .find(|(r, _)| r.contains(mouse.position))
                        .map(|(_, t)| t.clone());
                    (hit, ctrl.filter_text_rect, ctrl.last_font.clone())
                };
                if let Some(target) = toolbar_hit {
                    match target {
                        ProblemsToolbarTarget::FilterInput => {
                            self.filter_focused = true;
                            if let (Some(tr), Some(font)) = (filter_rect, font_opt) {
                                self.filter_input_state.handle_mouse_down(
                                    &self.filter,
                                    mouse,
                                    tr,
                                    &font,
                                    font.font_size * 0.82,
                                );
                            }
                        }
                        ProblemsToolbarTarget::ToggleErrors => {
                            self.filter_focused = false;
                            self.show_errors = !self.show_errors;
                            self.last_action = Some(ProblemsAction::SeverityFilterChanged);
                        }
                        ProblemsToolbarTarget::ToggleWarnings => {
                            self.filter_focused = false;
                            self.show_warnings = !self.show_warnings;
                            self.last_action = Some(ProblemsAction::SeverityFilterChanged);
                        }
                        ProblemsToolbarTarget::ToggleInfos => {
                            self.filter_focused = false;
                            self.show_infos = !self.show_infos;
                            self.last_action = Some(ProblemsAction::SeverityFilterChanged);
                        }
                        ProblemsToolbarTarget::ToggleActiveFileOnly => {
                            self.filter_focused = false;
                            self.toggle_active_file_only();
                        }
                        ProblemsToolbarTarget::ToggleViewMode => {
                            self.filter_focused = false;
                            self.toggle_view_mode();
                        }
                        ProblemsToolbarTarget::CopyMessage => {
                            self.filter_focused = false;
                            self.copy_selected_message();
                        }
                        ProblemsToolbarTarget::CopyJson => {
                            self.filter_focused = false;
                            self.copy_selected_json();
                        }
                    }
                    return EventResult::Consumed;
                }

                self.filter_focused = false;

                // 2. Check Quick Fix lightbulb buttons on diagnostic rows
                let qf_hit = self
                    .control_bounds
                    .read()
                    .quick_fixes
                    .iter()
                    .find(|(r, _, _)| r.contains(mouse.position))
                    .map(|(_, uri, idx)| (uri.clone(), *idx));
                if let Some((uri, idx)) = qf_hit {
                    self.trigger_quick_fix(&uri, idx);
                    return EventResult::Consumed;
                }

                // 3. Check file / diagnostic rows
                let rows = self.row_bounds.read().clone();
                for (uri, maybe_idx, row_rect) in rows {
                    if row_rect.is_finite_positive() && row_rect.contains(mouse.position) {
                        match maybe_idx {
                            None => {
                                self.selected_file_header = Some(uri.clone());
                                self.selected = None;
                                self.toggle_file_collapsed(&uri);
                                let is_collapsed = self.collapsed_files.contains(&uri);
                                self.last_action = Some(ProblemsAction::ToggleFile {
                                    uri,
                                    collapsed: is_collapsed,
                                });
                                return EventResult::Consumed;
                            }
                            Some(idx) => {
                                self.selected = Some((uri.clone(), idx));
                                self.selected_file_header = None;
                                if let Some(diags) = self.files.get(&uri) {
                                    if let Some(diag) = diags.get(idx) {
                                        self.last_action = Some(ProblemsAction::JumpToLocation {
                                            uri: uri.clone(),
                                            position: diag.range.start,
                                        });
                                        return EventResult::Consumed;
                                    }
                                }
                            }
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseMove(mouse) => {
                if self.filter_input_state.is_dragging() {
                    let (tr, font) = {
                        let ctrl = self.control_bounds.read();
                        (ctrl.filter_text_rect, ctrl.last_font.clone())
                    };
                    if let (Some(tr), Some(font)) = (tr, font) {
                        if self.filter_input_state.handle_mouse_move(
                            &self.filter,
                            mouse.position,
                            tr,
                            &font,
                            font.font_size * 0.82,
                        ) {
                            return EventResult::Consumed;
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if self.filter_input_state.handle_mouse_up() {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImePreedit { text, cursor } if self.filter_focused => {
                self.filter_input_state
                    .handle_ime_preedit(text.clone(), *cursor);
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) if self.filter_focused => {
                if self
                    .filter_input_state
                    .handle_ime_commit(&mut self.filter, text)
                {
                    self.scroll_top = 0.0;
                    self.last_action = Some(ProblemsAction::FilterChanged(self.filter.clone()));
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                let primary = key.modifiers.ctrl || key.modifiers.meta;

                // F8 / Shift+F8 cycles problems even while filter is focused
                if key.key == KeyCode::F8 {
                    self.cycle_problem(!key.modifiers.shift, bounds);
                    return EventResult::Consumed;
                }

                // Ctrl+F focuses the filter input box
                if primary && matches!(key.key, KeyCode::Char('f') | KeyCode::Char('F')) {
                    self.filter_focused = true;
                    self.filter_input_state.select_all(&self.filter);
                    return EventResult::Consumed;
                }

                if self.filter_focused {
                    if key.key == KeyCode::Escape {
                        if !self.filter.is_empty() {
                            self.set_filter("");
                            self.last_action = Some(ProblemsAction::FilterChanged(String::new()));
                        } else {
                            self.filter_focused = false;
                        }
                        return EventResult::Consumed;
                    }
                    if matches!(key.key, KeyCode::ArrowDown | KeyCode::Enter) {
                        self.filter_focused = false;
                        let rows = self.navigable_rows();
                        if let Some(first) = rows.first() {
                            self.apply_nav_selection(first);
                            self.ensure_selection_visible(bounds);
                        }
                        return EventResult::Consumed;
                    }
                    let outcome = self.filter_input_state.handle_key_down(
                        &mut self.filter,
                        key,
                        self.clipboard.as_deref(),
                    );
                    if outcome.changed {
                        self.scroll_top = 0.0;
                        self.last_action =
                            Some(ProblemsAction::FilterChanged(self.filter.clone()));
                    }
                    if outcome.consumed {
                        return EventResult::Consumed;
                    }
                }

                // Ctrl+. triggers Quick Fix on selected diagnostic
                if primary && matches!(key.key, KeyCode::Char('.')) {
                    if let Some((uri, idx)) = self.selected.clone() {
                        self.trigger_quick_fix(&uri, idx);
                        return EventResult::Consumed;
                    }
                }

                // Ctrl+C copies selected diagnostic message
                if primary
                    && matches!(key.key, KeyCode::Char('c') | KeyCode::Char('C'))
                    && self.copy_selected_message().is_some()
                {
                    return EventResult::Consumed;
                }

                let rows = self.navigable_rows();
                match key.key {
                    KeyCode::ArrowDown => {
                        if rows.is_empty() {
                            return EventResult::Consumed;
                        }
                        let next = match self.current_nav_index(&rows) {
                            Some(i) => (i + 1).min(rows.len() - 1),
                            None => 0,
                        };
                        self.apply_nav_selection(&rows[next]);
                        self.ensure_selection_visible(bounds);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        if rows.is_empty() {
                            return EventResult::Consumed;
                        }
                        let prev = match self.current_nav_index(&rows) {
                            Some(i) => i.saturating_sub(1),
                            None => rows.len() - 1,
                        };
                        self.apply_nav_selection(&rows[prev]);
                        self.ensure_selection_visible(bounds);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft if self.view_mode == ProblemsViewMode::Tree => {
                        if let Some(uri) = self.selected_file_header.clone() {
                            if !self.collapsed_files.contains(&uri) {
                                self.collapsed_files.insert(uri.clone());
                                self.last_action = Some(ProblemsAction::ToggleFile {
                                    uri,
                                    collapsed: true,
                                });
                            }
                        } else if let Some((uri, _)) = self.selected.clone() {
                            self.selected = None;
                            self.selected_file_header = Some(uri);
                            self.ensure_selection_visible(bounds);
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight if self.view_mode == ProblemsViewMode::Tree => {
                        if let Some(uri) = self.selected_file_header.clone() {
                            if self.collapsed_files.contains(&uri) {
                                self.collapsed_files.remove(&uri);
                                self.last_action = Some(ProblemsAction::ToggleFile {
                                    uri,
                                    collapsed: false,
                                });
                            } else {
                                let updated = self.navigable_rows();
                                if let Some(first_child) =
                                    updated.iter().find(|(u, i)| u == &uri && i.is_some())
                                {
                                    self.apply_nav_selection(first_child);
                                    self.ensure_selection_visible(bounds);
                                }
                            }
                        }
                        EventResult::Consumed
                    }
                    KeyCode::Enter => {
                        if let Some((uri, idx)) = self.selected.clone() {
                            if let Some(diag) = self.files.get(&uri).and_then(|v| v.get(idx)) {
                                self.last_action = Some(ProblemsAction::JumpToLocation {
                                    uri,
                                    position: diag.range.start,
                                });
                            }
                        } else if let Some(uri) = self.selected_file_header.clone() {
                            self.toggle_file_collapsed(&uri);
                            let collapsed = self.collapsed_files.contains(&uri);
                            self.last_action =
                                Some(ProblemsAction::ToggleFile { uri, collapsed });
                        }
                        EventResult::Consumed
                    }
                    _ => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_editor::cursor::Range;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::os_ux::InMemoryClipboardBackend;
    use rustcode_platform::render::KeyEvent;

    #[test]
    fn test_problems_panel_grouping_and_counts() {
        let mut panel = ProblemsPanel::new();

        panel.set_file_diagnostics(
            "src/main.rs",
            vec![
                EditorDiagnostic::error(
                    Range::new(Position::new(10, 4), Position::new(10, 15)),
                    "cannot find value `x`",
                )
                .with_source("rust-analyzer")
                .with_code("E0425"),
                EditorDiagnostic::warning(
                    Range::new(Position::new(20, 8), Position::new(20, 12)),
                    "unused variable: `y`",
                )
                .with_source("rustc")
                .with_code("unused_variables"),
            ],
        );

        panel.set_file_diagnostics(
            "src/lib.rs",
            vec![EditorDiagnostic::info(
                Range::new(Position::new(5, 0), Position::new(5, 10)),
                "consider adding doc comment",
            )],
        );

        assert_eq!(panel.total_errors(), 1);
        assert_eq!(panel.total_warnings(), 1);
        assert_eq!(panel.total_infos(), 1);
        assert_eq!(panel.total_count(), 3);
        assert_eq!(panel.status_badge_text(), "$(error) 1  $(warning) 1");
    }

    #[test]
    fn test_problems_panel_toggle_and_filter() {
        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/main.rs",
            vec![EditorDiagnostic::error(
                Range::new(Position::new(1, 1), Position::new(1, 5)),
                "type mismatch",
            )],
        );

        assert!(!panel.collapsed_files.contains("src/main.rs"));
        panel.toggle_file_collapsed("src/main.rs");
        assert!(panel.collapsed_files.contains("src/main.rs"));
        panel.toggle_file_collapsed("src/main.rs");
        assert!(!panel.collapsed_files.contains("src/main.rs"));

        panel.set_filter("type");
        assert_eq!(panel.filtered_files().len(), 1);

        panel.set_filter("nomatch");
        assert_eq!(panel.filtered_files().len(), 0);
    }

    #[test]
    fn test_problems_panel_negation_filter_severity_and_active_file() {
        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/main.rs",
            vec![
                EditorDiagnostic::error(
                    Range::new(Position::new(1, 0), Position::new(1, 4)),
                    "cannot find foo",
                )
                .with_source("rustc")
                .with_code("E0425"),
                EditorDiagnostic::warning(
                    Range::new(Position::new(3, 0), Position::new(3, 4)),
                    "unused bar",
                )
                .with_source("rustc")
                .with_code("dead_code"),
            ],
        );
        panel.set_file_diagnostics(
            "src/other.rs",
            vec![EditorDiagnostic::info(
                Range::new(Position::new(2, 0), Position::new(2, 5)),
                "info message",
            )],
        );

        // Negation filter `!unused` excludes warning
        panel.set_filter("src/ !unused");
        let f = panel.filtered_files();
        assert_eq!(f["src/main.rs"].len(), 1);
        assert_eq!(f["src/main.rs"][0].1.code.as_deref(), Some("E0425"));

        // Clear filter and disable errors
        panel.set_filter("");
        panel.show_errors = false;
        assert_eq!(panel.filtered_files()["src/main.rs"].len(), 1);
        assert_eq!(
            panel.filtered_files()["src/main.rs"][0].1.severity,
            DiagnosticSeverity::Warning
        );

        // Active file only
        panel.show_errors = true;
        panel.set_active_file(Some("src/other.rs".to_string()));
        panel.toggle_active_file_only();
        let active_only = panel.filtered_files();
        assert_eq!(active_only.len(), 1);
        assert!(active_only.contains_key("src/other.rs"));
    }

    #[test]
    fn test_problems_panel_interactive_filter_keyboard_nav_quick_fix_and_copy() {
        let mut panel = ProblemsPanel::new();
        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        panel.set_clipboard_backend(clipboard.clone());
        panel.set_file_diagnostics(
            "src/a.rs",
            vec![
                EditorDiagnostic::error(
                    Range::new(Position::new(2, 1), Position::new(2, 8)),
                    "missing semicolon",
                )
                .with_code("E0001"),
                EditorDiagnostic::warning(
                    Range::new(Position::new(9, 0), Position::new(9, 5)),
                    "unused import",
                ),
            ],
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);

        // Keyboard navigation: Down -> file header, Down -> diag 0, Enter -> JumpToLocation
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(panel.selected_file_header.as_deref(), Some("src/a.rs"));

        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(panel.selected, Some(("src/a.rs".to_string(), 0)));

        // Ctrl+. triggers Quick Fix
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), ctrl)),
            bounds,
        );
        assert!(matches!(
            panel.last_action,
            Some(ProblemsAction::TriggerQuickFix { ref uri, ref diagnostic })
                if uri == "src/a.rs" && diagnostic.message == "missing semicolon"
        ));

        // Copy message & copy JSON
        let msg = panel.copy_selected_message().unwrap();
        assert!(msg.contains("missing semicolon"));
        assert_eq!(clipboard.read_text().unwrap(), msg);

        let json = panel.copy_selected_json().unwrap();
        assert!(json.contains("\"E0001\""));
        assert_eq!(clipboard.read_text().unwrap(), json);

        // F8 cycles to next problem (index 1)
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::F8, Modifiers::none())),
            bounds,
        );
        assert_eq!(panel.selected, Some(("src/a.rs".to_string(), 1)));

        // Ctrl+F focuses filter input and typing updates filter live
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('f'), ctrl)),
            bounds,
        );
        assert!(panel.filter_focused);
        for ch in ['!', 'i', 'm', 'p', 'o', 'r', 't'] {
            panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(panel.filter, "!import");
        assert_eq!(panel.filtered_files()["src/a.rs"].len(), 1);
    }

    #[test]
    fn test_problems_panel_table_mode_render() {
        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/table.rs",
            vec![EditorDiagnostic::warning(
                Range::new(Position::new(4, 2), Position::new(4, 9)),
                "dead code",
            )
            .with_code("W001")],
        );
        panel.toggle_view_mode();
        assert_eq!(panel.view_mode, ProblemsViewMode::Table);

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Severity"));
        assert!(scene.contains_text("W001"));
        assert!(scene.contains_text("dead code"));
    }

    #[test]
    fn test_problems_panel_file_row_shows_name_dim_folder_and_count_on_the_right() {
        let root = std::env::temp_dir().join("problems_ws");
        let file = root.join("web").join("index.html");
        let uri = rustcode_platform::path_to_file_uri(&file);
        let mut panel = ProblemsPanel::new();
        panel.workspace_roots = vec![root.clone()];
        let diag = |line| {
            EditorDiagnostic::error(
                Range::new(Position::new(line, 0), Position::new(line, 4)),
                "unclosed tag",
            )
        };
        panel.set_file_diagnostics(&uri, vec![diag(1), diag(3)]);
        panel.set_file_diagnostics(
            &rustcode_platform::path_to_file_uri(&root.join("top.css")),
            vec![diag(0)],
        );

        assert_eq!(
            problem_file_label(&uri, &panel.workspace_roots),
            ("index.html".to_string(), "web".to_string())
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 200.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        let runs = scene.glyph_runs();
        assert!(!runs.iter().any(|r| r.text.contains("file://")));
        let name = runs.iter().find(|r| r.text.ends_with("index.html")).unwrap();
        let folder = runs
            .iter()
            .find(|r| r.text == "web" && r.color == theme.chrome.description_fg)
            .unwrap();
        let count = runs
            .iter()
            .find(|r| r.text == "2" && r.color == theme.chrome.badge_fg)
            .unwrap();
        assert!(folder.origin.x > name.origin.x);
        assert!(count.origin.x > folder.origin.x + folder.bounds.width());
        assert!(count.origin.x > bounds.max_x() - 60.0);
        // A file at the top of the folder has no folder text.
        assert!(runs.iter().any(|r| r.text.ends_with("top.css")));
    }

    #[test]
    fn test_problems_panel_render_and_jump_click() {
        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/app.rs",
            vec![EditorDiagnostic::error(
                Range::new(Position::new(15, 2), Position::new(15, 8)),
                "unknown identifier `foo`",
            )
            .with_source("rust-analyzer")
            .with_code("E0425")],
        );

        let bounds = Rect::from_xywh(0.0, 300.0, 800.0, 200.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("app.rs"));
        assert!(!scene.contains_text("src/app.rs"));
        assert!(scene.contains_text("unknown identifier `foo`"));
        assert!(scene.contains_text("[Error]"));
        assert!(scene.contains_text("[16:3]"));

        // Click on the diagnostic row (approx y = 300 + 24 + 4 + 22 + 5 = 355)
        let click_event = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(50.0, 355.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = panel.handle_event(&click_event, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            panel.last_action,
            Some(ProblemsAction::JumpToLocation {
                uri: "src/app.rs".to_string(),
                position: Position::new(15, 2),
            })
        );
    }

    #[test]
    fn test_problems_panel_filter_click_jump_accuracy() {
        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/service.rs",
            vec![
                EditorDiagnostic::warning(
                    Range::new(Position::new(5, 0), Position::new(5, 10)),
                    "unused import `std::io`",
                ),
                EditorDiagnostic::error(
                    Range::new(Position::new(42, 4), Position::new(42, 20)),
                    "cannot find value `database`",
                )
                .with_source("rust-analyzer")
                .with_code("E0425"),
                EditorDiagnostic::info(
                    Range::new(Position::new(100, 0), Position::new(100, 5)),
                    "todo: implement caching",
                ),
            ],
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        panel.set_filter("database");
        let filtered = panel.filtered_files();
        assert_eq!(filtered["src/service.rs"].len(), 1);
        assert_eq!(filtered["src/service.rs"][0].0, 1);

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        let click_event = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(50.0, 55.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = panel.handle_event(&click_event, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            panel.last_action,
            Some(ProblemsAction::JumpToLocation {
                uri: "src/service.rs".to_string(),
                position: Position::new(42, 4),
            })
        );
        assert_eq!(panel.selected, Some(("src/service.rs".to_string(), 1)));
    }

    #[test]
    fn test_problems_panel_scroll_wheel() {
        let mut panel = ProblemsPanel::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);

        let scroll_event = InputEvent::ScrollWheel(rustcode_platform::render::ScrollEvent {
            position: Point::new(100.0, 100.0),
            delta_x: 0.0,
            delta_y: -44.0,
            modifiers: rustcode_platform::Modifiers::none(),
        });

        let res = panel.handle_event(&scroll_event, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(panel.scroll_top, 44.0);
    }

    #[test]
    fn test_problems_panel_lsp_diagnostics_conversion() {
        use rustcode_protocols::lsp::types::{
            DiagnosticCode, DiagnosticSeverity as LspSeverity, LspDiagnostic, LspPosition,
            LspRange,
        };

        let mut panel = ProblemsPanel::new();
        let lsp_diag = LspDiagnostic {
            range: LspRange::new(LspPosition::new(10, 5), LspPosition::new(10, 15)),
            severity: Some(LspSeverity::Error),
            message: "mismatched types".to_string(),
            source: Some("rust-analyzer".to_string()),
            code: Some(DiagnosticCode::String("E0308".to_string())),
        };

        panel.set_lsp_diagnostics("file:///src/main.rs", &[lsp_diag]);

        assert_eq!(panel.total_errors(), 1);
        let diags = panel.files.get("file:///src/main.rs").unwrap();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[0].range.start, Position::new(10, 5));
        assert_eq!(diags[0].range.end, Position::new(10, 15));
        assert_eq!(diags[0].source.as_deref(), Some("rust-analyzer"));
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));
    }

    #[test]
    fn test_problems_panel_non_finite_scroll_and_bounds_safe() {
        use rustcode_platform::render::{ScrollEvent, Size};

        let mut panel = ProblemsPanel::new();
        panel.set_file_diagnostics(
            "src/lib.rs",
            vec![EditorDiagnostic::error(
                Range::new(Position::new(1, 0), Position::new(1, 4)),
                "err",
            )],
        );
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let valid_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);

        panel.scroll_top = 12.0;
        for bad_dy in [f32::NEG_INFINITY, f32::INFINITY, f32::NAN] {
            panel.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, bad_dy)),
                valid_bounds,
            );
            assert!(panel.scroll_top.is_finite());
        }
        assert_eq!(panel.scroll_top, 12.0);

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 400.0),
        ] {
            let mut scene = Scene::new();
            panel.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty());
        }
    }
}
