//! Layout geometry, hit-test targets, tree projection, snippet windowing, and rendering helpers
//! for the Search sidebar view.

use crate::search::engine::{preview_replacement_for_match, FileSearchResult, SearchQuery};
use crate::search::{SearchRow, SearchView, SearchViewMode};
use rustcode_platform::render::{
    push_label_glyph_runs, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene,
    WorkbenchThemeStyles,
};
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

pub(crate) const HEADER_HEIGHT: f32 = 28.0;
pub(crate) const INPUT_HEIGHT: f32 = 26.0;
pub(crate) const DETAILS_INPUT_HEIGHT: f32 = 24.0;
pub(crate) const ROW_HEIGHT: f32 = 22.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SearchClickTarget {
    HeaderRefresh,
    HeaderClear,
    HeaderOpenEditor,
    HeaderToggleViewMode,
    HeaderCollapseExpand,
    ToggleReplace,
    QueryInput,
    ToggleMatchCase,
    ToggleWholeWord,
    ToggleRegex,
    ReplaceInput,
    TogglePreserveCase,
    ReplaceAllButton,
    ToggleDetails,
    IncludeInput,
    ExcludeInput,
    OpenInEditorLink,
    Row(usize),
    ReplaceFileButton(PathBuf),
    DismissFileButton(PathBuf),
    ReplaceMatchButton {
        path: PathBuf,
        line: usize,
        start_col: usize,
        end_col: usize,
    },
    DismissMatchButton {
        path: PathBuf,
        line: usize,
        start_col: usize,
        end_col: usize,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct VisibleRowEntry {
    pub row_index: usize,
    pub row: SearchRow,
    pub rect: Rect,
    pub replace_btn: Option<Rect>,
    pub dismiss_btn: Option<Rect>,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchLayout {
    pub header_rect: Rect,
    pub header_title_rect: Rect,
    pub refresh_rect: Rect,
    pub clear_rect: Rect,
    pub open_editor_rect: Rect,
    pub view_mode_rect: Rect,
    pub collapse_toggle_rect: Rect,
    pub replace_chevron_rect: Rect,
    pub query_box_rect: Rect,
    pub query_text_rect: Rect,
    pub match_case_rect: Rect,
    pub whole_word_rect: Rect,
    pub regex_rect: Rect,
    pub replace_box_rect: Option<Rect>,
    pub replace_text_rect: Option<Rect>,
    pub preserve_case_rect: Option<Rect>,
    pub replace_all_rect: Option<Rect>,
    pub details_toggle_rect: Rect,
    pub include_label_rect: Option<Rect>,
    pub include_box_rect: Option<Rect>,
    pub include_text_rect: Option<Rect>,
    pub exclude_label_rect: Option<Rect>,
    pub exclude_box_rect: Option<Rect>,
    pub exclude_text_rect: Option<Rect>,
    pub summary_rect: Option<Rect>,
    pub open_in_editor_link_rect: Option<Rect>,
    pub results_rect: Rect,
    pub total_content_height: f32,
    pub visible_rows: Vec<VisibleRowEntry>,
}

impl SearchLayout {
    pub(crate) fn empty() -> Self {
        Self {
            header_rect: Rect::zero(),
            header_title_rect: Rect::zero(),
            refresh_rect: Rect::zero(),
            clear_rect: Rect::zero(),
            open_editor_rect: Rect::zero(),
            view_mode_rect: Rect::zero(),
            collapse_toggle_rect: Rect::zero(),
            replace_chevron_rect: Rect::zero(),
            query_box_rect: Rect::zero(),
            query_text_rect: Rect::zero(),
            match_case_rect: Rect::zero(),
            whole_word_rect: Rect::zero(),
            regex_rect: Rect::zero(),
            replace_box_rect: None,
            replace_text_rect: None,
            preserve_case_rect: None,
            replace_all_rect: None,
            details_toggle_rect: Rect::zero(),
            include_label_rect: None,
            include_box_rect: None,
            include_text_rect: None,
            exclude_label_rect: None,
            exclude_box_rect: None,
            exclude_text_rect: None,
            summary_rect: None,
            open_in_editor_link_rect: None,
            results_rect: Rect::zero(),
            total_content_height: 0.0,
            visible_rows: Vec::new(),
        }
    }

    pub(crate) fn hit_test(&self, pos: Point) -> Option<SearchClickTarget> {
        // Header buttons
        if self.refresh_rect.contains(pos) {
            return Some(SearchClickTarget::HeaderRefresh);
        }
        if self.clear_rect.contains(pos) {
            return Some(SearchClickTarget::HeaderClear);
        }
        if self.open_editor_rect.contains(pos) {
            return Some(SearchClickTarget::HeaderOpenEditor);
        }
        if self.view_mode_rect.contains(pos) {
            return Some(SearchClickTarget::HeaderToggleViewMode);
        }
        if self.collapse_toggle_rect.contains(pos) {
            return Some(SearchClickTarget::HeaderCollapseExpand);
        }

        // Replace chevron
        if self.replace_chevron_rect.contains(pos) {
            return Some(SearchClickTarget::ToggleReplace);
        }

        // Query inline chips (check before query input box)
        if self.match_case_rect.contains(pos) {
            return Some(SearchClickTarget::ToggleMatchCase);
        }
        if self.whole_word_rect.contains(pos) {
            return Some(SearchClickTarget::ToggleWholeWord);
        }
        if self.regex_rect.contains(pos) {
            return Some(SearchClickTarget::ToggleRegex);
        }
        if self.query_box_rect.contains(pos) {
            return Some(SearchClickTarget::QueryInput);
        }

        // Replace row
        if self.preserve_case_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::TogglePreserveCase);
        }
        if self.replace_all_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::ReplaceAllButton);
        }
        if self.replace_box_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::ReplaceInput);
        }

        // Details toggle & inputs
        if self.details_toggle_rect.contains(pos) {
            return Some(SearchClickTarget::ToggleDetails);
        }
        if self.include_box_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::IncludeInput);
        }
        if self.exclude_box_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::ExcludeInput);
        }

        // Summary "Open in editor" link
        if self.open_in_editor_link_rect.is_some_and(|r| r.contains(pos)) {
            return Some(SearchClickTarget::OpenInEditorLink);
        }

        // Results rows & per-row action buttons
        if self.results_rect.contains(pos) {
            for entry in &self.visible_rows {
                if !entry.rect.contains(pos) {
                    continue;
                }
                if entry.dismiss_btn.is_some_and(|r| r.contains(pos)) {
                    match &entry.row {
                        SearchRow::FileHeader { file_path, .. } => {
                            return Some(SearchClickTarget::DismissFileButton(file_path.clone()));
                        }
                        SearchRow::MatchLine {
                            file_path,
                            line_number,
                            start_col,
                            end_col,
                            ..
                        } => {
                            return Some(SearchClickTarget::DismissMatchButton {
                                path: file_path.clone(),
                                line: *line_number,
                                start_col: *start_col,
                                end_col: *end_col,
                            });
                        }
                        SearchRow::FolderHeader { .. } => {}
                    }
                }
                if entry.replace_btn.is_some_and(|r| r.contains(pos)) {
                    match &entry.row {
                        SearchRow::FileHeader { file_path, .. } => {
                            return Some(SearchClickTarget::ReplaceFileButton(file_path.clone()));
                        }
                        SearchRow::MatchLine {
                            file_path,
                            line_number,
                            start_col,
                            end_col,
                            ..
                        } => {
                            return Some(SearchClickTarget::ReplaceMatchButton {
                                path: file_path.clone(),
                                line: *line_number,
                                start_col: *start_col,
                                end_col: *end_col,
                            });
                        }
                        SearchRow::FolderHeader { .. } => {}
                    }
                }
                return Some(SearchClickTarget::Row(entry.row_index));
            }
        }

        None
    }
}

