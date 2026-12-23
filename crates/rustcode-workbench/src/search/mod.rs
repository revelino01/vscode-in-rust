//! Cross-folder search and replace view, tree/list projection, debounced search state,
//! and GPUI `SearchView` component.

pub mod engine;
pub mod job;
pub(crate) mod layout;
pub mod search_editor;
pub mod symbols;

pub use engine::{
    apply_preserve_case, collect_workspace_search_files, merge_exclude_patterns, parse_glob_list,
    preview_replacement_for_match, replace_in_file, replace_in_file_excluding_matches,
    replace_in_text, replace_in_text_excluding_matches, replace_in_text_with_options,
    replace_in_workspace, replace_in_workspace_with_dismissals, replace_in_workspace_with_options,
    replace_single_match_in_file, replace_single_match_in_text, resolve_search_config_excludes,
    search_files, search_in_buffer, search_text, try_search_text, try_search_text_cancellable,
    try_search_text_with_open_buffers, DismissedMatch, FileSearchResult, OpenEditorBuffer,
    ReplaceFileOutcome, SearchQuery, SearchResults, TextSearchMatch, WorkspaceReplaceResult,
};
pub use job::SearchJob;
pub use search_editor::{
    SearchEditorAction, SearchEditorDocument, SearchEditorFlags, SearchEditorFocus,
    SearchEditorResultTarget, SearchEditorView, SEARCH_EDITOR_EXTENSION, SEARCH_EDITOR_URI_PREFIX,
};
pub use symbols::{
    document_symbol_end_lines, merge_and_rank_workspace_symbols, parse_lsp_workspace_symbols, search_document_symbols,
    search_workspace_symbols, search_workspace_symbols_with_lsp,
};