pub(crate) fn format_summary_text(view: &SearchView) -> Option<String> {
    if let Some(err) = &view.last_error {
        return Some(err.clone());
    }
    if view.results.total_matches > 0 {
        let m = view.results.total_matches;
        let f = view.results.file_results.len();
        let res_word = if m == 1 { "result" } else { "results" };
        let file_word = if f == 1 { "file" } else { "files" };
        return Some(format!("{m} {res_word} in {f} {file_word}"));
    }
    if view.is_searching {
        return Some("Searching...".to_string());
    }
    if !view.query.query.trim().is_empty() {
        return Some("No results found".to_string());
    }
    None
}

pub(crate) fn compute_layout(view: &SearchView, bounds: Rect, font: &FontMetrics) -> SearchLayout {
    if !bounds.is_finite_positive() {
        return SearchLayout::empty();
    }

    let mut cur_y = bounds.min_y();

    // 1. Header bar with 5 right-aligned action buttons
    let header_h = HEADER_HEIGHT.min(bounds.height());
    let header_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), header_h)
        .clamp_to_bounds(bounds);

    let btn_w = 22.0;
    let btn_h = 20.0f32.min(header_h);
    let btn_gap = 2.0;
    let btn_y = header_rect.min_y() + ((header_h - btn_h) * 0.5).max(0.0);

    let collapse_x = (header_rect.max_x() - 6.0 - btn_w).max(header_rect.min_x());
    let view_mode_x = (collapse_x - btn_gap - btn_w).max(header_rect.min_x());
    let open_editor_x = (view_mode_x - btn_gap - btn_w).max(header_rect.min_x());
    let clear_x = (open_editor_x - btn_gap - btn_w).max(header_rect.min_x());
    let refresh_x = (clear_x - btn_gap - btn_w).max(header_rect.min_x());

    let collapse_toggle_rect =
        Rect::from_xywh(collapse_x, btn_y, btn_w, btn_h).clamp_to_bounds(header_rect);
    let view_mode_rect =
        Rect::from_xywh(view_mode_x, btn_y, btn_w, btn_h).clamp_to_bounds(header_rect);
    let open_editor_rect =
        Rect::from_xywh(open_editor_x, btn_y, btn_w, btn_h).clamp_to_bounds(header_rect);
    let clear_rect = Rect::from_xywh(clear_x, btn_y, btn_w, btn_h).clamp_to_bounds(header_rect);
    let refresh_rect =
        Rect::from_xywh(refresh_x, btn_y, btn_w, btn_h).clamp_to_bounds(header_rect);

    let title_x = (header_rect.min_x() + 12.0).min(refresh_rect.min_x());
    let header_title_rect = Rect::from_xywh(
        title_x,
        header_rect.min_y(),
        (refresh_rect.min_x() - title_x - 4.0).max(0.0),
        header_h,
    )
    .clamp_to_bounds(header_rect);

    cur_y = header_rect.max_y() + 2.0;

    // 2. Inputs section: chevron left + Search row + optional Replace row
    let inputs_top = cur_y;
    let chevron_w = 18.0;
    let chevron_x = bounds.min_x() + 4.0;
    let input_x = chevron_x + chevron_w + 2.0;
    let input_right_pad = 8.0;
    let input_w = (bounds.max_x() - input_right_pad - input_x).max(0.0);

    // Query row
    let query_box_rect =
        Rect::from_xywh(input_x, cur_y, input_w, INPUT_HEIGHT).clamp_to_bounds(bounds);
    let chip_w = 20.0;
    let chip_h = 20.0;
    let chip_gap = 2.0;
    let chip_y = query_box_rect.min_y() + ((query_box_rect.height() - chip_h) * 0.5).max(0.0);

    let regex_x = (query_box_rect.max_x() - 3.0 - chip_w).max(query_box_rect.min_x());
    let word_x = (regex_x - chip_gap - chip_w).max(query_box_rect.min_x());
    let case_x = (word_x - chip_gap - chip_w).max(query_box_rect.min_x());

    let regex_rect = Rect::from_xywh(regex_x, chip_y, chip_w, chip_h).clamp_to_bounds(query_box_rect);
    let whole_word_rect =
        Rect::from_xywh(word_x, chip_y, chip_w, chip_h).clamp_to_bounds(query_box_rect);
    let match_case_rect =
        Rect::from_xywh(case_x, chip_y, chip_w, chip_h).clamp_to_bounds(query_box_rect);

    let query_text_x = query_box_rect.min_x() + 6.0;
    let query_text_w = (match_case_rect.min_x() - 4.0 - query_text_x).max(0.0);
    let query_text_rect = Rect::from_xywh(
        query_text_x,
        query_box_rect.min_y() + 1.0,
        query_text_w,
        (query_box_rect.height() - 2.0).max(0.0),
    )
    .clamp_to_bounds(query_box_rect);

    cur_y = query_box_rect.max_y();

    // Optional Replace row
    let mut replace_box_rect = None;
    let mut replace_text_rect = None;
    let mut preserve_case_rect = None;
    let mut replace_all_rect = None;

    if view.is_replace_expanded {
        cur_y += 4.0;
        let replace_all_w = 24.0;
        let replace_all_gap = 4.0;
        let rep_box_w = (input_w - replace_all_w - replace_all_gap).max(0.0);
        let rep_box =
            Rect::from_xywh(input_x, cur_y, rep_box_w, INPUT_HEIGHT).clamp_to_bounds(bounds);

        let pcase_x = (rep_box.max_x() - 3.0 - chip_w).max(rep_box.min_x());
        let pcase_y = rep_box.min_y() + ((rep_box.height() - chip_h) * 0.5).max(0.0);
        let pcase = Rect::from_xywh(pcase_x, pcase_y, chip_w, chip_h).clamp_to_bounds(rep_box);

        let rep_text_x = rep_box.min_x() + 6.0;
        let rep_text_w = (pcase.min_x() - 4.0 - rep_text_x).max(0.0);
        let rep_text = Rect::from_xywh(
            rep_text_x,
            rep_box.min_y() + 1.0,
            rep_text_w,
            (rep_box.height() - 2.0).max(0.0),
        )
        .clamp_to_bounds(rep_box);

        let rep_all_h = 24.0f32.min(INPUT_HEIGHT);
        let rep_all_y = cur_y + ((INPUT_HEIGHT - rep_all_h) * 0.5).max(0.0);
        let rep_all = Rect::from_xywh(
            (input_x + input_w - replace_all_w).max(rep_box.max_x()),
            rep_all_y,
            replace_all_w,
            rep_all_h,
        )
        .clamp_to_bounds(bounds);

        replace_box_rect = Some(rep_box);
        replace_text_rect = Some(rep_text);
        preserve_case_rect = Some(pcase);
        replace_all_rect = Some(rep_all);
        cur_y = rep_box.max_y();
    }

    let replace_chevron_rect = Rect::from_xywh(
        chevron_x,
        inputs_top,
        chevron_w,
        (cur_y - inputs_top).max(INPUT_HEIGHT),
    )
    .clamp_to_bounds(bounds);

    // 3. Toggle Search Details (`...`) button row
    cur_y += 2.0;
    let details_btn_w = 22.0;
    let details_btn_h = 16.0;
    let details_toggle_rect = Rect::from_xywh(
        (bounds.max_x() - input_right_pad - details_btn_w).max(bounds.min_x()),
        cur_y,
        details_btn_w,
        details_btn_h,
    )
    .clamp_to_bounds(bounds);
    cur_y = details_toggle_rect.max_y() + 2.0;

    // 4. Optional Files to Include / Exclude inputs
    let mut include_label_rect = None;
    let mut include_box_rect = None;
    let mut include_text_rect = None;
    let mut exclude_label_rect = None;
    let mut exclude_box_rect = None;
    let mut exclude_text_rect = None;

    if view.is_details_expanded {
        let details_x = input_x;
        let details_w = input_w;
        let label_h = 16.0;

        let inc_lbl = Rect::from_xywh(details_x, cur_y, details_w, label_h).clamp_to_bounds(bounds);
        cur_y = inc_lbl.max_y() + 1.0;
        let inc_box = Rect::from_xywh(details_x, cur_y, details_w, DETAILS_INPUT_HEIGHT)
            .clamp_to_bounds(bounds);
        let inc_txt = Rect::from_xywh(
            inc_box.min_x() + 6.0,
            inc_box.min_y() + 1.0,
            (inc_box.width() - 12.0).max(0.0),
            (inc_box.height() - 2.0).max(0.0),
        )
        .clamp_to_bounds(inc_box);
        cur_y = inc_box.max_y() + 4.0;

        let exc_lbl = Rect::from_xywh(details_x, cur_y, details_w, label_h).clamp_to_bounds(bounds);
        cur_y = exc_lbl.max_y() + 1.0;
        let exc_box = Rect::from_xywh(details_x, cur_y, details_w, DETAILS_INPUT_HEIGHT)
            .clamp_to_bounds(bounds);
        let exc_txt = Rect::from_xywh(
            exc_box.min_x() + 6.0,
            exc_box.min_y() + 1.0,
            (exc_box.width() - 12.0).max(0.0),
            (exc_box.height() - 2.0).max(0.0),
        )
        .clamp_to_bounds(exc_box);
        cur_y = exc_box.max_y() + 4.0;

        include_label_rect = Some(inc_lbl);
        include_box_rect = Some(inc_box);
        include_text_rect = Some(inc_txt);
        exclude_label_rect = Some(exc_lbl);
        exclude_box_rect = Some(exc_box);
        exclude_text_rect = Some(exc_txt);
    }

    // 5. Summary / Error row (+ "- Open in editor" clickable link)
    let mut summary_rect = None;
    let mut open_in_editor_link_rect = None;

    if let Some(summary) = format_summary_text(view) {
        let sum_h = 20.0;
        let sum_x = bounds.min_x() + 12.0;
        let sum_w = (bounds.max_x() - 8.0 - sum_x).max(0.0);
        let sr = Rect::from_xywh(sum_x, cur_y, sum_w, sum_h).clamp_to_bounds(bounds);
        if view.last_error.is_none() && view.results.total_matches > 0 {
            let sum_font_size = font.font_size * 0.85;
            let prefix_w = font.text_width_sized(&format!("{summary} - "), sum_font_size);
            let link_w = font.text_width_sized("Open in editor", sum_font_size);
            let link_x = sum_x + prefix_w;
            if link_x + 12.0 < sr.max_x() {
                open_in_editor_link_rect = Some(
                    Rect::from_xywh(link_x, sr.min_y(), link_w.min(sr.max_x() - link_x), sum_h)
                        .clamp_to_bounds(sr),
                );
            }
        }
        summary_rect = Some(sr);
        cur_y = sr.max_y() + 2.0;
    }

    // 6. Scrollable results viewport
    let results_rect = Rect::from_xywh(
        bounds.min_x(),
        cur_y,
        bounds.width(),
        (bounds.max_y() - cur_y).max(0.0),
    )
    .clamp_to_bounds(bounds);

    let rows = view.visible_rows();
    let total_content_height = rows.len() as f32 * ROW_HEIGHT;
    let max_scroll = (total_content_height - results_rect.height()).max(0.0);
    let scroll_top = view.scroll_top.clamp(0.0, max_scroll);

    let mut visible_rows = Vec::new();
    let action_btn_w = 18.0;
    let action_btn_h = 18.0;
    let action_gap = 2.0;

    for (idx, row) in rows.into_iter().enumerate() {
        let row_y = results_rect.min_y() + idx as f32 * ROW_HEIGHT - scroll_top;
        if row_y + ROW_HEIGHT <= results_rect.min_y() {
            continue;
        }
        if row_y >= results_rect.max_y() {
            break;
        }
        let row_rect = Rect::from_xywh(results_rect.min_x(), row_y, results_rect.width(), ROW_HEIGHT);
        let is_hovered = view.hovered_row == Some(idx);
        let is_selected = view.selected_item == Some(idx);
        let show_actions = is_hovered || is_selected;

        let (replace_btn, dismiss_btn) = match &row {
            SearchRow::FileHeader { .. } | SearchRow::MatchLine { .. } if show_actions => {
                let btn_y = row_rect.min_y() + ((ROW_HEIGHT - action_btn_h) * 0.5).max(0.0);
                let dismiss_x = (row_rect.max_x() - 6.0 - action_btn_w).max(row_rect.min_x());
                let dismiss_r = Rect::from_xywh(dismiss_x, btn_y, action_btn_w, action_btn_h);
                let replace_r = if view.is_replace_expanded {
                    let rep_x = (dismiss_x - action_gap - action_btn_w).max(row_rect.min_x());
                    Some(Rect::from_xywh(rep_x, btn_y, action_btn_w, action_btn_h))
                } else {
                    None
                };
                (replace_r, Some(dismiss_r))
            }
            _ => (None, None),
        };

        visible_rows.push(VisibleRowEntry {
            row_index: idx,
            row,
            rect: row_rect,
            replace_btn,
            dismiss_btn,
        });
    }

    SearchLayout {
        header_rect,
        header_title_rect,
        refresh_rect,
        clear_rect,
        open_editor_rect,
        view_mode_rect,
        collapse_toggle_rect,
        replace_chevron_rect,
        query_box_rect,
        query_text_rect,
        match_case_rect,
        whole_word_rect,
        regex_rect,
        replace_box_rect,
        replace_text_rect,
        preserve_case_rect,
        replace_all_rect,
        details_toggle_rect,
        include_label_rect,
        include_box_rect,
        include_text_rect,
        exclude_label_rect,
        exclude_box_rect,
        exclude_text_rect,
        summary_rect,
        open_in_editor_link_rect,
        results_rect,
        total_content_height,
        visible_rows,
    }
}

/// Build the flat visible rows for either List or Tree view mode.
pub(crate) fn build_visible_rows(
    file_results: &[FileSearchResult],
    view_mode: SearchViewMode,
    collapsed_files: &HashSet<PathBuf>,
    collapsed_folders: &HashSet<PathBuf>,
) -> Vec<SearchRow> {
    match view_mode {
        SearchViewMode::List => {
            let mut rows = Vec::new();
            for file_res in file_results {
                let is_collapsed = collapsed_files.contains(&file_res.file_path);
                rows.push(SearchRow::FileHeader {
                    file_path: file_res.file_path.clone(),
                    relative_path: file_res.relative_path.clone(),
                    folder_name: file_res.folder_name.clone(),
                    match_count: file_res.matches.len(),
                    depth: 0,
                    is_collapsed,
                });
                if !is_collapsed {
                    for m in &file_res.matches {
                        rows.push(SearchRow::MatchLine {
                            file_path: file_res.file_path.clone(),
                            line_number: m.line_number,
                            start_col: m.start_col,
                            end_col: m.end_col,
                            line_content: m.line_content.clone(),
                            depth: 0,
                        });
                    }
                }
            }
            rows
        }
        SearchViewMode::Tree => {
            let mut root = TreeNode::default();
            for (idx, file_res) in file_results.iter().enumerate() {
                let parent_parts = parent_dir_components(&file_res.relative_path);
                let mut cur = &mut root;
                let mut accum = PathBuf::new();
                for part in parent_parts {
                    accum.push(&part);
                    let next_key = accum.clone();
                    cur = cur.dirs.entry(part).or_insert_with(|| TreeNode {
                        folder_key: next_key,
                        ..Default::default()
                    });
                }
                cur.files.push(idx);
            }

            let mut rows = Vec::new();
            emit_tree_node(
                &root,
                0,
                file_results,
                collapsed_files,
                collapsed_folders,
                &mut rows,
            );
            rows
        }
    }
}