use crate::search::layout::{
    build_visible_rows, collect_tree_folder_keys, compute_layout, draw_codicon, draw_icon_button,
    format_summary_text, render_count_badge, render_match_line_content, split_file_and_parent,
    SearchClickTarget, ROW_HEIGHT,
};
use crate::text_input::{TextInputRenderStyle, TextInputState};
use crate::workspace::WorkspaceFolder;
use parking_lot::RwLock;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::os_ux::{ClipboardBackend, InMemoryClipboardBackend};
use rustcode_platform::render::{
    CursorShape, Edges, EventResult, FileIcons, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MouseButton, Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default debounce delay for auto-search while typing.
pub const DEFAULT_SEARCH_DEBOUNCE_MS: u64 = 250;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchAction {
    OpenMatch {
        path: PathBuf,
        line: usize,
        col: usize,
    },
    ExecuteSearch,
    Refresh,
    ExecuteReplace,
    ReplaceInFile {
        path: PathBuf,
    },
    ReplaceMatch {
        path: PathBuf,
        line: usize,
        start_col: usize,
        end_col: usize,
    },
    ClearSearch,
    OpenInEditor,
    ToggleMatchCase,
    ToggleWholeWord,
    ToggleRegex,
    TogglePreserveCase,
    ToggleReplace,
    ToggleViewMode,
    CollapseAll,
    ExpandAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchInputFocus {
    Query,
    Replace,
    Include,
    Exclude,
    Results,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchViewMode {
    #[default]
    List,
    Tree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchRow {
    FolderHeader {
        folder_key: PathBuf,
        label: String,
        depth: usize,
        is_collapsed: bool,
    },
    FileHeader {
        file_path: PathBuf,
        relative_path: PathBuf,
        folder_name: String,
        match_count: usize,
        depth: usize,
        is_collapsed: bool,
    },
    MatchLine {
        file_path: PathBuf,
        line_number: usize,
        start_col: usize,
        end_col: usize,
        line_content: String,
        depth: usize,
    },
}

pub struct SearchView {
    pub query: SearchQuery,
    pub replace_text: String,
    pub include_text: String,
    pub exclude_text: String,
    pub is_replace_expanded: bool,
    pub is_details_expanded: bool,
    pub preserve_case: bool,
    pub view_mode: SearchViewMode,
    pub results: SearchResults,
    pub collapsed_files: HashSet<PathBuf>,
    pub collapsed_folders: HashSet<PathBuf>,
    pub dismissed_files: HashSet<PathBuf>,
    pub dismissed_matches: HashSet<DismissedMatch>,
    pub query_history: Vec<String>,
    pub replace_history: Vec<String>,
    query_history_index: Option<usize>,
    query_draft: String,
    replace_history_index: Option<usize>,
    replace_draft: String,
    config_excludes: Vec<String>,
    pub selected_item: Option<usize>, // flat index across visible result rows
    pub focused_input: SearchInputFocus,
    pub last_action: Option<SearchAction>,
    pub last_error: Option<String>,
    pub last_replace_result: Option<WorkspaceReplaceResult>,
    pub localizer: Localizer,
    pub file_icons: FileIcons,
    pub scroll_top: f32,
    pub cursor_blink_visible: bool,
    pub is_searching: bool,
    pub(crate) hovered_row: Option<usize>,
    hovered_target: Option<SearchClickTarget>,
    hover_revision: u64,
    query_input: TextInputState,
    replace_input: TextInputState,
    include_input: TextInputState,
    exclude_input: TextInputState,
    clipboard: Arc<dyn ClipboardBackend>,
    last_font: RwLock<FontMetrics>,
    debounce_duration: Duration,
    pending_search_deadline: Option<Instant>,
    search_generation: u64,
}

impl Default for SearchView {
    fn default() -> Self {
        Self::new()
    }
}

/// Id of the "Replace All" confirmation dialog (hand-test notes N5).
pub const REPLACE_ALL_CONFIRM_ID: &str = "builtin:searchReplaceAllConfirm";
/// Primary button of that dialog.
pub const REPLACE_ALL_CONFIRM_BUTTON: &str = "Replace";

/// VS Code's question before Replace All in files (`buildReplaceAllConfirmationMessage`),
/// with its singular/plural wording.
pub fn replace_all_confirmation_message(
    occurrences: usize,
    file_count: usize,
    replace_value: &str,
) -> String {
    let occ = if occurrences == 1 {
        "occurrence"
    } else {
        "occurrences"
    };
    let files = if file_count == 1 { "file" } else { "files" };
    if replace_value.is_empty() {
        format!("Replace {occurrences} {occ} across {file_count} {files}?")
    } else {
        format!("Replace {occurrences} {occ} across {file_count} {files} with '{replace_value}'?")
    }
}

impl SearchView {
    /// `(occurrences, files)` in the current results, which Replace All would change.
    pub fn replace_all_counts(&self) -> (usize, usize) {
        let files = self
            .results
            .file_results
            .iter()
            .filter(|f| !f.matches.is_empty())
            .count();
        let occurrences = self
            .results
            .file_results
            .iter()
            .map(|f| f.matches.len())
            .sum();
        (occurrences, files)
    }
    pub fn new() -> Self {
        Self {
            query: SearchQuery::default(),
            replace_text: String::new(),
            include_text: String::new(),
            exclude_text: String::new(),
            is_replace_expanded: false,
            is_details_expanded: false,
            preserve_case: false,
            view_mode: SearchViewMode::List,
            results: SearchResults::default(),
            collapsed_files: HashSet::new(),
            collapsed_folders: HashSet::new(),
            dismissed_files: HashSet::new(),
            dismissed_matches: HashSet::new(),
            query_history: Vec::new(),
            replace_history: Vec::new(),
            query_history_index: None,
            query_draft: String::new(),
            replace_history_index: None,
            replace_draft: String::new(),
            config_excludes: Vec::new(),
            selected_item: None,
            focused_input: SearchInputFocus::Query,
            last_action: None,
            last_error: None,
            last_replace_result: None,
            localizer: Localizer::default(),
            file_icons: FileIcons::default(),
            scroll_top: 0.0,
            cursor_blink_visible: true,
            is_searching: false,
            hovered_row: None,
            hovered_target: None,
            hover_revision: 0,
            query_input: TextInputState::new(),
            replace_input: TextInputState::new(),
            include_input: TextInputState::new(),
            exclude_input: TextInputState::new(),
            clipboard: Arc::new(InMemoryClipboardBackend::new()),
            last_font: RwLock::new(FontMetrics::default_ui()),
            debounce_duration: Duration::from_millis(DEFAULT_SEARCH_DEBOUNCE_MS),
            pending_search_deadline: None,
            search_generation: 0,
        }
    }

    /// Attach a platform clipboard backend (used by Ctrl+C / Ctrl+X / Ctrl+V in all search inputs).
    pub fn set_clipboard_backend(&mut self, backend: Arc<dyn ClipboardBackend>) {
        self.clipboard = backend;
    }

    /// Configure the debounce interval for auto-search while typing.
    pub fn set_debounce_duration(&mut self, duration: Duration) {
        self.debounce_duration = duration;
    }

    /// Current debounce interval.
    pub fn debounce_duration(&self) -> Duration {
        self.debounce_duration
    }

    /// Returns `true` when one of the editable text inputs (Query/Replace/Include/Exclude) has focus.
    pub fn is_text_input_focused(&self) -> bool {
        matches!(
            self.focused_input,
            SearchInputFocus::Query
                | SearchInputFocus::Replace
                | SearchInputFocus::Include
                | SearchInputFocus::Exclude
        )
    }

    /// Returns `true` while any text input has an active mouse drag selection.
    pub fn is_dragging(&self) -> bool {
        self.query_input.is_dragging()
            || self.replace_input.is_dragging()
            || self.include_input.is_dragging()
            || self.exclude_input.is_dragging()
    }

    /// Returns `true` when any header/input button or result row is currently hovered.
    pub fn has_hover(&self) -> bool {
        self.hovered_row.is_some() || self.hovered_target.is_some()
    }

    /// Monotonic counter incremented whenever the hovered target or row changes.
    pub fn hover_revision(&self) -> u64 {
        self.hover_revision
    }

    /// Clear any active hover target/row. Returns `true` if hover state changed.
    pub fn clear_hover(&mut self) -> bool {
        let had = self.has_hover();
        if had {
            self.hovered_row = None;
            self.hovered_target = None;
            self.hover_revision = self.hover_revision.wrapping_add(1);
        }
        had
    }

    /// Select all text in the currently focused input (e.g. when opening via Ctrl+Shift+F/H).
    pub fn select_all_in_focused_input(&mut self) {
        match self.focused_input {
            SearchInputFocus::Query => self.query_input.select_all(&self.query.query),
            SearchInputFocus::Replace => self.replace_input.select_all(&self.replace_text),
            SearchInputFocus::Include => self.include_input.select_all(&self.include_text),
            SearchInputFocus::Exclude => self.exclude_input.select_all(&self.exclude_text),
            SearchInputFocus::Results => {}
        }
    }

    /// Active selection slice in the currently focused input (for inspection and testing).
    pub fn focused_selected_text(&self) -> &str {
        match self.focused_input {
            SearchInputFocus::Query => self.query_input.selected_text(&self.query.query),
            SearchInputFocus::Replace => self.replace_input.selected_text(&self.replace_text),
            SearchInputFocus::Include => self.include_input.selected_text(&self.include_text),
            SearchInputFocus::Exclude => self.exclude_input.selected_text(&self.exclude_text),
            SearchInputFocus::Results => "",
        }
    }

    /// Current caret byte offset in the focused input.
    pub fn focused_cursor_offset(&self) -> usize {
        match self.focused_input {
            SearchInputFocus::Query => self.query_input.cursor(&self.query.query),
            SearchInputFocus::Replace => self.replace_input.cursor(&self.replace_text),
            SearchInputFocus::Include => self.include_input.cursor(&self.include_text),
            SearchInputFocus::Exclude => self.exclude_input.cursor(&self.exclude_text),
            SearchInputFocus::Results => 0,
        }
    }

    /// Schedule an auto-search after `debounce_duration` (or clear immediately when query is empty).
    pub fn schedule_debounced_search(&mut self) {
        self.schedule_debounced_search_at(Instant::now());
    }

    /// Schedule an auto-search relative to an explicit `now` timestamp (for deterministic tests).
    pub fn schedule_debounced_search_at(&mut self, now: Instant) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.dismissed_files.clear();
        self.dismissed_matches.clear();
        if self.query.query.trim().is_empty() {
            self.pending_search_deadline = None;
            self.is_searching = false;
            self.results = SearchResults::default();
            self.last_error = None;
            self.selected_item = None;
            self.scroll_top = 0.0;
        } else {
            self.pending_search_deadline = Some(now + self.debounce_duration);
        }
    }

    /// Cancel any queued debounce timer without altering existing results.
    pub fn cancel_pending_debounce(&mut self) {
        self.pending_search_deadline = None;
    }

    /// Returns `true` when a debounced auto-search is waiting to fire.
    pub fn has_pending_debounced_search(&self) -> bool {
        self.pending_search_deadline.is_some()
    }

    /// Next scheduled debounce deadline, if any.
    pub fn next_debounce_deadline(&self) -> Option<Instant> {
        self.pending_search_deadline
    }

    /// Consume the pending debounce timer when `now` has reached its deadline.
    pub fn take_due_debounced_search(&mut self, now: Instant) -> bool {
        if self.pending_search_deadline.is_some_and(|d| now >= d) {
            self.pending_search_deadline = None;
            return !self.query.query.trim().is_empty();
        }
        false
    }

    /// Monotonic generation bumped whenever a search is queued, started, or cleared.
    pub fn search_generation(&self) -> u64 {
        self.search_generation
    }

    /// Advance the generation and mark a background search as in-flight.
    pub fn begin_background_search(&mut self) -> u64 {
        self.pending_search_deadline = None;
        self.search_generation = self.search_generation.wrapping_add(1);
        self.is_searching = !self.query.query.trim().is_empty();
        if !self.is_searching {
            self.results = SearchResults::default();
            self.last_error = None;
            self.selected_item = None;
            self.scroll_top = 0.0;
        }
        self.search_generation
    }

    /// Apply the result of a completed search matching `generation`. Returns `true` if applied.
    pub fn apply_search_result(
        &mut self,
        generation: u64,
        outcome: Result<SearchResults, String>,
    ) -> bool {
        if generation != self.search_generation {
            return false;
        }
        self.is_searching = false;
        match outcome {
            Ok(mut results) => {
                if !self.dismissed_files.is_empty() || !self.dismissed_matches.is_empty() {
                    results.file_results.retain_mut(|f| {
                        if self
                            .dismissed_files
                            .iter()
                            .any(|d| rustcode_platform::paths_equivalent(d, &f.file_path))
                        {
                            return false;
                        }
                        if !self.dismissed_matches.is_empty() {
                            f.matches.retain(|m| {
                                !self.dismissed_matches.iter().any(|dm| {
                                    dm.line_number == m.line_number
                                        && dm.start_col == m.start_col
                                        && dm.end_col == m.end_col
                                        && rustcode_platform::paths_equivalent(
                                            &dm.file_path,
                                            &f.file_path,
                                        )
                                })
                            });
                        }
                        !f.matches.is_empty()
                    });
                    results.total_matches = results
                        .file_results
                        .iter()
                        .map(|f| f.matches.len())
                        .sum();
                }
                self.results = results;
                self.last_error = None;
                self.scroll_top = 0.0;
                self.selected_item = if self.results.total_matches > 0 {
                    // Focus first match line when visible
                    self.visible_rows()
                        .iter()
                        .position(|r| matches!(r, SearchRow::MatchLine { .. }))
                        .or(Some(0))
                } else {
                    None
                };
            }
            Err(err) => {
                self.results = SearchResults::default();
                self.last_error = Some(err);
                self.selected_item = None;
                self.scroll_top = 0.0;
            }
        }
        true
    }

    /// Apply `files.exclude` + `search.exclude` (respecting `false` overrides) and
    /// `search.useIgnoreFiles` from `ConfigurationService` onto this view's active query.
    pub fn apply_config(&mut self, config: &ConfigurationService, resource: Option<&Path>) {
        let (excludes, use_ignore) = resolve_search_config_excludes(config, resource);
        self.config_excludes = excludes;
        self.query.use_gitignore = use_ignore;
        self.rebuild_effective_excludes();
    }

    fn rebuild_effective_excludes(&mut self) {
        let mut combined = if self.query.use_exclude_settings {
            self.config_excludes.clone()
        } else {
            Vec::new()
        };
        for pat in parse_glob_list(&self.exclude_text) {
            if !combined.contains(&pat) {
                combined.push(pat);
            }
        }
        self.query.files_to_exclude = combined;
    }

    /// Configure surrounding context lines before/after each match.
    pub fn set_context_lines(&mut self, before: usize, after: usize) {
        self.query.context_lines_before = before.min(50);
        self.query.context_lines_after = after.min(50);
    }

    /// Record a non-empty query in search history (most recent at the end, deduplicated).
    pub fn push_query_history(&mut self, q: &str) {
        let trimmed = q.trim();
        if trimmed.is_empty() {
            return;
        }
        self.query_history.retain(|h| h != q);
        self.query_history.push(q.to_string());
        if self.query_history.len() > 50 {
            let excess = self.query_history.len() - 50;
            self.query_history.drain(0..excess);
        }
        self.query_history_index = None;
    }

    /// Record a replace string in replace history (most recent at the end, deduplicated).
    pub fn push_replace_history(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.replace_history.retain(|h| h != text);
        self.replace_history.push(text.to_string());
        if self.replace_history.len() > 50 {
            let excess = self.replace_history.len() - 50;
            self.replace_history.drain(0..excess);
        }
        self.replace_history_index = None;
    }

    /// Cycle through query history (`older = true` for Up, `older = false` for Down).
    pub fn cycle_query_history(&mut self, older: bool) -> bool {
        if self.query_history.is_empty() {
            return false;
        }
        if older {
            let next_idx = match self.query_history_index {
                None => {
                    self.query_draft = self.query.query.clone();
                    self.query_history.len() - 1
                }
                Some(0) => 0,
                Some(i) => i - 1,
            };
            self.query_history_index = Some(next_idx);
            self.query.query = self.query_history[next_idx].clone();
            self.query_input.reset_to_end(&self.query.query);
            true
        } else {
            let Some(cur) = self.query_history_index else {
                return false;
            };
            if cur + 1 < self.query_history.len() {
                let next_idx = cur + 1;
                self.query_history_index = Some(next_idx);
                self.query.query = self.query_history[next_idx].clone();
            } else {
                self.query_history_index = None;
                self.query.query = self.query_draft.clone();
            }
            self.query_input.reset_to_end(&self.query.query);
            true
        }
    }

    /// Cycle through replace history (`older = true` for Up, `older = false` for Down).
    pub fn cycle_replace_history(&mut self, older: bool) -> bool {
        if self.replace_history.is_empty() {
            return false;
        }
        if older {
            let next_idx = match self.replace_history_index {
                None => {
                    self.replace_draft = self.replace_text.clone();
                    self.replace_history.len() - 1
                }
                Some(0) => 0,
                Some(i) => i - 1,
            };
            self.replace_history_index = Some(next_idx);
            self.replace_text = self.replace_history[next_idx].clone();
            self.replace_input.reset_to_end(&self.replace_text);
            true
        } else {
            let Some(cur) = self.replace_history_index else {
                return false;
            };
            if cur + 1 < self.replace_history.len() {
                let next_idx = cur + 1;
                self.replace_history_index = Some(next_idx);
                self.replace_text = self.replace_history[next_idx].clone();
            } else {
                self.replace_history_index = None;
                self.replace_text = self.replace_draft.clone();
            }
            self.replace_input.reset_to_end(&self.replace_text);
            true
        }
    }

    /// Build a live `.code-search` [`SearchEditorDocument`] snapshot from this sidebar search state.
    pub fn to_search_editor_document(&self) -> SearchEditorDocument {
        let mut doc = SearchEditorDocument {
            query: self.query.query.clone(),
            flags: SearchEditorFlags {
                case_sensitive: self.query.match_case,
                whole_word: self.query.match_whole_word,
                is_regex: self.query.is_regex,
                ignore_exclude_settings: !self.query.use_exclude_settings,
                only_open_editors: self.query.only_open_editors,
            },
            including: self.include_text.clone(),
            excluding: self.exclude_text.clone(),
            context_lines: self
                .query
                .context_lines_before
                .max(self.query.context_lines_after),
            results: self.results.clone(),
            last_error: self.last_error.clone(),
            result_line_map: std::collections::HashMap::new(),
        };
        let _ = doc.serialize();
        doc
    }

    /// Execute the current search synchronously across the given workspace folders.
    pub fn execute_search(&mut self, folders: &[WorkspaceFolder]) {
        self.execute_search_with_buffers(folders, &[]);
    }

    /// Execute the current search synchronously across workspace folders and open/dirty/untitled buffers.
    pub fn execute_search_with_buffers(
        &mut self,
        folders: &[WorkspaceFolder],
        open_buffers: &[OpenEditorBuffer],
    ) {
        self.pending_search_deadline = None;
        let q_snap = self.query.query.clone();
        self.push_query_history(&q_snap);
        self.search_generation = self.search_generation.wrapping_add(1);
        let gen = self.search_generation;
        let outcome = try_search_text_with_open_buffers(folders, &self.query, open_buffers, None);
        self.apply_search_result(gen, outcome);
    }

    /// Replace all matches across the workspace (honoring `preserve_case`, dismissed files,
    /// AND individually dismissed matches) and refresh results.
    pub fn execute_replace(
        &mut self,
        folders: &[WorkspaceFolder],
    ) -> Result<WorkspaceReplaceResult, String> {
        let q_snap = self.query.query.clone();
        let r_snap = self.replace_text.clone();
        self.push_query_history(&q_snap);
        self.push_replace_history(&r_snap);
        match replace_in_workspace_with_dismissals(
            folders,
            &self.query,
            &self.replace_text,
            self.preserve_case,
            &self.dismissed_files,
            &self.dismissed_matches,
        ) {
            Ok(outcome) => {
                self.last_error = None;
                self.last_replace_result = Some(outcome.clone());
                self.execute_search(folders);
                Ok(outcome)
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Replace all non-dismissed matches in a single file on disk and refresh results.
    pub fn execute_replace_in_file(
        &mut self,
        path: &Path,
        folders: &[WorkspaceFolder],
    ) -> Result<Option<ReplaceFileOutcome>, String> {
        let file_dismissed: Vec<(usize, usize, usize)> = self
            .dismissed_matches
            .iter()
            .filter(|m| rustcode_platform::paths_equivalent(&m.file_path, path))
            .map(|m| (m.line_number, m.start_col, m.end_col))
            .collect();
        match replace_in_file_excluding_matches(
            path,
            &self.query,
            &self.replace_text,
            self.preserve_case,
            &file_dismissed,
        ) {
            Ok(outcome) => {
                self.last_error = None;
                if let Some(ref file_outcome) = outcome {
                    self.last_replace_result = Some(WorkspaceReplaceResult {
                        files_modified: 1,
                        total_replacements: file_outcome.replacements,
                        modified_files: vec![file_outcome.clone()],
                        ..Default::default()
                    });
                }
                self.execute_search(folders);
                Ok(outcome)
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Replace a single match in a file on disk and refresh results.
    pub fn execute_replace_match(
        &mut self,
        path: &Path,
        line: usize,
        start_col: usize,
        end_col: usize,
        folders: &[WorkspaceFolder],
    ) -> Result<Option<ReplaceFileOutcome>, String> {
        match replace_single_match_in_file(
            path,
            &self.query,
            line,
            start_col,
            end_col,
            &self.replace_text,
            self.preserve_case,
        ) {
            Ok(outcome) => {
                self.last_error = None;
                if let Some(ref file_outcome) = outcome {
                    self.last_replace_result = Some(WorkspaceReplaceResult {
                        files_modified: 1,
                        total_replacements: file_outcome.replacements,
                        modified_files: vec![file_outcome.clone()],
                        ..Default::default()
                    });
                }
                self.execute_search(folders);
                Ok(outcome)
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Clear results, query, errors, and pending search timers.
    pub fn clear(&mut self) {
        self.query.query.clear();
        self.query_input.reset_to_end(&self.query.query);
        self.results = SearchResults::default();
        self.collapsed_files.clear();
        self.collapsed_folders.clear();
        self.dismissed_files.clear();
        self.dismissed_matches.clear();
        self.query_history_index = None;
        self.replace_history_index = None;
        self.selected_item = None;
        self.last_error = None;
        self.last_replace_result = None;
        self.scroll_top = 0.0;
        self.is_searching = false;
        self.pending_search_deadline = None;
        self.search_generation = self.search_generation.wrapping_add(1);
    }

    pub fn set_query(&mut self, q: &str) {
        self.query.query = q.to_string();
        self.query_input.reset_to_end(&self.query.query);
    }

    pub fn set_replace_text(&mut self, text: &str) {
        self.replace_text = text.to_string();
        self.replace_input.reset_to_end(&self.replace_text);
    }

    pub fn set_include_text(&mut self, text: &str) {
        self.include_text = text.to_string();
        self.include_input.reset_to_end(&self.include_text);
        self.query.files_to_include = parse_glob_list(&self.include_text);
    }

    pub fn set_exclude_text(&mut self, text: &str) {
        self.exclude_text = text.to_string();
        self.exclude_input.reset_to_end(&self.exclude_text);
        self.rebuild_effective_excludes();
    }

    /// Toggle visibility of the "files to include" / "files to exclude" query details inputs
    /// (`workbench.action.search.toggleQueryDetails` / `Ctrl+Shift+J`).
    /// Returns the new expanded state.
    pub fn toggle_query_details(&mut self) -> bool {
        self.is_details_expanded = !self.is_details_expanded;
        if self.is_details_expanded {
            self.focused_input = SearchInputFocus::Include;
        } else if matches!(
            self.focused_input,
            SearchInputFocus::Include | SearchInputFocus::Exclude
        ) {
            self.focused_input = SearchInputFocus::Query;
        }
        self.is_details_expanded
    }

    /// Dismiss a file from the current search results.
    pub fn dismiss_file(&mut self, path: &Path) {
        self.dismissed_files.insert(path.to_path_buf());
        self.results.file_results.retain(|f| f.file_path != path);
        self.recount_total_matches();
    }

    /// Dismiss a single match line from the current search results AND exclude it from Replace All.
    pub fn dismiss_match(&mut self, path: &Path, line: usize, start_col: usize, end_col: usize) {
        self.dismissed_matches.insert(DismissedMatch {
            file_path: path.to_path_buf(),
            line_number: line,
            start_col,
            end_col,
        });
        if let Some(file_res) = self
            .results
            .file_results
            .iter_mut()
            .find(|f| f.file_path == path)
        {
            if let Some(pos) = file_res.matches.iter().position(|m| {
                m.line_number == line && m.start_col == start_col && m.end_col == end_col
            }) {
                file_res.matches.remove(pos);
            }
        }
        self.results.file_results.retain(|f| !f.matches.is_empty());
        self.recount_total_matches();
    }

    fn recount_total_matches(&mut self) {
        self.results.total_matches = self
            .results
            .file_results
            .iter()
            .map(|f| f.matches.len())
            .sum();
        let count = self.visible_rows().len();
        if count == 0 {
            self.selected_item = None;
            self.scroll_top = 0.0;
        } else if let Some(sel) = self.selected_item {
            self.selected_item = Some(sel.min(count - 1));
        }
    }

    /// Returns `true` when results exist and every file/folder node is currently collapsed.
    pub fn all_results_collapsed(&self) -> bool {
        if self.results.file_results.is_empty() {
            return false;
        }
        let all_files = self
            .results
            .file_results
            .iter()
            .all(|f| self.collapsed_files.contains(&f.file_path));
        match self.view_mode {
            SearchViewMode::List => all_files,
            SearchViewMode::Tree => {
                let folders = collect_tree_folder_keys(&self.results.file_results);
                all_files && folders.iter().all(|k| self.collapsed_folders.contains(k))
            }
        }
    }

    /// Collapse all files (and folders in tree mode).
    pub fn collapse_all(&mut self) {
        for f in &self.results.file_results {
            self.collapsed_files.insert(f.file_path.clone());
        }
        for folder_key in collect_tree_folder_keys(&self.results.file_results) {
            self.collapsed_folders.insert(folder_key);
        }
        self.scroll_top = 0.0;
        let row_count = self.visible_rows().len();
        if let Some(sel) = self.selected_item {
            self.selected_item = (row_count > 0).then(|| sel.min(row_count - 1));
        }
    }

    /// Expand all files and folders.
    pub fn expand_all(&mut self) {
        self.collapsed_files.clear();
        self.collapsed_folders.clear();
    }

    /// Toggle between List view and Tree view.
    pub fn toggle_view_mode(&mut self) {
        self.view_mode = match self.view_mode {
            SearchViewMode::List => SearchViewMode::Tree,
            SearchViewMode::Tree => SearchViewMode::List,
        };
        self.scroll_top = 0.0;
    }

    /// Generate flat list of visible rows (folder headers, file headers, and line matches).
    pub fn visible_rows(&self) -> Vec<SearchRow> {
        build_visible_rows(
            &self.results.file_results,
            self.view_mode,
            &self.collapsed_files,
            &self.collapsed_folders,
        )
    }

    /// Compute the IME caret rectangle in window pixel coordinates for the focused search input.
    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_text_input_focused() || !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let layout = compute_layout(self, bounds, font);
        let input_font_size = font.font_size * 0.9;
        match self.focused_input {
            SearchInputFocus::Query => Some(self.query_input.ime_cursor_area(
                &self.query.query,
                layout.query_text_rect,
                font,
                input_font_size,
            )),
            SearchInputFocus::Replace => layout.replace_text_rect.map(|r| {
                self.replace_input
                    .ime_cursor_area(&self.replace_text, r, font, input_font_size)
            }),
            SearchInputFocus::Include => layout.include_text_rect.map(|r| {
                self.include_input
                    .ime_cursor_area(&self.include_text, r, font, font.font_size * 0.85)
            }),
            SearchInputFocus::Exclude => layout.exclude_text_rect.map(|r| {
                self.exclude_input
                    .ime_cursor_area(&self.exclude_text, r, font, font.font_size * 0.85)
            }),
            SearchInputFocus::Results => None,
        }
    }

    /// Return the input box bounds for accessibility tree generation.
    pub fn query_input_bounds(&self, bounds: Rect, font: &FontMetrics) -> Rect {
        compute_layout(self, bounds, font).query_box_rect
    }

    /// Return the replace input box bounds when Replace is expanded.
    pub fn replace_input_bounds(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        compute_layout(self, bounds, font).replace_box_rect
    }

    /// Return the scrollable results area bounds.
    pub fn results_bounds(&self, bounds: Rect, font: &FontMetrics) -> Rect {
        compute_layout(self, bounds, font).results_rect
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let font = self.last_font.read().clone();
        let layout = compute_layout(self, bounds, &font);
        match layout.hit_test(pos) {
            Some(
                SearchClickTarget::QueryInput
                | SearchClickTarget::ReplaceInput
                | SearchClickTarget::IncludeInput
                | SearchClickTarget::ExcludeInput,
            ) => CursorShape::Text,
            Some(_) => CursorShape::Pointer,
            None => CursorShape::Default,
        }
    }

    fn cycle_input_focus(&mut self, reverse: bool) {
        let mut order = vec![SearchInputFocus::Query];
        if self.is_replace_expanded {
            order.push(SearchInputFocus::Replace);
        }
        if self.is_details_expanded {
            order.push(SearchInputFocus::Include);
            order.push(SearchInputFocus::Exclude);
        }
        let cur_idx = order
            .iter()
            .position(|f| *f == self.focused_input)
            .unwrap_or(0);
        let next_idx = if reverse {
            (cur_idx + order.len() - 1) % order.len()
        } else {
            (cur_idx + 1) % order.len()
        };
        self.focused_input = order[next_idx];
        self.select_all_in_focused_input();
    }

    fn ensure_selected_row_visible(&mut self, bounds: Rect) {
        let Some(sel) = self.selected_item else {
            return;
        };
        let font = self.last_font.read().clone();
        let layout = compute_layout(self, bounds, &font);
        let view_h = layout.results_rect.height();
        if view_h <= 0.0 {
            return;
        }
        let row_top = sel as f32 * ROW_HEIGHT;
        let row_bot = row_top + ROW_HEIGHT;
        if row_top < self.scroll_top {
            self.scroll_top = row_top;
        } else if row_bot > self.scroll_top + view_h {
            self.scroll_top = (row_bot - view_h).max(0.0);
        }
        let max_scroll = (layout.total_content_height - view_h).max(0.0);
        self.scroll_top = self.scroll_top.clamp(0.0, max_scroll);
    }

    fn has_clearable_state(&self) -> bool {
        !self.query.query.is_empty()
            || !self.results.file_results.is_empty()
            || self.last_error.is_some()
    }
}

impl View for SearchView {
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
        *self.last_font.write() = font.clone();

        // Sidebar background
        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        let layout = compute_layout(self, bounds, font);
        let hovered = self.hovered_target.as_ref();

        // 1. Header title + 5 action buttons (matching issue2_settings.png & issue2_expected.png)
        if layout.header_title_rect.is_finite_positive() {
            let title_y = layout.header_rect.min_y()
                + ((layout.header_rect.height() - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    self.localizer.t("search.title", "Search"),
                    Point::new(layout.header_title_rect.min_x(), title_y),
                    layout.header_title_rect,
                    theme.sidebar_header_fg,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
        }

        let has_query = !self.query.query.trim().is_empty();
        let has_results = !self.results.file_results.is_empty();
        let all_collapsed = self.all_results_collapsed();

        draw_icon_button(
            scene,
            "refresh",
            layout.refresh_rect,
            hovered == Some(&SearchClickTarget::HeaderRefresh),
            false,
            has_query,
            theme,
            font,
        );
        draw_icon_button(
            scene,
            "clear-all",
            layout.clear_rect,
            hovered == Some(&SearchClickTarget::HeaderClear),
            false,
            self.has_clearable_state(),
            theme,
            font,
        );
        draw_icon_button(
            scene,
            "new-file",
            layout.open_editor_rect,
            hovered == Some(&SearchClickTarget::HeaderOpenEditor),
            false,
            true,
            theme,
            font,
        );
        draw_icon_button(
            scene,
            match self.view_mode {
                SearchViewMode::List => "list-tree",
                SearchViewMode::Tree => "list-flat",
            },
            layout.view_mode_rect,
            hovered == Some(&SearchClickTarget::HeaderToggleViewMode),
            self.view_mode == SearchViewMode::Tree,
            true,
            theme,
            font,
        );
        draw_icon_button(
            scene,
            if all_collapsed {
                "expand-all"
            } else {
                "collapse-all"
            },
            layout.collapse_toggle_rect,
            hovered == Some(&SearchClickTarget::HeaderCollapseExpand),
            false,
            has_results,
            theme,
            font,
        );

        // 2. Replace toggle chevron left of inputs
        draw_icon_button(
            scene,
            if self.is_replace_expanded {
                "chevron-down"
            } else {
                "chevron-right"
            },
            layout.replace_chevron_rect,
            hovered == Some(&SearchClickTarget::ToggleReplace),
            false,
            true,
            theme,
            font,
        );

        // 3. Query input box + selection/caret + inline option toggles (`Aa`, whole word, `.*`)
        let query_focused = self.focused_input == SearchInputFocus::Query;
        let query_border = if self.last_error.is_some() {
            theme.editor_error_foreground
        } else if query_focused {
            theme.focus_outline_color()
        } else {
            theme.widgets.input_border
        };
        scene.push_finite_quad(
            Quad::new(layout.query_box_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(query_border, 1.0)
                .with_corner_radius(2.0),
        );

        let sel_luma = 0.299 * theme.editor_selection.r
            + 0.587 * theme.editor_selection.g
            + 0.114 * theme.editor_selection.b;
        let selection_fg = if sel_luma > 0.55 {
            theme.widgets.input_fg
        } else {
            Rgba::white()
        };
        let placeholder_query = self.localizer.t("search.placeholder", "Search");
        self.query_input.render(
            &self.query.query,
            layout.query_text_rect,
            font,
            &TextInputRenderStyle {
                placeholder: &placeholder_query,
                font_size: font.font_size * 0.9,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg,
                caret_color: theme.editor_cursor,
                focused: query_focused,
                caret_visible: self.cursor_blink_visible,
            },
            scene,
        );

        draw_icon_button(
            scene,
            "case-sensitive",
            layout.match_case_rect,
            hovered == Some(&SearchClickTarget::ToggleMatchCase),
            self.query.match_case,
            true,
            theme,
            font,
        );
        draw_icon_button(
            scene,
            "whole-word",
            layout.whole_word_rect,
            hovered == Some(&SearchClickTarget::ToggleWholeWord),
            self.query.match_whole_word,
            true,
            theme,
            font,
        );
        draw_icon_button(
            scene,
            "regex",
            layout.regex_rect,
            hovered == Some(&SearchClickTarget::ToggleRegex),
            self.query.is_regex,
            true,
            theme,
            font,
        );

        // 4. Optional Replace row: input box + Preserve Case (`AB`) + Replace All button
        if let (Some(rep_box), Some(rep_text_rect), Some(pcase_rect), Some(rep_all_rect)) = (
            layout.replace_box_rect,
            layout.replace_text_rect,
            layout.preserve_case_rect,
            layout.replace_all_rect,
        ) {
            let replace_focused = self.focused_input == SearchInputFocus::Replace;
            let rep_border = if replace_focused {
                theme.focus_outline_color()
            } else {
                theme.widgets.input_border
            };
            scene.push_finite_quad(
                Quad::new(rep_box)
                    .with_background(theme.widgets.input_bg)
                    .with_border(rep_border, 1.0)
                    .with_corner_radius(2.0),
            );

            let placeholder_replace = self.localizer.t("search.replacePlaceholder", "Replace");
            self.replace_input.render(
                &self.replace_text,
                rep_text_rect,
                font,
                &TextInputRenderStyle {
                    placeholder: &placeholder_replace,
                    font_size: font.font_size * 0.9,
                    text_color: theme.widgets.input_fg,
                    placeholder_color: theme.chrome.placeholder_fg,
                    selection_bg: theme.editor_selection,
                    selection_fg,
                    caret_color: theme.editor_cursor,
                    focused: replace_focused,
                    caret_visible: self.cursor_blink_visible,
                },
                scene,
            );

            draw_icon_button(
                scene,
                "preserve-case",
                pcase_rect,
                hovered == Some(&SearchClickTarget::TogglePreserveCase),
                self.preserve_case,
                true,
                theme,
                font,
            );
            draw_icon_button(
                scene,
                "replace-all",
                rep_all_rect,
                hovered == Some(&SearchClickTarget::ReplaceAllButton),
                false,
                has_query,
                theme,
                font,
            );
        }

        // 5. Toggle Search Details (`...`) button
        let has_filters = !self.query.files_to_include.is_empty()
            || !self.query.files_to_exclude.is_empty();
        draw_icon_button(
            scene,
            "ellipsis",
            layout.details_toggle_rect,
            hovered == Some(&SearchClickTarget::ToggleDetails),
            self.is_details_expanded || has_filters,
            true,
            theme,
            font,
        );

        // 6. Optional Files to Include / Exclude inputs
        if let (
            Some(inc_lbl),
            Some(inc_box),
            Some(inc_txt),
            Some(exc_lbl),
            Some(exc_box),
            Some(exc_txt),
        ) = (
            layout.include_label_rect,
            layout.include_box_rect,
            layout.include_text_rect,
            layout.exclude_label_rect,
            layout.exclude_box_rect,
            layout.exclude_text_rect,
        ) {
            scene.push_finite_text(
                GlyphRun::new(
                    self.localizer
                        .t("search.filesToInclude", "files to include"),
                    Point::new(inc_lbl.min_x(), inc_lbl.min_y()),
                    inc_lbl,
                    theme.chrome.description_fg,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );
            let inc_focused = self.focused_input == SearchInputFocus::Include;
            scene.push_finite_quad(
                Quad::new(inc_box)
                    .with_background(theme.widgets.input_bg)
                    .with_border(
                        if inc_focused {
                            theme.focus_outline_color()
                        } else {
                            theme.widgets.input_border
                        },
                        1.0,
                    )
                    .with_corner_radius(2.0),
            );
            self.include_input.render(
                &self.include_text,
                inc_txt,
                font,
                &TextInputRenderStyle {
                    placeholder: "e.g. *.rs, src/**/include",
                    font_size: font.font_size * 0.85,
                    text_color: theme.widgets.input_fg,
                    placeholder_color: theme.chrome.placeholder_fg,
                    selection_bg: theme.editor_selection,
                    selection_fg,
                    caret_color: theme.editor_cursor,
                    focused: inc_focused,
                    caret_visible: self.cursor_blink_visible,
                },
                scene,
            );

            scene.push_finite_text(
                GlyphRun::new(
                    self.localizer
                        .t("search.filesToExclude", "files to exclude"),
                    Point::new(exc_lbl.min_x(), exc_lbl.min_y()),
                    exc_lbl,
                    theme.chrome.description_fg,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );
            let exc_focused = self.focused_input == SearchInputFocus::Exclude;
            scene.push_finite_quad(
                Quad::new(exc_box)
                    .with_background(theme.widgets.input_bg)
                    .with_border(
                        if exc_focused {
                            theme.focus_outline_color()
                        } else {
                            theme.widgets.input_border
                        },
                        1.0,
                    )
                    .with_corner_radius(2.0),
            );
            self.exclude_input.render(
                &self.exclude_text,
                exc_txt,
                font,
                &TextInputRenderStyle {
                    placeholder: "e.g. *.min.js, dist/**",
                    font_size: font.font_size * 0.85,
                    text_color: theme.widgets.input_fg,
                    placeholder_color: theme.chrome.placeholder_fg,
                    selection_bg: theme.editor_selection,
                    selection_fg,
                    caret_color: theme.editor_cursor,
                    focused: exc_focused,
                    caret_visible: self.cursor_blink_visible,
                },
                scene,
            );
        }

        // 7. Summary / Error bar (+ clickable "Open in editor" link)
        if let (Some(summary_rect), Some(summary_text)) =
            (layout.summary_rect, format_summary_text(self))
        {
            let sum_font_size = font.font_size * 0.85;
            let sum_y = summary_rect.min_y()
                + ((summary_rect.height() - font.line_height) * 0.5).max(0.0);
            let sum_color = if self.last_error.is_some() {
                theme.editor_error_foreground
            } else {
                theme.chrome.description_fg
            };

            if let Some(link_rect) = layout.open_in_editor_link_rect {
                let prefix = format!("{summary_text} - ");
                scene.push_finite_text(
                    GlyphRun::new(
                        prefix,
                        Point::new(summary_rect.min_x(), sum_y),
                        summary_rect,
                        sum_color,
                        sum_font_size,
                    )
                    .with_font_metrics(font),
                );
                let link_hovered = hovered == Some(&SearchClickTarget::OpenInEditorLink);
                scene.push_finite_text(
                    GlyphRun::new(
                        "Open in editor".to_string(),
                        Point::new(link_rect.min_x(), sum_y),
                        link_rect,
                        theme.chrome.link_fg,
                        sum_font_size,
                    )
                    .with_font_metrics(font)
                    .with_style(false, false, link_hovered),
                );
            } else {
                scene.push_finite_text(
                    GlyphRun::new(
                        summary_text,
                        Point::new(summary_rect.min_x(), sum_y),
                        summary_rect,
                        sum_color,
                        sum_font_size,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        // 8. Scrollable Result Rows (clipped to results_rect)
        if layout.results_rect.is_finite_positive() {
            scene.push_clip(layout.results_rect);

            let replace_preview = if self.is_replace_expanded && !self.replace_text.is_empty() {
                Some((self.replace_text.as_str(), self.preserve_case))
            } else {
                None
            };

            for entry in &layout.visible_rows {
                let row_rect = entry.rect;
                let is_selected = self.selected_item == Some(entry.row_index);
                let is_hovered = self.hovered_row == Some(entry.row_index);

                if is_selected {
                    scene.push_finite_quad(
                        Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                    );
                } else if is_hovered {
                    scene.push_finite_quad(Quad::new(row_rect).with_background(theme.list_hover_bg));
                }

                // Right-edge action buttons (per-file / per-match replace + dismiss)
                let mut right_limit = row_rect.max_x() - 6.0;
                if let Some(dismiss_r) = entry.dismiss_btn {
                    let is_btn_hov = matches!(
                        hovered,
                        Some(
                            SearchClickTarget::DismissFileButton(_)
                                | SearchClickTarget::DismissMatchButton { .. }
                        )
                    ) && is_hovered;
                    draw_icon_button(
                        scene,
                        "close",
                        dismiss_r,
                        is_btn_hov,
                        false,
                        true,
                        theme,
                        font,
                    );
                    right_limit = dismiss_r.min_x() - 2.0;
                }
                if let Some(rep_r) = entry.replace_btn {
                    let is_btn_hov = matches!(
                        hovered,
                        Some(
                            SearchClickTarget::ReplaceFileButton(_)
                                | SearchClickTarget::ReplaceMatchButton { .. }
                        )
                    ) && is_hovered;
                    draw_icon_button(
                        scene,
                        "replace",
                        rep_r,
                        is_btn_hov,
                        false,
                        true,
                        theme,
                        font,
                    );
                    right_limit = rep_r.min_x() - 4.0;
                }

                let text_y = row_rect.min_y()
                    + ((row_rect.height() - font.line_height) * 0.5).max(0.0);

                match &entry.row {
                    SearchRow::FolderHeader {
                        label,
                        depth,
                        is_collapsed,
                        ..
                    } => {
                        let indent = 8.0 + *depth as f32 * 12.0;
                        let chev_rect =
                            Rect::from_xywh(row_rect.min_x() + indent, row_rect.min_y(), 16.0, ROW_HEIGHT);
                        draw_codicon(
                            scene,
                            if *is_collapsed {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            },
                            chev_rect,
                            theme.sidebar_fg,
                            font,
                            0.95,
                        );
                        let folder_rect = Rect::from_xywh(
                            chev_rect.max_x() + 2.0,
                            row_rect.min_y(),
                            16.0,
                            ROW_HEIGHT,
                        );
                        draw_codicon(
                            scene,
                            if *is_collapsed {
                                "folder"
                            } else {
                                "folder-opened"
                            },
                            folder_rect,
                            theme.sidebar_fg,
                            font,
                            0.95,
                        );
                        let lbl_x = folder_rect.max_x() + 4.0;
                        let lbl_w = (right_limit - lbl_x).max(0.0);
                        if lbl_w > 4.0 {
                            let lbl_size = font.font_size * 0.9;
                            let truncated = font.truncate_text_to_width(label, lbl_w, lbl_size);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    truncated,
                                    Point::new(lbl_x, text_y),
                                    Rect::from_xywh(lbl_x, row_rect.min_y(), lbl_w, ROW_HEIGHT),
                                    if is_selected {
                                        theme.chrome.list_selection_fg
                                    } else {
                                        theme.sidebar_fg
                                    },
                                    lbl_size,
                                )
                                .with_font_metrics(font),
                            );
                        }
                    }
                    SearchRow::FileHeader {
                        relative_path,
                        match_count,
                        depth,
                        is_collapsed,
                        ..
                    } => {
                        // Right-aligned match count pill badge
                        let badge_used = render_count_badge(
                            scene,
                            *match_count,
                            right_limit,
                            row_rect,
                            theme,
                            font,
                        );
                        let label_right = (right_limit - badge_used).max(row_rect.min_x());

                        let indent = 8.0 + *depth as f32 * 12.0;
                        let chev_rect =
                            Rect::from_xywh(row_rect.min_x() + indent, row_rect.min_y(), 16.0, ROW_HEIGHT);
                        draw_codicon(
                            scene,
                            if *is_collapsed {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            },
                            chev_rect,
                            theme.sidebar_fg,
                            font,
                            0.95,
                        );

                        let (file_name, parent_dir) = split_file_and_parent(relative_path);
                        let icon_x = chev_rect.max_x() + 2.0;
                        let icon_advance = self.file_icons.push(
                            scene,
                            &file_name,
                            Point::new(icon_x, row_rect.min_y()),
                            ROW_HEIGHT,
                            font.font_size,
                            theme.sidebar_fg,
                        );

                        let name_x = icon_x + icon_advance;
                        let avail_w = (label_right - name_x).max(0.0);
                        if avail_w > 4.0 {
                            let name_size = font.font_size * 0.9;
                            let display_name = font.truncate_text_to_width(&file_name, avail_w, name_size);
                            let name_w = font.text_width_sized(&display_name, name_size);
                            let name_fg = if is_selected {
                                theme.chrome.list_selection_fg
                            } else {
                                theme.sidebar_fg
                            };
                            scene.push_finite_text(
                                GlyphRun::new(
                                    display_name,
                                    Point::new(name_x, text_y),
                                    Rect::from_xywh(name_x, row_rect.min_y(), avail_w, ROW_HEIGHT),
                                    name_fg,
                                    name_size,
                                )
                                .with_font_metrics(font),
                            );

                            // Muted parent folder path right beside filename in List mode
                            if self.view_mode == SearchViewMode::List && !parent_dir.is_empty() {
                                let dir_x = name_x + name_w + 6.0;
                                let dir_w = (label_right - dir_x).max(0.0);
                                if dir_w > 12.0 {
                                    let dir_size = font.font_size * 0.82;
                                    let display_dir =
                                        font.truncate_text_to_width(&parent_dir, dir_w, dir_size);
                                    scene.push_finite_text(
                                        GlyphRun::new(
                                            display_dir,
                                            Point::new(dir_x, text_y),
                                            Rect::from_xywh(dir_x, row_rect.min_y(), dir_w, ROW_HEIGHT),
                                            theme.chrome.description_fg,
                                            dir_size,
                                        )
                                        .with_font_metrics(font),
                                    );
                                }
                            }
                        }
                    }
                    SearchRow::MatchLine {
                        start_col,
                        end_col,
                        line_content,
                        depth,
                        ..
                    } => {
                        let text_x = row_rect.min_x() + 26.0 + *depth as f32 * 12.0;
                        let text_w = (right_limit - text_x).max(0.0);
                        let text_rect = Rect::from_xywh(text_x, row_rect.min_y(), text_w, ROW_HEIGHT);
                        render_match_line_content(
                            scene,
                            text_rect,
                            &self.query,
                            line_content,
                            *start_col,
                            *end_col,
                            replace_preview,
                            is_selected,
                            theme,
                            font,
                        );
                    }
                }
            }

            scene.pop_clip();

            // Overlay scrollbar
            theme.push_scrollbar(
                scene,
                layout.results_rect,
                layout.total_content_height,
                self.scroll_top,
            );
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let font = self.last_font.read().clone();

        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if mouse.button != MouseButton::Left {
                    return EventResult::Ignored;
                }

                let layout = compute_layout(self, bounds, &font);
                let Some(target) = layout.hit_test(mouse.position) else {
                    return EventResult::Consumed;
                };

                match target {
                    SearchClickTarget::HeaderRefresh => {
                        if !self.query.query.trim().is_empty() {
                            self.dismissed_files.clear();
                            self.dismissed_matches.clear();
                            self.pending_search_deadline = None;
                            self.last_action = Some(SearchAction::Refresh);
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::HeaderClear => {
                        self.clear();
                        self.last_action = Some(SearchAction::ClearSearch);
                        EventResult::Consumed
                    }
                    SearchClickTarget::HeaderOpenEditor | SearchClickTarget::OpenInEditorLink => {
                        self.last_action = Some(SearchAction::OpenInEditor);
                        EventResult::Consumed
                    }
                    SearchClickTarget::HeaderToggleViewMode => {
                        self.toggle_view_mode();
                        self.last_action = Some(SearchAction::ToggleViewMode);
                        EventResult::Consumed
                    }
                    SearchClickTarget::HeaderCollapseExpand => {
                        if !self.results.file_results.is_empty() {
                            if self.all_results_collapsed() {
                                self.expand_all();
                                self.last_action = Some(SearchAction::ExpandAll);
                            } else {
                                self.collapse_all();
                                self.last_action = Some(SearchAction::CollapseAll);
                            }
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::ToggleReplace => {
                        self.is_replace_expanded = !self.is_replace_expanded;
                        self.last_action = Some(SearchAction::ToggleReplace);
                        EventResult::Consumed
                    }
                    SearchClickTarget::ToggleMatchCase => {
                        self.query.match_case = !self.query.match_case;
                        self.pending_search_deadline = None;
                        self.last_action = Some(SearchAction::ToggleMatchCase);
                        EventResult::Consumed
                    }
                    SearchClickTarget::ToggleWholeWord => {
                        self.query.match_whole_word = !self.query.match_whole_word;
                        self.pending_search_deadline = None;
                        self.last_action = Some(SearchAction::ToggleWholeWord);
                        EventResult::Consumed
                    }
                    SearchClickTarget::ToggleRegex => {
                        self.query.is_regex = !self.query.is_regex;
                        self.pending_search_deadline = None;
                        self.last_action = Some(SearchAction::ToggleRegex);
                        EventResult::Consumed
                    }
                    SearchClickTarget::TogglePreserveCase => {
                        self.preserve_case = !self.preserve_case;
                        self.last_action = Some(SearchAction::TogglePreserveCase);
                        EventResult::Consumed
                    }
                    SearchClickTarget::ReplaceAllButton => {
                        if !self.query.query.trim().is_empty() {
                            let q_snap = self.query.query.clone();
                            let r_snap = self.replace_text.clone();
                            self.push_query_history(&q_snap);
                            self.push_replace_history(&r_snap);
                            self.last_action = Some(SearchAction::ExecuteReplace);
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::ToggleDetails => {
                        self.toggle_query_details();
                        EventResult::Consumed
                    }
                    SearchClickTarget::QueryInput => {
                        self.focused_input = SearchInputFocus::Query;
                        self.query_input.handle_mouse_down(
                            &self.query.query,
                            mouse,
                            layout.query_text_rect,
                            &font,
                            font.font_size * 0.9,
                        );
                        EventResult::Consumed
                    }
                    SearchClickTarget::ReplaceInput => {
                        self.focused_input = SearchInputFocus::Replace;
                        if let Some(rect) = layout.replace_text_rect {
                            self.replace_input.handle_mouse_down(
                                &self.replace_text,
                                mouse,
                                rect,
                                &font,
                                font.font_size * 0.9,
                            );
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::IncludeInput => {
                        self.focused_input = SearchInputFocus::Include;
                        if let Some(rect) = layout.include_text_rect {
                            self.include_input.handle_mouse_down(
                                &self.include_text,
                                mouse,
                                rect,
                                &font,
                                font.font_size * 0.85,
                            );
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::ExcludeInput => {
                        self.focused_input = SearchInputFocus::Exclude;
                        if let Some(rect) = layout.exclude_text_rect {
                            self.exclude_input.handle_mouse_down(
                                &self.exclude_text,
                                mouse,
                                rect,
                                &font,
                                font.font_size * 0.85,
                            );
                        }
                        EventResult::Consumed
                    }
                    SearchClickTarget::ReplaceFileButton(path) => {
                        self.last_action = Some(SearchAction::ReplaceInFile { path });
                        EventResult::Consumed
                    }
                    SearchClickTarget::DismissFileButton(path) => {
                        self.dismiss_file(&path);
                        EventResult::Consumed
                    }
                    SearchClickTarget::ReplaceMatchButton {
                        path,
                        line,
                        start_col,
                        end_col,
                    } => {
                        self.last_action = Some(SearchAction::ReplaceMatch {
                            path,
                            line,
                            start_col,
                            end_col,
                        });
                        EventResult::Consumed
                    }
                    SearchClickTarget::DismissMatchButton {
                        path,
                        line,
                        start_col,
                        end_col,
                    } => {
                        self.dismiss_match(&path, line, start_col, end_col);
                        EventResult::Consumed
                    }
                    SearchClickTarget::Row(row_idx) => {
                        let rows = self.visible_rows();
                        if let Some(row) = rows.get(row_idx) {
                            self.selected_item = Some(row_idx);
                            self.focused_input = SearchInputFocus::Results;
                            match row {
                                SearchRow::FolderHeader {
                                    folder_key,
                                    is_collapsed,
                                    ..
                                } => {
                                    if *is_collapsed {
                                        self.collapsed_folders.remove(folder_key);
                                    } else {
                                        self.collapsed_folders.insert(folder_key.clone());
                                    }
                                }
                                SearchRow::FileHeader {
                                    file_path,
                                    is_collapsed,
                                    ..
                                } => {
                                    if *is_collapsed {
                                        self.collapsed_files.remove(file_path);
                                    } else {
                                        self.collapsed_files.insert(file_path.clone());
                                    }
                                }
                                SearchRow::MatchLine {
                                    file_path,
                                    line_number,
                                    start_col,
                                    ..
                                } => {
                                    self.last_action = Some(SearchAction::OpenMatch {
                                        path: file_path.clone(),
                                        line: *line_number,
                                        col: *start_col,
                                    });
                                }
                            }
                        }
                        EventResult::Consumed
                    }
                }
            }
            InputEvent::MouseMove(mouse) => {
                let layout = compute_layout(self, bounds, &font);

                // Active text input drag selection works even if cursor exits input bounds
                if self.query_input.is_dragging() {
                    self.query_input.handle_mouse_move(
                        &self.query.query,
                        mouse.position,
                        layout.query_text_rect,
                        &font,
                        font.font_size * 0.9,
                    );
                    return EventResult::Consumed;
                }
                if self.replace_input.is_dragging() {
                    if let Some(rect) = layout.replace_text_rect {
                        self.replace_input.handle_mouse_move(
                            &self.replace_text,
                            mouse.position,
                            rect,
                            &font,
                            font.font_size * 0.9,
                        );
                    }
                    return EventResult::Consumed;
                }
                if self.include_input.is_dragging() {
                    if let Some(rect) = layout.include_text_rect {
                        self.include_input.handle_mouse_move(
                            &self.include_text,
                            mouse.position,
                            rect,
                            &font,
                            font.font_size * 0.85,
                        );
                    }
                    return EventResult::Consumed;
                }
                if self.exclude_input.is_dragging() {
                    if let Some(rect) = layout.exclude_text_rect {
                        self.exclude_input.handle_mouse_move(
                            &self.exclude_text,
                            mouse.position,
                            rect,
                            &font,
                            font.font_size * 0.85,
                        );
                    }
                    return EventResult::Consumed;
                }

                if !bounds.contains(mouse.position) {
                    self.clear_hover();
                    return EventResult::Ignored;
                }

                let target = layout.hit_test(mouse.position);
                let row = if layout.results_rect.contains(mouse.position) {
                    layout
                        .visible_rows
                        .iter()
                        .find(|e| e.rect.contains(mouse.position))
                        .map(|e| e.row_index)
                } else {
                    None
                };
                if self.hovered_target != target || self.hovered_row != row {
                    self.hovered_target = target;
                    self.hovered_row = row;
                    self.hover_revision = self.hover_revision.wrapping_add(1);
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseUp(_) => {
                let mut consumed = false;
                consumed |= self.query_input.handle_mouse_up();
                consumed |= self.replace_input.handle_mouse_up();
                consumed |= self.include_input.handle_mouse_up();
                consumed |= self.exclude_input.handle_mouse_up();
                if consumed {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) {
                    return EventResult::Ignored;
                }
                let layout = compute_layout(self, bounds, &font);
                let max_scroll =
                    (layout.total_content_height - layout.results_rect.height()).max(0.0);
                if max_scroll <= 0.0 {
                    self.scroll_top = 0.0;
                    return EventResult::Consumed;
                }
                let delta = if scroll.delta_y.is_finite() {
                    -scroll.delta_y
                } else {
                    0.0
                };
                self.scroll_top = (self.scroll_top + delta).clamp(0.0, max_scroll);
                EventResult::Consumed
            }
            InputEvent::ImePreedit { text, cursor } => {
                match self.focused_input {
                    SearchInputFocus::Query => {
                        self.query_input.handle_ime_preedit(text.clone(), *cursor);
                        EventResult::Consumed
                    }
                    SearchInputFocus::Replace => {
                        self.replace_input.handle_ime_preedit(text.clone(), *cursor);
                        EventResult::Consumed
                    }
                    SearchInputFocus::Include => {
                        self.include_input.handle_ime_preedit(text.clone(), *cursor);
                        EventResult::Consumed
                    }
                    SearchInputFocus::Exclude => {
                        self.exclude_input.handle_ime_preedit(text.clone(), *cursor);
                        EventResult::Consumed
                    }
                    SearchInputFocus::Results => EventResult::Ignored,
                }
            }
            InputEvent::ImeCommit(text) => {
                let changed = match self.focused_input {
                    SearchInputFocus::Query => {
                        let c = self.query_input.handle_ime_commit(&mut self.query.query, text);
                        if c {
                            self.schedule_debounced_search();
                        }
                        c
                    }
                    SearchInputFocus::Replace => self
                        .replace_input
                        .handle_ime_commit(&mut self.replace_text, text),
                    SearchInputFocus::Include => {
                        let c = self
                            .include_input
                            .handle_ime_commit(&mut self.include_text, text);
                        if c {
                            self.query.files_to_include = parse_glob_list(&self.include_text);
                            self.schedule_debounced_search();
                        }
                        c
                    }
                    SearchInputFocus::Exclude => {
                        let c = self
                            .exclude_input
                            .handle_ime_commit(&mut self.exclude_text, text);
                        if c {
                            self.rebuild_effective_excludes();
                            self.schedule_debounced_search();
                        }
                        c
                    }
                    SearchInputFocus::Results => return EventResult::Ignored,
                };
                let _ = changed;
                EventResult::Consumed
            }
            InputEvent::ImeDisabled => {
                self.query_input.handle_ime_disabled();
                self.replace_input.handle_ime_disabled();
                self.include_input.handle_ime_disabled();
                self.exclude_input.handle_ime_disabled();
                EventResult::Consumed
            }
            InputEvent::ImeEnabled => EventResult::Consumed,
            InputEvent::KeyDown(key) => {
                // VS Code search option shortcuts: Alt+C (case), Alt+W (word), Alt+R (regex), Alt+P (preserve case)
                if key.modifiers.alt && !key.modifiers.ctrl && !key.modifiers.meta {
                    if let KeyCode::Char(c) = key.key {
                        match c.to_ascii_lowercase() {
                            'c' => {
                                self.query.match_case = !self.query.match_case;
                                self.pending_search_deadline = None;
                                self.last_action = Some(SearchAction::ToggleMatchCase);
                                return EventResult::Consumed;
                            }
                            'w' => {
                                self.query.match_whole_word = !self.query.match_whole_word;
                                self.pending_search_deadline = None;
                                self.last_action = Some(SearchAction::ToggleWholeWord);
                                return EventResult::Consumed;
                            }
                            'r' => {
                                self.query.is_regex = !self.query.is_regex;
                                self.pending_search_deadline = None;
                                self.last_action = Some(SearchAction::ToggleRegex);
                                return EventResult::Consumed;
                            }
                            'p' => {
                                self.preserve_case = !self.preserve_case;
                                self.last_action = Some(SearchAction::TogglePreserveCase);
                                return EventResult::Consumed;
                            }
                            _ => {}
                        }
                    }
                }

                // Ctrl+Alt+Enter executes Replace All (VS Code shortcut)
                if key.key == KeyCode::Enter
                    && (key.modifiers.ctrl || key.modifiers.meta)
                    && key.modifiers.alt
                    && self.is_replace_expanded
                    && !self.query.query.trim().is_empty()
                {
                    self.last_action = Some(SearchAction::ExecuteReplace);
                    return EventResult::Consumed;
                }

                match &key.key {
                    KeyCode::Tab => {
                        self.cycle_input_focus(key.modifiers.shift);
                        return EventResult::Consumed;
                    }
                    KeyCode::Enter => match self.focused_input {
                        SearchInputFocus::Query
                        | SearchInputFocus::Include
                        | SearchInputFocus::Exclude => {
                            let q_snap = self.query.query.clone();
                            self.push_query_history(&q_snap);
                            self.pending_search_deadline = None;
                            self.dismissed_files.clear();
                            self.dismissed_matches.clear();
                            self.last_action = Some(SearchAction::ExecuteSearch);
                            return EventResult::Consumed;
                        }
                        SearchInputFocus::Replace => {
                            if !self.query.query.trim().is_empty() {
                                let q_snap = self.query.query.clone();
                                let r_snap = self.replace_text.clone();
                                self.push_query_history(&q_snap);
                                self.push_replace_history(&r_snap);
                                self.last_action = Some(SearchAction::ExecuteReplace);
                            }
                            return EventResult::Consumed;
                        }
                        SearchInputFocus::Results => {
                            if let Some(idx) = self.selected_item {
                                let rows = self.visible_rows();
                                if let Some(row) = rows.get(idx) {
                                    match row {
                                        SearchRow::MatchLine {
                                            file_path,
                                            line_number,
                                            start_col,
                                            ..
                                        } => {
                                            self.last_action = Some(SearchAction::OpenMatch {
                                                path: file_path.clone(),
                                                line: *line_number,
                                                col: *start_col,
                                            });
                                            return EventResult::Consumed;
                                        }
                                        SearchRow::FileHeader {
                                            file_path,
                                            is_collapsed,
                                            ..
                                        } => {
                                            if *is_collapsed {
                                                self.collapsed_files.remove(file_path);
                                            } else {
                                                self.collapsed_files.insert(file_path.clone());
                                            }
                                            return EventResult::Consumed;
                                        }
                                        SearchRow::FolderHeader {
                                            folder_key,
                                            is_collapsed,
                                            ..
                                        } => {
                                            if *is_collapsed {
                                                self.collapsed_folders.remove(folder_key);
                                            } else {
                                                self.collapsed_folders.insert(folder_key.clone());
                                            }
                                            return EventResult::Consumed;
                                        }
                                    }
                                }
                            }
                            return EventResult::Ignored;
                        }
                    },
                    KeyCode::ArrowDown => {
                        if self.focused_input == SearchInputFocus::Query
                            && (self.query_history_index.is_some() || key.modifiers.alt)
                            && self.cycle_query_history(false)
                        {
                            self.schedule_debounced_search();
                            return EventResult::Consumed;
                        }
                        if self.focused_input == SearchInputFocus::Replace
                            && (self.replace_history_index.is_some() || key.modifiers.alt)
                            && self.cycle_replace_history(false)
                        {
                            return EventResult::Consumed;
                        }
                        let rows = self.visible_rows();
                        if !rows.is_empty() {
                            let next = self
                                .selected_item
                                .map_or(0, |i| (i + 1).min(rows.len() - 1));
                            self.selected_item = Some(next);
                            self.focused_input = SearchInputFocus::Results;
                            self.ensure_selected_row_visible(bounds);
                            return EventResult::Consumed;
                        }
                        return EventResult::Ignored;
                    }
                    KeyCode::ArrowUp => {
                        if self.focused_input == SearchInputFocus::Query
                            && self.cycle_query_history(true)
                        {
                            self.schedule_debounced_search();
                            return EventResult::Consumed;
                        }
                        if self.focused_input == SearchInputFocus::Replace
                            && self.cycle_replace_history(true)
                        {
                            return EventResult::Consumed;
                        }
                        let rows = self.visible_rows();
                        if !rows.is_empty() {
                            match self.selected_item {
                                Some(i) if i > 0 => {
                                    self.selected_item = Some(i - 1);
                                    self.focused_input = SearchInputFocus::Results;
                                    self.ensure_selected_row_visible(bounds);
                                }
                                _ => {
                                    self.focused_input = SearchInputFocus::Query;
                                }
                            }
                            return EventResult::Consumed;
                        }
                        return EventResult::Ignored;
                    }
                    KeyCode::Escape => {
                        self.clear();
                        self.last_action = Some(SearchAction::ClearSearch);
                        return EventResult::Consumed;
                    }
                    _ => {}
                }

                // Delegate editing, selection, navigation, and clipboard shortcuts to the focused input
                let cb: &dyn ClipboardBackend = self.clipboard.as_ref();
                match self.focused_input {
                    SearchInputFocus::Query => {
                        let out =
                            self.query_input
                                .handle_key_down(&mut self.query.query, key, Some(cb));
                        if out.changed {
                            self.query_history_index = None;
                            self.schedule_debounced_search();
                        }
                        if out.consumed {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    SearchInputFocus::Replace => {
                        let out = self.replace_input.handle_key_down(
                            &mut self.replace_text,
                            key,
                            Some(cb),
                        );
                        if out.changed {
                            self.replace_history_index = None;
                        }
                        if out.consumed {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    SearchInputFocus::Include => {
                        let out = self.include_input.handle_key_down(
                            &mut self.include_text,
                            key,
                            Some(cb),
                        );
                        if out.changed {
                            self.query.files_to_include = parse_glob_list(&self.include_text);
                            self.schedule_debounced_search();
                        }
                        if out.consumed {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    SearchInputFocus::Exclude => {
                        let out = self.exclude_input.handle_key_down(
                            &mut self.exclude_text,
                            key,
                            Some(cb),
                        );
                        if out.changed {
                            self.rebuild_effective_excludes();
                            self.schedule_debounced_search();
                        }
                        if out.consumed {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    SearchInputFocus::Results => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, MouseMoveEvent, ScrollEvent};

    fn ctrl_mod() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Modifiers::none()
        }
    }

    fn shift_mod() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::none()
        }
    }

    /// Hand-test notes N5: VS Code's wording, singular and plural.
    #[test]
    fn replace_all_confirmation_wording() {
        assert_eq!(
            replace_all_confirmation_message(2, 1, "done"),
            "Replace 2 occurrences across 1 file with 'done'?"
        );
        assert_eq!(
            replace_all_confirmation_message(1, 1, "x"),
            "Replace 1 occurrence across 1 file with 'x'?"
        );
        assert_eq!(
            replace_all_confirmation_message(1, 2, "x"),
            "Replace 1 occurrence across 2 files with 'x'?"
        );
        assert_eq!(
            replace_all_confirmation_message(5, 3, ""),
            "Replace 5 occurrences across 3 files?"
        );
    }

    /// Hand-test notes N5: Replace All asks first; Cancel leaves the files alone.
    #[test]
    fn replace_all_asks_first_and_cancel_changes_nothing() {
        use crate::notifications::NotificationUiAction;
        use crate::window::WorkbenchWindow;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "zqword and zqword\n").unwrap();
        let mut window = WorkbenchWindow::default();
        window.open_workspace(dir.path());
        window.view.search_view.set_query("zqword");
        window.view.search_view.set_replace_text("done");
        window.handle_search_action(&SearchAction::ExecuteReplace);
        let dialog = window
            .view
            .notifications
            .notifications()
            .into_iter()
            .find(|n| n.id == REPLACE_ALL_CONFIRM_ID)
            .expect("confirmation dialog");
        assert_eq!(
            dialog.message,
            "Replace 2 occurrences across 1 file with 'done'?"
        );
        assert!(window.view.notifications.has_modal());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "zqword and zqword\n");

        window.handle_notification_action(NotificationUiAction::SelectAction {
            id: REPLACE_ALL_CONFIRM_ID.to_string(),
            action_title: "Cancel".to_string(),
        });
        assert!(!window.view.notifications.has_modal());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "zqword and zqword\n");

        window.handle_search_action(&SearchAction::ExecuteReplace);
        window.handle_notification_action(NotificationUiAction::Dismiss {
            id: REPLACE_ALL_CONFIRM_ID.to_string(),
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "zqword and zqword\n");

        window.handle_search_action(&SearchAction::ExecuteReplace);
        window.handle_notification_action(NotificationUiAction::SelectAction {
            id: REPLACE_ALL_CONFIRM_ID.to_string(),
            action_title: REPLACE_ALL_CONFIRM_BUTTON.to_string(),
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "done and done\n");
    }

    #[test]
    fn test_search_view_rendering_and_interaction() {
        let mut view = SearchView::new();
        view.set_query("calculate");
        view.query.match_case = true;

        view.results = SearchResults {
            file_results: vec![FileSearchResult {
                folder_name: "Core".to_string(),
                folder_path: PathBuf::from("/workspace/core"),
                file_path: PathBuf::from("/workspace/core/math.rs"),
                relative_path: PathBuf::from("src/math.rs"),
                matches: vec![TextSearchMatch::single_line(
                    15,
                    4,
                    13,
                    "    calculate_sum();",
                )],
            }],
            total_matches: 1,
        };

        let rows = view.visible_rows();
        assert_eq!(rows.len(), 2); // 1 header + 1 match line

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Search"));
        assert!(scene.contains_text("calculate"));
        // Proper singular summary + Open in editor link + separated filename & muted parent dir
        assert!(scene.contains_text("1 result in 1 file"));
        assert!(scene.contains_text("Open in editor"));
        assert!(scene.contains_text("math.rs"));
        assert!(scene.contains_text("src"));
        // Proper codicon chevrons (no literal ASCII "v " prefix)
        assert!(!scene.contains_text("v src"));

        // Click match line (row 1) using layout coordinates
        let layout = compute_layout(&view, bounds, &font);
        let match_row = &layout.visible_rows[1];
        let click_pt = Point::new(
            match_row.rect.min_x() + 50.0,
            match_row.rect.min_y() + ROW_HEIGHT * 0.5,
        );
        let click_ev = InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);

        assert_eq!(
            view.last_action,
            Some(SearchAction::OpenMatch {
                path: PathBuf::from("/workspace/core/math.rs"),
                line: 15,
                col: 4,
            })
        );
    }

    #[test]
    fn test_search_view_invalid_regex_error_and_replace() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_sview_m3_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let file = temp_dir.join("main.rs");
        std::fs::write(&file, "let value_1 = 10;\n").unwrap();
        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];

        let mut view = SearchView::new();
        view.set_query("[bad_regex");
        view.query.is_regex = true;
        view.execute_search(&folders);
        assert!(view.last_error.is_some());
        assert_eq!(view.results.total_matches, 0);

        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 260.0, 400.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene.contains_text("Invalid search pattern"));

        view.set_query(r"value_(\d+)");
        view.replace_text = "item_$1".to_string();
        let rep = view.execute_replace(&folders).unwrap();
        assert_eq!(rep.files_modified, 1);
        assert_eq!(rep.total_replacements, 1);
        assert!(view.last_error.is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "let item_1 = 10;\n");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_search_header_buttons_tree_list_and_collapse_expand() {
        let mut view = SearchView::new();
        view.set_query("ESP32-CAM");
        view.results = SearchResults {
            file_results: vec![
                FileSearchResult {
                    folder_name: "proj".to_string(),
                    folder_path: PathBuf::from("/proj"),
                    file_path: PathBuf::from("/proj/sketch_nov1a/sketch_nov1a.ino"),
                    relative_path: PathBuf::from("sketch_nov1a/sketch_nov1a.ino"),
                    matches: vec![
                        TextSearchMatch::single_line(
                            2,
                            2,
                            11,
                            "* ESP32-CAM Single-File IP Camera",
                        ),
                        TextSearchMatch::single_line(
                            3,
                            27,
                            36,
                            "* * This sketch turns your ESP32-CAM into...",
                        ),
                    ],
                },
                FileSearchResult {
                    folder_name: "proj".to_string(),
                    folder_path: PathBuf::from("/proj"),
                    file_path: PathBuf::from("/proj/docs/readme.md"),
                    relative_path: PathBuf::from("docs/readme.md"),
                    matches: vec![TextSearchMatch::single_line(1, 0, 9, "ESP32-CAM guide")],
                },
            ],
            total_matches: 3,
        };

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 500.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("3 results in 2 files"));

        let layout = compute_layout(&view, bounds, &font);

        // 1. Refresh button
        let res = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(layout.refresh_rect.min_x() + 4.0, layout.refresh_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.last_action.take(), Some(SearchAction::Refresh));

        // 2. Open in Editor header button
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout.open_editor_rect.min_x() + 4.0,
                    layout.open_editor_rect.min_y() + 4.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.last_action.take(), Some(SearchAction::OpenInEditor));

        // 3. View as Tree toggle
        assert_eq!(view.view_mode, SearchViewMode::List);
        assert_eq!(view.visible_rows().len(), 5); // 2 files + 3 matches
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout.view_mode_rect.min_x() + 4.0,
                    layout.view_mode_rect.min_y() + 4.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.view_mode, SearchViewMode::Tree);
        assert_eq!(view.last_action.take(), Some(SearchAction::ToggleViewMode));
        // Tree adds 2 folder headers (`docs`, `sketch_nov1a`) -> 7 rows
        assert_eq!(view.visible_rows().len(), 7);
        assert!(matches!(view.visible_rows()[0], SearchRow::FolderHeader { .. }));

        // 4. Collapse All -> Expand All toggle
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout.collapse_toggle_rect.min_x() + 4.0,
                    layout.collapse_toggle_rect.min_y() + 4.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.last_action.take(), Some(SearchAction::CollapseAll));
        assert!(view.all_results_collapsed());
        assert_eq!(view.visible_rows().len(), 2); // only top-level collapsed folders

        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout.collapse_toggle_rect.min_x() + 4.0,
                    layout.collapse_toggle_rect.min_y() + 4.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.last_action.take(), Some(SearchAction::ExpandAll));
        assert!(!view.all_results_collapsed());
        assert_eq!(view.visible_rows().len(), 7);

        // 5. Clear Search Results button
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(layout.clear_rect.min_x() + 4.0, layout.clear_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.last_action.take(), Some(SearchAction::ClearSearch));
        assert!(view.query.query.is_empty());
        assert_eq!(view.results.total_matches, 0);
    }

    #[test]
    fn test_search_replace_ui_details_selection_clipboard_and_debounce() {
        let cb = Arc::new(InMemoryClipboardBackend::new());
        let mut view = SearchView::new();
        view.set_clipboard_backend(cb.clone());
        view.set_debounce_duration(Duration::from_millis(250));

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Paste into Query input via Ctrl+V -> schedules debounced auto-search
        cb.write_text("ESP32-CAM").unwrap();
        let ctrl_v = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl_mod()));
        assert_eq!(view.handle_event(&ctrl_v, bounds), EventResult::Consumed);
        assert_eq!(view.query.query, "ESP32-CAM");
        assert!(view.has_pending_debounced_search());

        // Debounce does not fire early, fires at deadline
        let now = Instant::now();
        assert!(!view.take_due_debounced_search(now));
        assert!(view.take_due_debounced_search(now + Duration::from_millis(300)));
        assert!(!view.has_pending_debounced_search());

        // Mouse drag selection inside Query input
        let layout = compute_layout(&view, bounds, &font);
        let start_x = layout.query_text_rect.min_x() + 1.0;
        let mid_x = layout.query_text_rect.min_x() + font.text_width_sized("ESP32", font.font_size * 0.9);
        let y = layout.query_text_rect.min_y() + 10.0;

        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(start_x, y), MouseButton::Left)),
            bounds,
        );
        assert!(view.is_dragging());
        view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(mid_x, y),
            }),
            bounds,
        );
        view.handle_event(
            &InputEvent::MouseUp(MouseEvent::new(Point::new(mid_x, y), MouseButton::Left)),
            bounds,
        );
        assert!(!view.is_dragging());
        assert_eq!(view.focused_selected_text(), "ESP32");

        // Ctrl+C copies "ESP32"
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl_mod())),
            bounds,
        );
        assert_eq!(cb.read_text().unwrap(), "ESP32");

        // Double click on "CAM" selects "CAM"
        let cam_x = layout.query_text_rect.min_x()
            + font.text_width_sized("ESP32-CA", font.font_size * 0.9);
        view.handle_event(
            &InputEvent::MouseDown(
                MouseEvent::new(Point::new(cam_x, y), MouseButton::Left).with_click_count(2),
            ),
            bounds,
        );
        assert_eq!(view.focused_selected_text(), "CAM");

        // Expand Replace row by clicking chevron
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout.replace_chevron_rect.min_x() + 6.0,
                    layout.replace_chevron_rect.min_y() + 6.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(view.is_replace_expanded);

        // Focus Replace input, paste "ESP32", toggle Preserve Case, click Replace All
        let layout_rep = compute_layout(&view, bounds, &font);
        let rep_box = layout_rep.replace_box_rect.unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(rep_box.min_x() + 6.0, rep_box.min_y() + 10.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.focused_input, SearchInputFocus::Replace);
        view.handle_event(&ctrl_v, bounds);
        assert_eq!(view.replace_text, "ESP32");

        // Shift+Home + Backspace deletes replace text
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, shift_mod())),
            bounds,
        );
        assert_eq!(view.focused_selected_text(), "ESP32");
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.replace_text, "");

        // Preserve Case toggle
        let pcase = layout_rep.preserve_case_rect.unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(pcase.min_x() + 6.0, pcase.min_y() + 6.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(view.preserve_case);
        assert_eq!(view.last_action.take(), Some(SearchAction::TogglePreserveCase));

        // Details toggle (`...`) reveals Include/Exclude inputs and parses globs
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    layout_rep.details_toggle_rect.min_x() + 6.0,
                    layout_rep.details_toggle_rect.min_y() + 6.0,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(view.is_details_expanded);
        let layout_det = compute_layout(&view, bounds, &font);
        let inc_box = layout_det.include_box_rect.unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(inc_box.min_x() + 6.0, inc_box.min_y() + 10.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.focused_input, SearchInputFocus::Include);
        cb.write_text("src/**/*.rs, *.ino").unwrap();
        view.handle_event(&ctrl_v, bounds);
        assert_eq!(view.query.files_to_include, vec!["src/**/*.rs", "*.ino"]);
        assert!(view.has_pending_debounced_search());

        // Scroll wheel over results area works without panicking
        let scroll_ev = InputEvent::ScrollWheel(ScrollEvent::new(
            Point::new(bounds.min_x() + 40.0, layout_det.results_rect.min_y() + 10.0),
            0.0,
            -40.0,
        ));
        assert_eq!(view.handle_event(&scroll_ev, bounds), EventResult::Consumed);
    }

    #[test]
    fn test_window_search_debounced_auto_search_and_background_job() {
        use crate::window::WorkbenchWindow;

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_search_debounce_win_{}",
            uuid::Uuid::new_v4()
        ));
        let sketch_dir = tmp.join("sketch_nov1a");
        std::fs::create_dir_all(&sketch_dir).unwrap();
        std::fs::write(
            sketch_dir.join("sketch_nov1a.ino"),
            concat!(
                "/*\n",
                " * ESP32-CAM Single-File IP Camera\n",
                " * * This sketch turns your ESP32-CAM into a video server\n",
                " * ESP32 Arduino > \"AI Thinker ESP32-CAM\"\n",
                " // --- ESP32-CAM (AI-THINKER) Pin Definitions ---\n",
                " String html = \"<html><head><title>ESP32-CAM</title></head>\";\n",
                " html += \"<h1>ESP32-CAM Video Stream</h1>\";\n",
                "*/\n"
            ),
        )
        .unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let mut window = WorkbenchWindow::default();
        window
            .keybindings
            .load_keybindings_json(include_str!("../../../../resources/default-keymaps/windows.json"))
            .unwrap();
        window.open_workspace(&tmp);
        window.view.search_view.set_debounce_duration(Duration::from_millis(250));

        // Open Search via Ctrl+Shift+F
        let ctrl_shift_f = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('f'),
            Modifiers {
                ctrl: true,
                shift: true,
                ..Modifiers::none()
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_shift_f, bounds), EventResult::Consumed);
        assert_eq!(window.view.layout.active_sidebar_view, "search");
        assert!(window.view.has_blinking_caret());

        // Type query without pressing Enter
        for ch in "ESP32-CAM".chars() {
            let ev = InputEvent::KeyDown(
                KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(ch.to_string()),
            );
            assert_eq!(window.dispatch_event(&ev, bounds), EventResult::Consumed);
        }
        assert_eq!(window.view.search_view.query.query, "ESP32-CAM");
        assert!(window.view.search_view.has_pending_debounced_search());
        assert_eq!(window.view.search_view.results.total_matches, 0);

        // Advance clock past debounce interval -> auto-search executes without pressing Enter!
        assert!(window.poll_search_jobs_at(Instant::now() + Duration::from_millis(300)));
        assert_eq!(window.view.search_view.results.total_matches, 6);
        assert_eq!(window.view.search_view.results.file_results.len(), 1);

        // Render and verify VS Code visual parity ("6 results in 1 file", filename + muted parent)
        let scene = window.build_scene(rustcode_platform::render::Size::new(1200.0, 800.0));
        assert!(scene.contains_text("6 results in 1 file"));
        assert!(scene.contains_text("Open in editor"));
        assert!(scene.contains_text("sketch_nov1a.ino"));
        assert!(scene.contains_text("sketch_nov1a"));
        assert!(scene.contains_text("6"));

        // Verify cancellable background worker mode completes cleanly
        window.background_search = Some(true);
        window.view.search_view.results = SearchResults::default();
        window.handle_search_action(&SearchAction::Refresh);
        assert!(window.has_pending_search_work());
        let deadline = Instant::now() + Duration::from_secs(5);
        while window.view.search_view.results.total_matches == 0 && Instant::now() < deadline {
            window.poll_search_jobs();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(window.view.search_view.results.total_matches, 6);
        assert!(!window.view.search_view.is_searching);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_search_clipboard_drag_selection_and_header_actions() {
        use crate::window::WorkbenchWindow;

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_search_clip_win_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/demo.rs"), "let ESP32_CAM = 1;\nlet ESP32_CAM_2 = 2;\n")
            .unwrap();

        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        clipboard.write_text("ESP32_CAM").unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let mut window = WorkbenchWindow::default().with_clipboard_backend(clipboard.clone());
        window.open_workspace(&tmp);

        // Open Search and paste from OS clipboard backend via Ctrl+V
        window.handle_builtin_command_effects("workbench.action.findInFiles");
        let _ = window.build_scene(rustcode_platform::render::Size::new(1200.0, 800.0));

        let ctrl_v = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl_mod()));
        assert_eq!(window.dispatch_event(&ctrl_v, bounds), EventResult::Consumed);
        assert_eq!(window.view.search_view.query.query, "ESP32_CAM");

        // Press Enter for immediate search
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        assert_eq!(window.dispatch_event(&enter, bounds), EventResult::Consumed);
        assert_eq!(window.view.search_view.results.total_matches, 2);

        // Mouse drag selection inside Search input routed through WorkbenchWindow
        let regions = window.view.compute_regions(bounds);
        let font = window.view.search_view.last_font.read().clone();
        let layout = compute_layout(&window.view.search_view, regions.sidebar, &font);
        let x0 = layout.query_text_rect.min_x() + 1.0;
        let x1 = layout.query_text_rect.min_x()
            + font.text_width_sized("ESP32", font.font_size * 0.9);
        let y = layout.query_text_rect.min_y() + 10.0;

        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(x0, y), MouseButton::Left)),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(x1, y),
            }),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::MouseUp(MouseEvent::new(Point::new(x1, y), MouseButton::Left)),
            bounds,
        );
        assert_eq!(window.view.search_view.focused_selected_text(), "ESP32");

        // Copy selected substring with Ctrl+C
        let ctrl_c = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl_mod()));
        window.dispatch_event(&ctrl_c, bounds);
        assert_eq!(clipboard.read_text().unwrap(), "ESP32");

        // Click "Open New Search Editor" header button -> opens Search Editor tab with results
        let tabs_before = window.view.editor_area.model.current_group_ref().tabs.len();
        let open_ed_pt = Point::new(
            layout.open_editor_rect.min_x() + 5.0,
            layout.open_editor_rect.min_y() + 5.0,
        );
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(open_ed_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            window.view.editor_area.model.current_group_ref().tabs.len(),
            tabs_before + 1
        );
        let editor_text = window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .text();
        assert!(editor_text.contains("# Query: ESP32_CAM"));
        assert!(editor_text.contains("# 2 results - 1 file"));

        // Click Clear header button
        let clear_pt = Point::new(
            layout.clear_rect.min_x() + 5.0,
            layout.clear_rect.min_y() + 5.0,
        );
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(clear_pt, MouseButton::Left)),
            bounds,
        );
        assert!(window.view.search_view.query.query.is_empty());
        assert_eq!(window.view.search_view.results.total_matches, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_search_replace_per_match_per_file_preserve_case_and_dirty_editor() {
        use crate::window::WorkbenchWindow;

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_search_rep_win_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let file_a = tmp.join("a.rs");
        let file_b = tmp.join("b.rs");
        let file_c = tmp.join("c.rs");

        std::fs::write(&file_a, "let Foo = 1;\nlet FOO = 2;\n").unwrap();
        std::fs::write(&file_b, "let foo = 1;\nlet Foo = 2;\n").unwrap();
        std::fs::write(&file_c, "let foo = 3;\n").unwrap();

        let mut window = WorkbenchWindow::default();
        window.open_workspace(&tmp);

        // Open a.rs (clean) and c.rs (dirty with unsaved user edits!)
        window.open_path(&file_a, false);
        window.open_path(&file_c, false);
        window
            .view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .insert_text("// unsaved header\n");
        window.view.editor_area.sync_dirty_states();
        assert!(window.view.editor_area.active_editor().unwrap().is_dirty());

        window.view.search_view.set_query("foo");
        window.view.search_view.set_replace_text("bar");
        window.view.search_view.preserve_case = true;
        window.view.search_view.is_replace_expanded = true;
        window.handle_search_action(&SearchAction::ExecuteSearch);
        assert_eq!(window.view.search_view.results.total_matches, 5);

        // 1. Per-match replace on line 2 of b.rs ("Foo" -> "Bar", leaving line 1 "foo" untouched)
        window.handle_search_action(&SearchAction::ReplaceMatch {
            path: file_b.clone(),
            line: 2,
            start_col: 4,
            end_col: 7,
        });
        assert_eq!(
            std::fs::read_to_string(&file_b).unwrap(),
            "let foo = 1;\nlet Bar = 2;\n"
        );

        // 2. Per-file replace on clean open file a.rs ("Foo" -> "Bar", "FOO" -> "BAR")
        window.handle_search_action(&SearchAction::ReplaceInFile {
            path: file_a.clone(),
        });
        assert_eq!(
            std::fs::read_to_string(&file_a).unwrap(),
            "let Bar = 1;\nlet BAR = 2;\n"
        );
        let uri_a = window
            .view
            .editor_area
            .find_open_tab_uri_for_path(&file_a)
            .unwrap();
        assert_eq!(
            window
                .view
                .editor_area
                .any_editor_for_uri(&uri_a)
                .unwrap()
                .text(),
            "let Bar = 1;\nlet BAR = 2;\n"
        );

        // 3. Replace All: updates closed b.rs on disk AND dirty c.rs in memory while preserving unsaved header!
        window.handle_search_action(&SearchAction::ExecuteReplace);
        window.handle_notification_action(crate::notifications::NotificationUiAction::SelectAction {
            id: crate::search::REPLACE_ALL_CONFIRM_ID.to_string(),
            action_title: crate::search::REPLACE_ALL_CONFIRM_BUTTON.to_string(),
        });
        assert_eq!(
            std::fs::read_to_string(&file_b).unwrap(),
            "let bar = 1;\nlet Bar = 2;\n"
        );
        let uri_c = window
            .view
            .editor_area
            .find_open_tab_uri_for_path(&file_c)
            .unwrap();
        let c_editor = window.view.editor_area.any_editor_for_uri(&uri_c).unwrap();
        assert!(c_editor.is_dirty());
        assert_eq!(c_editor.text(), "// unsaved header\nlet bar = 3;\n");
        // Disk for dirty c.rs was not clobbered before user saves
        assert_eq!(std::fs::read_to_string(&file_c).unwrap(), "let foo = 3;\n");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_replace_all_skips_out_of_workspace_and_filtered_dirty_editors() {
        use crate::window::WorkbenchWindow;

        let ws_dir = std::env::temp_dir().join(format!(
            "rustcode_search_scope_ws_{}",
            uuid::Uuid::new_v4()
        ));
        let outside_dir = std::env::temp_dir().join(format!(
            "rustcode_search_scope_out_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(ws_dir.join("src")).unwrap();
        std::fs::create_dir_all(ws_dir.join("ignored")).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let in_ws_included = ws_dir.join("src/keep.rs");
        let in_ws_excluded = ws_dir.join("ignored/skip.rs");
        let out_of_ws = outside_dir.join("external.rs");

        std::fs::write(&in_ws_included, "let foo = 1;\n").unwrap();
        std::fs::write(&in_ws_excluded, "let foo = 2;\n").unwrap();
        std::fs::write(&out_of_ws, "let foo = 3;\n").unwrap();

        let mut window = WorkbenchWindow::default();
        window.open_workspace(&ws_dir);

        // Open all 3 files and make all 3 dirty
        for p in [&in_ws_included, &in_ws_excluded, &out_of_ws] {
            window.open_path(p, false);
            window
                .view
                .editor_area
                .active_editor_mut()
                .unwrap()
                .insert_text("// dirty\n");
        }
        window.view.editor_area.sync_dirty_states();

        window.view.search_view.set_query("foo");
        window.view.search_view.set_replace_text("bar");
        window.view.search_view.set_exclude_text("ignored/**");
        window.handle_search_action(&SearchAction::ExecuteReplace);
        window.handle_notification_action(crate::notifications::NotificationUiAction::SelectAction {
            id: crate::search::REPLACE_ALL_CONFIRM_ID.to_string(),
            action_title: crate::search::REPLACE_ALL_CONFIRM_BUTTON.to_string(),
        });

        let text_of = |w: &WorkbenchWindow, p: &Path| {
            let uri = w.view.editor_area.find_open_tab_uri_for_path(p).unwrap();
            w.view
                .editor_area
                .any_editor_for_uri(&uri)
                .unwrap()
                .text()
        };

        // Only the included in-workspace dirty buffer is replaced; excluded and out-of-workspace dirty tabs stay untouched
        assert_eq!(text_of(&window, &in_ws_included), "// dirty\nlet bar = 1;\n");
        assert_eq!(text_of(&window, &in_ws_excluded), "// dirty\nlet foo = 2;\n");
        assert_eq!(text_of(&window, &out_of_ws), "// dirty\nlet foo = 3;\n");
        assert_eq!(std::fs::read_to_string(&in_ws_included).unwrap(), "let foo = 1;\n");

        let _ = std::fs::remove_dir_all(&ws_dir);
        let _ = std::fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn test_search_hover_clears_on_sidebar_exit_and_arrow_up_row0_and_view_search_focus() {
        use crate::window::WorkbenchWindow;

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let mut window = WorkbenchWindow::default();
        window.view.search_view.set_query("hello");
        window.view.search_view.results = SearchResults {
            file_results: vec![FileSearchResult {
                folder_name: "ws".to_string(),
                folder_path: PathBuf::from("/ws"),
                file_path: PathBuf::from("/ws/a.rs"),
                relative_path: PathBuf::from("a.rs"),
                matches: vec![TextSearchMatch::single_line(1, 0, 5, "hello world")],
            }],
            total_matches: 1,
        };

        // 1. workbench.view.search focuses Query and selects all existing text
        window.view.search_view.focused_input = SearchInputFocus::Results;
        window.handle_builtin_command_effects("workbench.view.search");
        assert_eq!(window.view.search_view.focused_input, SearchInputFocus::Query);
        assert_eq!(window.view.search_view.focused_selected_text(), "hello");

        // 2. Hovering header Refresh button sets has_hover(), moving cursor outside sidebar clears it
        let _ = window.build_scene(rustcode_platform::render::Size::new(1200.0, 800.0));
        let regions = window.view.compute_regions(bounds);
        let font = window.view.search_view.last_font.read().clone();
        let layout = compute_layout(&window.view.search_view, regions.sidebar, &font);

        window.dispatch_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(
                    layout.refresh_rect.min_x() + 5.0,
                    layout.refresh_rect.min_y() + 5.0,
                ),
            }),
            bounds,
        );
        assert!(window.view.search_view.has_hover());
        assert!(window.view.search_view.hovered_row.is_none());

        window.dispatch_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(regions.editor_area.min_x() + 50.0, 100.0),
            }),
            bounds,
        );
        assert!(!window.view.search_view.has_hover());

        // 3. ArrowUp from row 1 lands on row 0 in Results focus so Enter collapses/expands row 0;
        //    a second ArrowUp at row 0 moves focus back to Query.
        window.view.search_view.selected_item = Some(1);
        window.view.search_view.focused_input = SearchInputFocus::Results;
        let up = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none()));
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));

        assert_eq!(window.dispatch_event(&up, bounds), EventResult::Consumed);
        assert_eq!(window.view.search_view.selected_item, Some(0));
        assert_eq!(window.view.search_view.focused_input, SearchInputFocus::Results);

        // Enter on row 0 collapses the file header
        assert_eq!(window.dispatch_event(&enter, bounds), EventResult::Consumed);
        assert!(window.view.search_view.collapsed_files.contains(&PathBuf::from("/ws/a.rs")));
        assert_eq!(window.view.search_view.visible_rows().len(), 1);

        // Enter again expands the file header
        assert_eq!(window.dispatch_event(&enter, bounds), EventResult::Consumed);
        assert!(!window.view.search_view.collapsed_files.contains(&PathBuf::from("/ws/a.rs")));
        assert_eq!(window.view.search_view.visible_rows().len(), 2);

        // ArrowUp while already at row 0 returns focus to Query
        assert_eq!(window.dispatch_event(&up, bounds), EventResult::Consumed);
        assert_eq!(window.view.search_view.focused_input, SearchInputFocus::Query);
    }

    #[test]
    fn test_search_view_query_replace_history_and_dismiss_match_in_replace_all() {
        let mut view = SearchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 500.0);
        let up = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none()));
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));

        // Populate query history via Enter
        view.set_query("first_query");
        view.focused_input = SearchInputFocus::Query;
        view.handle_event(&enter, bounds);
        view.set_query("second_query");
        view.handle_event(&enter, bounds);
        view.set_query("draft_query");

        // Up cycles back to second_query -> first_query; Down cycles forward -> draft_query
        assert_eq!(view.handle_event(&up, bounds), EventResult::Consumed);
        assert_eq!(view.query.query, "second_query");
        assert_eq!(view.handle_event(&up, bounds), EventResult::Consumed);
        assert_eq!(view.query.query, "first_query");
        assert_eq!(view.handle_event(&down, bounds), EventResult::Consumed);
        assert_eq!(view.query.query, "second_query");
        assert_eq!(view.handle_event(&down, bounds), EventResult::Consumed);
        assert_eq!(view.query.query, "draft_query");

        // Replace history cycling
        view.is_replace_expanded = true;
        view.focused_input = SearchInputFocus::Replace;
        view.set_replace_text("rep_one");
        view.handle_event(&enter, bounds);
        view.set_replace_text("rep_two");
        view.handle_event(&enter, bounds);
        view.set_replace_text("rep_draft");
        assert_eq!(view.handle_event(&up, bounds), EventResult::Consumed);
        assert_eq!(view.replace_text, "rep_two");
        assert_eq!(view.handle_event(&up, bounds), EventResult::Consumed);
        assert_eq!(view.replace_text, "rep_one");
        assert_eq!(view.handle_event(&down, bounds), EventResult::Consumed);
        assert_eq!(view.replace_text, "rep_two");
        assert_eq!(view.handle_event(&down, bounds), EventResult::Consumed);
        assert_eq!(view.replace_text, "rep_draft");

        // Per-match dismiss excluded from SearchView::execute_replace
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_sview_dismiss_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let f = temp_dir.join("code.rs");
        std::fs::write(&f, "token one\ntoken two\ntoken three\n").unwrap();
        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];

        view.set_query("token");
        view.set_replace_text("REPL");
        view.execute_search(&folders);
        assert_eq!(view.results.total_matches, 3);
        view.dismiss_match(&f, 2, 0, 5);
        assert_eq!(view.results.total_matches, 2);

        let res = view.execute_replace(&folders).unwrap();
        assert_eq!(res.total_replacements, 2);
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "REPL one\ntoken two\nREPL three\n"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_search_view_execute_replace_in_file_honors_dismissed_matches_and_multiline_single_replace()
    {
        let temp_dir = std::env::temp_dir().join(format!(
            "rustcode_sview_file_dismiss_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let f = temp_dir.join("mod.rs");
        std::fs::write(&f, "foo one\nfoo two\nfoo three\n").unwrap();
        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];

        let mut view = SearchView::new();
        view.set_query("foo");
        view.set_replace_text("BAR");
        view.execute_search(&folders);
        assert_eq!(view.results.total_matches, 3);

        // Dismiss the second match and invoke per-file replace: dismissed match MUST be preserved.
        view.dismiss_match(&f, 2, 0, 3);
        let outcome = view.execute_replace_in_file(&f, &folders).unwrap().unwrap();
        assert_eq!(outcome.replacements, 2);
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "BAR one\nfoo two\nBAR three\n"
        );

        // Single-match replace on a multiline query via SearchView::execute_replace_match.
        let ml_file = temp_dir.join("multi.rs");
        std::fs::write(&ml_file, "start\nend\nmid\nstart\nend\n").unwrap();
        view.set_query("start\nend");
        view.set_replace_text("DONE");
        view.execute_search(&folders);
        let ml_matches = &view
            .results
            .file_results
            .iter()
            .find(|fr| rustcode_platform::paths_equivalent(&fr.file_path, &ml_file))
            .expect("multiline file match")
            .matches;
        assert_eq!(ml_matches.len(), 2);
        let m0 = ml_matches[0].clone();
        let single_out = view
            .execute_replace_match(&ml_file, m0.line_number, m0.start_col, m0.end_col, &folders)
            .unwrap()
            .expect("expected single multiline match to be replaced");
        assert_eq!(single_out.replacements, 1);
        assert_eq!(
            std::fs::read_to_string(&ml_file).unwrap(),
            "DONE\nmid\nstart\nend\n"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