#[derive(Default)]
struct TreeNode {
    folder_key: PathBuf,
    dirs: BTreeMap<String, TreeNode>,
    files: Vec<usize>,
}

fn emit_tree_node(
    node: &TreeNode,
    depth: usize,
    file_results: &[FileSearchResult],
    collapsed_files: &HashSet<PathBuf>,
    collapsed_folders: &HashSet<PathBuf>,
    rows: &mut Vec<SearchRow>,
) {
    for (name, child) in &node.dirs {
        // Compact single-child directory chains (e.g. `src/search`) like VS Code.
        let mut label = name.clone();
        let mut target = child;
        while target.files.is_empty() && target.dirs.len() == 1 {
            let (next_name, next_node) = target.dirs.iter().next().unwrap();
            label.push('/');
            label.push_str(next_name);
            target = next_node;
        }
        let is_collapsed = collapsed_folders.contains(&target.folder_key);
        rows.push(SearchRow::FolderHeader {
            folder_key: target.folder_key.clone(),
            label,
            depth,
            is_collapsed,
        });
        if !is_collapsed {
            emit_tree_node(
                target,
                depth + 1,
                file_results,
                collapsed_files,
                collapsed_folders,
                rows,
            );
        }
    }

    for &file_idx in &node.files {
        let file_res = &file_results[file_idx];
        let is_collapsed = collapsed_files.contains(&file_res.file_path);
        rows.push(SearchRow::FileHeader {
            file_path: file_res.file_path.clone(),
            relative_path: file_res.relative_path.clone(),
            folder_name: file_res.folder_name.clone(),
            match_count: file_res.matches.len(),
            depth,
            is_collapsed,
        });
        if !is_collapsed {
            for m in &file_res.matches {
                rows.push(SearchRow::MatchLine {
                    file_path: file_res.file_path.clone(),
                    line_number: m.line_number,
                    start_col: m.start_col,
                    end_col: m.end_col,
                    line_content: m.line_content.clone(),
                    depth,
                });
            }
        }
    }
}

pub(crate) fn collect_tree_folder_keys(file_results: &[FileSearchResult]) -> Vec<PathBuf> {
    let mut root = TreeNode::default();
    for (idx, file_res) in file_results.iter().enumerate() {
        let parent_parts = parent_dir_components(&file_res.relative_path);
        let mut cur = &mut root;
        let mut accum = PathBuf::new();
        for part in parent_parts {
            accum.push(&part);
            let next_key = accum.clone();
            cur = cur.dirs.entry(part).or_insert_with(|| TreeNode {
                folder_key: next_key,
                ..Default::default()
            });
        }
        cur.files.push(idx);
    }

    fn walk(node: &TreeNode, out: &mut Vec<PathBuf>) {
        for child in node.dirs.values() {
            let mut target = child;
            while target.files.is_empty() && target.dirs.len() == 1 {
                target = target.dirs.values().next().unwrap();
            }
            out.push(target.folder_key.clone());
            walk(target, out);
        }
    }

    let mut keys = Vec::new();
    walk(&root, &mut keys);
    keys
}

fn parent_dir_components(relative_path: &Path) -> Vec<String> {
    let Some(parent) = relative_path.parent() else {
        return Vec::new();
    };
    parent
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if s.is_empty() {
                    None
                } else {
                    Some(s.into_owned())
                }
            }
            _ => None,
        })
        .collect()
}

/// Split a relative file path into `(file_name, muted_parent_dir)`.
pub(crate) fn split_file_and_parent(relative_path: &Path) -> (String, String) {
    let file_name = relative_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative_path.to_string_lossy().into_owned());
    let parent = relative_path
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|p| !p.is_empty() && p != ".")
        .unwrap_or_default();
    (file_name, parent)
}

/// Windowed match line snippet keeping the match highlight visible inside `max_width`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowedSnippet {
    pub before: String,
    pub matched: String,
    pub after: String,
}

pub(crate) fn window_match_snippet(
    line_content: &str,
    start_col: usize,
    end_col: usize,
    max_width: f32,
    font: &FontMetrics,
    font_size: f32,
) -> WindowedSnippet {
    let leading_ws_chars = line_content
        .chars()
        .take_while(|c| c.is_whitespace())
        .count();
    let trimmed: String = line_content.chars().skip(leading_ws_chars).collect();
    let chars: Vec<char> = trimmed.chars().collect();
    let total_chars = chars.len();

    let adj_start = start_col.saturating_sub(leading_ws_chars).min(total_chars);
    let adj_end = end_col
        .saturating_sub(leading_ws_chars)
        .clamp(adj_start, total_chars);

    let full_prefix: String = chars[..adj_start].iter().collect();
    let matched: String = chars[adj_start..adj_end].iter().collect();
    let full_after: String = chars[adj_end..].iter().collect();

    if !max_width.is_finite() || max_width <= 0.0 || !font.is_finite() {
        return WindowedSnippet {
            before: full_prefix,
            matched,
            after: full_after,
        };
    }

    let prefix_w = font.text_width_sized(&full_prefix, font_size);
    let match_w = font.text_width_sized(&matched, font_size);

    // If the match starts well past the middle or overflows the right edge, window leading context.
    let before = if prefix_w + match_w > max_width && prefix_w > max_width * 0.45 {
        let target_prefix_w = (max_width * 0.35).max(24.0);
        let ellipsis_w = font.text_width_sized("...", font_size);
        let budget = (target_prefix_w - ellipsis_w).max(0.0);
        let mut keep_start = adj_start;
        while keep_start > 0 {
            let candidate: String = chars[keep_start - 1..adj_start].iter().collect();
            if font.text_width_sized(&candidate, font_size) > budget {
                break;
            }
            keep_start -= 1;
        }
        if keep_start > 0 {
            let kept: String = chars[keep_start..adj_start].iter().collect();
            format!("...{kept}")
        } else {
            full_prefix
        }
    } else {
        full_prefix
    };

    // Trim trailing text with "..." if the remaining suffix exceeds the row width.
    let used_w = font.text_width_sized(&before, font_size) + match_w;
    let remaining_w = (max_width - used_w).max(0.0);
    let after = if !full_after.is_empty() && font.text_width_sized(&full_after, font_size) > remaining_w {
        if remaining_w > font.text_width_sized("...", font_size) {
            font.truncate_text_to_width(&full_after, remaining_w, font_size)
        } else {
            String::new()
        }
    } else {
        full_after
    };

    WindowedSnippet {
        before,
        matched,
        after,
    }
}

/// Draw a single centered Codicon glyph inside `rect`.
pub(crate) fn draw_codicon(
    scene: &mut Scene,
    name: &str,
    rect: Rect,
    color: Rgba,
    font: &FontMetrics,
    size_scale: f32,
) {
    if !rect.is_finite_positive() || !font.is_finite() {
        return;
    }
    let size = (font.font_size * size_scale).max(10.0);
    let origin = Point::new(
        rect.min_x() + ((rect.width() - size) * 0.5).max(0.0),
        rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0),
    );
    let _ = push_label_glyph_runs(
        scene,
        &format!("$({name})"),
        origin,
        rect,
        font,
        size,
        color,
        false,
        false,
        false,
    );
}

/// Draw an interactive icon button (header action, replace-all, inline row action, details `...`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_icon_button(
    scene: &mut Scene,
    icon_name: &str,
    rect: Rect,
    hovered: bool,
    active: bool,
    enabled: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() {
        return;
    }
    if active {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.chrome.option_active_bg)
                .with_border(theme.chrome.option_active_border, 1.0)
                .with_corner_radius(3.0),
        );
    } else if hovered && enabled {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.list_hover_bg)
                .with_corner_radius(3.0),
        );
    }
    let fg = if !enabled {
        theme.tab_inactive_fg.with_alpha(0.45)
    } else if active {
        theme.chrome.option_active_fg
    } else {
        theme.sidebar_fg
    };
    draw_codicon(scene, icon_name, rect, fg, font, 1.05);
}

/// Render a rounded count pill badge (e.g. `6`) right-aligned in a file header row.
pub(crate) fn render_count_badge(
    scene: &mut Scene,
    count: usize,
    right_x: f32,
    row_rect: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) -> f32 {
    let label = count.to_string();
    let badge_font_size = (font.font_size * 0.78).max(9.0);
    let text_w = font.text_width_sized(&label, badge_font_size);
    let badge_h = 16.0f32.min(row_rect.height() - 2.0).max(12.0);
    let badge_w = (text_w + 10.0).max(18.0);
    let badge_x = (right_x - badge_w).max(row_rect.min_x());
    let badge_y = row_rect.min_y() + ((row_rect.height() - badge_h) * 0.5).max(0.0);
    let badge_rect = Rect::from_xywh(badge_x, badge_y, badge_w, badge_h);

    scene.push_finite_quad(
        Quad::new(badge_rect)
            .with_background(theme.activity_bar_badge_bg)
            .with_corner_radius(badge_h * 0.5),
    );
    let text_x = badge_rect.min_x() + ((badge_rect.width() - text_w) * 0.5).max(0.0);
    let text_y = badge_rect.min_y() + ((badge_rect.height() - font.line_height) * 0.5).max(0.0);
    scene.push_finite_text(
        GlyphRun::new(
            label,
            Point::new(text_x, text_y),
            badge_rect,
            theme.activity_bar_badge_fg,
            badge_font_size,
        )
        .with_font_metrics(font),
    );
    badge_w + 4.0
}

/// Render a match line snippet with highlighted match span (and optional inline replace preview).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_match_line_content(
    scene: &mut Scene,
    text_rect: Rect,
    query: &SearchQuery,
    line_content: &str,
    start_col: usize,
    end_col: usize,
    replace_preview: Option<(&str, bool)>,
    is_selected: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !text_rect.is_finite_positive() || !font.is_finite() {
        return;
    }
    let font_size = font.font_size * 0.88;
    let snippet = window_match_snippet(
        line_content,
        start_col,
        end_col,
        text_rect.width(),
        font,
        font_size,
    );

    let text_fg = if is_selected {
        theme.chrome.list_selection_fg
    } else {
        theme.sidebar_fg
    };
    let text_y = text_rect.min_y() + ((text_rect.height() - font.line_height) * 0.5).max(0.0);
    let hl_h = (font.line_height - 2.0).clamp(12.0, text_rect.height());
    let hl_y = text_rect.min_y() + ((text_rect.height() - hl_h) * 0.5).max(0.0);

    scene.push_clip(text_rect);
    let mut cur_x = text_rect.min_x();

    if !snippet.before.is_empty() {
        let w = font.text_width_sized(&snippet.before, font_size);
        scene.push_finite_text(
            GlyphRun::new(
                snippet.before,
                Point::new(cur_x, text_y),
                text_rect,
                text_fg,
                font_size,
            )
            .with_font_metrics(font),
        );
        cur_x += w;
    }

    if !snippet.matched.is_empty() {
        let match_w = font.text_width_sized(&snippet.matched, font_size).max(4.0);
        let match_rect = Rect::from_xywh(cur_x, hl_y, match_w, hl_h);

        if let Some((replacement, preserve_case)) = replace_preview {
            // Strikethrough deleted match + green replacement preview
            let del_bg = Rgba::new(0.85, 0.25, 0.22, 0.28);
            scene.push_finite_quad(
                Quad::new(match_rect)
                    .with_background(del_bg)
                    .with_corner_radius(2.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    snippet.matched,
                    Point::new(cur_x, text_y),
                    text_rect,
                    text_fg.with_alpha(0.75),
                    font_size,
                )
                .with_font_metrics(font),
            );
            // Horizontal strikethrough bar across deleted span
            let strike_y = hl_y + hl_h * 0.5;
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(cur_x, strike_y, match_w, 1.0))
                    .with_background(text_fg.with_alpha(0.75)),
            );
            cur_x += match_w + 2.0;

            let rep_str = preview_replacement_for_match(
                query,
                line_content,
                start_col,
                end_col,
                replacement,
                preserve_case,
            );
            if !rep_str.is_empty() {
                let rep_w = font.text_width_sized(&rep_str, font_size).max(4.0);
                let add_bg = Rgba::new(0.20, 0.65, 0.32, 0.30);
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(cur_x, hl_y, rep_w, hl_h))
                        .with_background(add_bg)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        rep_str,
                        Point::new(cur_x, text_y),
                        text_rect,
                        text_fg,
                        font_size,
                    )
                    .with_font_metrics(font),
                );
                cur_x += rep_w;
            }
        } else {
            // Standard warm amber search match highlight (matching issue2_expected.png)
            let hl_bg = theme.chrome.find_match_bg.with_alpha(0.38);
            scene.push_finite_quad(
                Quad::new(match_rect)
                    .with_background(hl_bg)
                    .with_corner_radius(2.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    snippet.matched,
                    Point::new(cur_x, text_y),
                    text_rect,
                    text_fg,
                    font_size,
                )
                .with_font_metrics(font),
            );
            cur_x += match_w;
        }
    }

    if !snippet.after.is_empty() && cur_x < text_rect.max_x() {
        scene.push_finite_text(
            GlyphRun::new(
                snippet.after,
                Point::new(cur_x, text_y),
                text_rect,
                text_fg,
                font_size,
            )
            .with_font_metrics(font),
        );
    }

    scene.pop_clip();
}
