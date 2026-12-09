//! Accessible Diff Viewer overlay model and renderer for [`super::DiffEditorView`].
//!
//! Mirrors VS Code's `src/vs/editor/browser/widget/diffEditor/features/accessibleDiffViewer.ts`,
//! presenting one diff hunk at a time in a unified, keyboard- and screen-reader-friendly
//! view (`F7` / `Shift+F7` to open & cycle hunks, `Up` / `Down` to inspect lines,
//! `Enter` to jump to the focused line, `Escape` or `×` to close).

#![forbid(unsafe_code)]

use super::engine::{split_diff_lines, LineHunk};
use super::view::{draw_toolbar_button, render_line_number};
use rustcode_platform::render::{
    Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Scene, WorkbenchThemeStyles,
};

/// Classification of a single unified row in the Accessible Diff Viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibleDiffLineKind {
    Unchanged,
    Deleted,
    Inserted,
}

/// A single unified line rendered inside the Accessible Diff Viewer hunk panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleDiffLine {
    pub kind: AccessibleDiffLineKind,
    /// 1-based line number in the original document (for unchanged and deleted lines).
    pub orig_line: Option<usize>,
    /// 1-based line number in the modified document (for unchanged and inserted lines).
    pub mod_line: Option<usize>,
    /// Line text content (without trailing newline).
    pub text: String,
    /// Unified diff gutter marker (`' '`, `'-'`, or `'+'`).
    pub prefix: char,
}

impl AccessibleDiffLine {
    /// Gutter prefix symbol as a string slice.
    pub fn accessible_prefix(&self) -> &'static str {
        match self.kind {
            AccessibleDiffLineKind::Unchanged => " ",
            AccessibleDiffLineKind::Deleted => "-",
            AccessibleDiffLineKind::Inserted => "+",
        }
    }

    /// Screen-reader announcement text for this unified line.
    pub fn accessible_text(&self) -> String {
        let body = if self.text.is_empty() {
            "blank"
        } else {
            self.text.as_str()
        };
        match self.kind {
            AccessibleDiffLineKind::Inserted => match self.mod_line {
                Some(line) => format!("+ {body}, added, modified line {line}"),
                None => format!("+ {body}, added"),
            },
            AccessibleDiffLineKind::Deleted => match self.orig_line {
                Some(line) => format!("- {body}, removed, original line {line}"),
                None => format!("- {body}, removed"),
            },
            AccessibleDiffLineKind::Unchanged => match self.mod_line.or(self.orig_line) {
                Some(line) => format!("unchanged line {line}: {body}"),
                None => format!("unchanged: {body}"),
            },
        }
    }
}

/// Hit-testing geometry recorded while rendering the Accessible Diff Viewer overlay.
#[derive(Debug, Clone, Default)]
pub(super) struct AccessibleDiffHitRegions {
    pub overlay_rect: Option<Rect>,
    pub close_btn: Option<Rect>,
    pub line_rects: Vec<(usize, Rect)>,
    pub visible_rows: usize,
}

/// Live UI and focus state for the Accessible Diff Viewer overlay.
#[derive(Debug, Clone)]
pub struct AccessibleDiffViewerState {
    /// Whether the Accessible Diff Viewer overlay is currently open.
    pub visible: bool,
    /// 0-based index of the currently displayed hunk inside `DiffModel::hunks`.
    pub current_diff_index: usize,
    /// 0-based index of the focused line inside `lines`.
    pub focused_line_index: usize,
    /// Computed unified diff lines for the current hunk (context + deletions + insertions).
    pub lines: Vec<AccessibleDiffLine>,
    /// First visible row index when the hunk exceeds the overlay viewport height.
    pub scroll_top: usize,
    /// Unchanged context lines shown above and below each hunk (VS Code default: 3).
    pub context_lines: usize,
    /// Most recent screen-reader announcement produced by the viewer.
    pub last_announcement: Option<String>,
    /// Queued announcement from interactive key/mouse line focus changes (drained by workbench).
    pub(super) pending_live_announcement: Option<String>,
    /// When `true`, rendering adjusts scroll so `focused_line_index` remains visible.
    keep_focus_in_view: bool,
}

impl Default for AccessibleDiffViewerState {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessibleDiffViewerState {
    /// Default number of unchanged context lines displayed before and after each hunk.
    pub const DEFAULT_CONTEXT_LINES: usize = 3;

    pub fn new() -> Self {
        Self {
            visible: false,
            current_diff_index: 0,
            focused_line_index: 0,
            lines: Vec::new(),
            scroll_top: 0,
            context_lines: Self::DEFAULT_CONTEXT_LINES,
            last_announcement: None,
            pending_live_announcement: None,
            keep_focus_in_view: true,
        }
    }

    /// Returns the currently focused unified line, if any.
    pub fn focused_line(&self) -> Option<&AccessibleDiffLine> {
        self.lines.get(self.focused_line_index)
    }

    /// Header bar title (`"Difference X of Y"` or `"No differences"`).
    pub fn header_title(&self, total_hunks: usize) -> String {
        if total_hunks == 0 {
            "No differences".to_string()
        } else {
            let current = (self.current_diff_index + 1).min(total_hunks);
            format!("Difference {current} of {total_hunks}")
        }
    }

    /// Rebuild the unified line list for `hunk_idx` and return the hunk announcement.
    pub fn rebuild_for_hunk(
        &mut self,
        original_text: &str,
        modified_text: &str,
        hunks: &[LineHunk],
        hunk_idx: usize,
        reset_focus: bool,
    ) -> String {
        self.pending_live_announcement = None;
        if hunks.is_empty() {
            self.current_diff_index = 0;
            self.lines.clear();
            self.focused_line_index = 0;
            self.scroll_top = 0;
            self.keep_focus_in_view = true;
            let msg = "No differences".to_string();
            self.last_announcement = Some(msg.clone());
            return msg;
        }

        let idx = hunk_idx.min(hunks.len() - 1);
        let hunk = hunks[idx];
        self.current_diff_index = idx;
        self.lines = build_hunk_lines(original_text, modified_text, hunk, self.context_lines);
        if reset_focus || self.focused_line_index >= self.lines.len() {
            self.focused_line_index = self
                .lines
                .iter()
                .position(|l| l.kind != AccessibleDiffLineKind::Unchanged)
                .unwrap_or(0);
        }
        self.scroll_top = 0;
        self.keep_focus_in_view = true;

        let msg = format_hunk_announcement(
            idx,
            hunks.len(),
            hunk,
            self.lines.get(self.focused_line_index),
        );
        self.last_announcement = Some(msg.clone());
        msg
    }

    /// Move line focus by `delta` lines (clamped to valid bounds) and record an announcement.
    pub fn move_focus(&mut self, delta: isize) -> Option<String> {
        if self.lines.is_empty() {
            return None;
        }
        let max_idx = self.lines.len() - 1;
        let next_idx = if delta < 0 {
            self.focused_line_index
                .saturating_sub(delta.unsigned_abs())
        } else {
            self.focused_line_index
                .saturating_add(delta as usize)
                .min(max_idx)
        };
        self.set_focus_line(next_idx)
    }

    /// Focus a specific line index inside the current hunk and record an announcement.
    pub fn set_focus_line(&mut self, line_idx: usize) -> Option<String> {
        if self.lines.is_empty() {
            return None;
        }
        let clamped = line_idx.min(self.lines.len() - 1);
        self.focused_line_index = clamped;
        self.keep_focus_in_view = true;
        let msg = self.lines[clamped].accessible_text();
        self.last_announcement = Some(msg.clone());
        self.pending_live_announcement = Some(msg.clone());
        Some(msg)
    }

    /// Scroll the overlay body list by `delta_lines` (positive = scroll down).
    pub fn scroll_by(&mut self, delta_lines: isize) {
        if self.lines.is_empty() {
            self.scroll_top = 0;
            return;
        }
        let max_scroll = self.lines.len().saturating_sub(1);
        self.scroll_top = if delta_lines < 0 {
            self.scroll_top.saturating_sub(delta_lines.unsigned_abs())
        } else {
            self.scroll_top
                .saturating_add(delta_lines as usize)
                .min(max_scroll)
        };
        self.keep_focus_in_view = false;
    }

    /// Close the Accessible Diff Viewer overlay. Returns `true` if it was open.
    pub fn close(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        self.visible = false;
        let msg = "Accessible Diff Viewer closed".to_string();
        self.last_announcement = Some(msg.clone());
        self.pending_live_announcement = Some(msg);
        true
    }

    /// Drain a queued interactive line/jump announcement, if any.
    pub fn take_pending_live_announcement(&mut self) -> Option<String> {
        self.pending_live_announcement.take()
    }
}

/// Build the unified line list (unchanged context before, deleted lines, inserted lines,
/// unchanged context after) for a single `LineHunk`.
pub fn build_hunk_lines(
    original_text: &str,
    modified_text: &str,
    hunk: LineHunk,
    context_lines: usize,
) -> Vec<AccessibleDiffLine> {
    let orig_lines = split_diff_lines(original_text);
    let mod_lines = split_diff_lines(modified_text);

    let orig_start = hunk.orig_start.min(orig_lines.len());
    let orig_end = hunk.orig_end.min(orig_lines.len()).max(orig_start);
    let mod_start = hunk.mod_start.min(mod_lines.len());
    let mod_end = hunk.mod_end.min(mod_lines.len()).max(mod_start);

    let before_count = context_lines.min(orig_start).min(mod_start);
    let after_count = context_lines
        .min(orig_lines.len().saturating_sub(orig_end))
        .min(mod_lines.len().saturating_sub(mod_end));

    let total_cap = before_count + (orig_end - orig_start) + (mod_end - mod_start) + after_count;
    let mut lines = Vec::with_capacity(total_cap);

    // Context before hunk
    for offset in (1..=before_count).rev() {
        let oi = orig_start - offset;
        let mi = mod_start - offset;
        let text = mod_lines
            .get(mi)
            .or_else(|| orig_lines.get(oi))
            .copied()
            .unwrap_or("")
            .to_string();
        lines.push(AccessibleDiffLine {
            kind: AccessibleDiffLineKind::Unchanged,
            orig_line: Some(oi + 1),
            mod_line: Some(mi + 1),
            text,
            prefix: ' ',
        });
    }

    // Removed lines from original
    for (oi, text) in orig_lines
        .iter()
        .enumerate()
        .take(orig_end)
        .skip(orig_start)
    {
        lines.push(AccessibleDiffLine {
            kind: AccessibleDiffLineKind::Deleted,
            orig_line: Some(oi + 1),
            mod_line: None,
            text: (*text).to_string(),
            prefix: '-',
        });
    }

    // Inserted lines from modified
    for (mi, text) in mod_lines.iter().enumerate().take(mod_end).skip(mod_start) {
        lines.push(AccessibleDiffLine {
            kind: AccessibleDiffLineKind::Inserted,
            orig_line: None,
            mod_line: Some(mi + 1),
            text: (*text).to_string(),
            prefix: '+',
        });
    }

    // Context after hunk
    for offset in 0..after_count {
        let oi = orig_end + offset;
        let mi = mod_end + offset;
        let text = mod_lines
            .get(mi)
            .or_else(|| orig_lines.get(oi))
            .copied()
            .unwrap_or("")
            .to_string();
        lines.push(AccessibleDiffLine {
            kind: AccessibleDiffLineKind::Unchanged,
            orig_line: Some(oi + 1),
            mod_line: Some(mi + 1),
            text,
            prefix: ' ',
        });
    }

    lines
}

fn format_line_range_desc(side: &str, start_0: usize, end_0: usize) -> String {
    if end_0 > start_0 {
        let s1 = start_0 + 1;
        let e1 = end_0;
        if s1 == e1 {
            format!("{side} line {s1}")
        } else {
            format!("{side} lines {s1}-{e1}")
        }
    } else {
        format!("no {side} lines")
    }
}

/// Format an accessible summary announcement for `hunk_idx` of `total_hunks`.
pub fn format_hunk_announcement(
    hunk_idx: usize,
    total_hunks: usize,
    hunk: LineHunk,
    focused_line: Option<&AccessibleDiffLine>,
) -> String {
    if total_hunks == 0 {
        return "No differences".to_string();
    }
    let idx_1 = (hunk_idx + 1).min(total_hunks);
    let orig_desc = format_line_range_desc("original", hunk.orig_start, hunk.orig_end);
    let mod_desc = format_line_range_desc("modified", hunk.mod_start, hunk.mod_end);
    if let Some(line) = focused_line {
        format!(
            "Difference {idx_1} of {total_hunks}, {orig_desc}, {mod_desc}: {}",
            line.accessible_text()
        )
    } else {
        format!("Difference {idx_1} of {total_hunks}, {orig_desc}, {mod_desc}")
    }
}

/// Render the themed Accessible Diff Viewer overlay panel inside `content_rect`.
pub(super) fn render_accessible_diff_viewer(
    state: &AccessibleDiffViewerState,
    total_hunks: usize,
    content_rect: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) -> AccessibleDiffHitRegions {
    let mut hit = AccessibleDiffHitRegions::default();
    if !state.visible || !content_rect.is_finite_positive() || !font.is_finite() {
        return hit;
    }

    let margin_x = (content_rect.width() * 0.04).clamp(4.0, 20.0);
    let margin_y = (content_rect.height() * 0.04).clamp(4.0, 16.0);
    let overlay_w = (content_rect.width() - 2.0 * margin_x).max(0.0);
    let max_overlay_h = (content_rect.height() - 2.0 * margin_y).max(0.0);
    let header_h = (font.line_height + 10.0).max(28.0);
    let row_h = font.line_height.max(16.0);
    let row_count = state.lines.len().max(1);
    let desired_h = header_h + (row_count as f32) * row_h + 10.0;
    let overlay_h = desired_h.min(max_overlay_h);

    if overlay_w < 80.0 || overlay_h < header_h + 4.0 {
        return hit;
    }

    let overlay_rect = Rect::from_xywh(
        content_rect.min_x() + margin_x,
        content_rect.min_y() + margin_y,
        overlay_w,
        overlay_h,
    );
    if !overlay_rect.is_finite_positive() {
        return hit;
    }
    hit.overlay_rect = Some(overlay_rect);

    // Outer overlay panel card
    scene.push_finite_quad(
        Quad::new(overlay_rect)
            .with_background(theme.widgets.widget_bg)
            .with_border(theme.focus_border, 1.0)
            .with_corner_radius(4.0),
    );

    scene.push_clip(overlay_rect);

    // Header bar
    let header_rect = Rect::from_xywh(
        overlay_rect.min_x(),
        overlay_rect.min_y(),
        overlay_w,
        header_h,
    );
    scene.push_finite_quad(
        Quad::new(header_rect)
            .with_background(theme.panel_bg)
            .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
    );

    let title = state.header_title(total_hunks);
    let title_size = font.font_size * 0.9;
    let title_w = font.text_width_sized(&title, title_size);
    let title_x = overlay_rect.min_x() + 10.0;
    let title_y = overlay_rect.min_y() + ((header_h - font.line_height) / 2.0).max(2.0);
    scene.push_finite_text(
        GlyphRun::new(
            title,
            Point::new(title_x, title_y),
            Rect::from_xywh(title_x, title_y, title_w.min(overlay_w - 40.0).max(0.0), font.line_height),
            theme.editor_foreground,
            title_size,
        )
        .with_font_metrics(font),
    );

    // Close button `×` on the right of the header bar
    let close_size = font.font_size * 0.9;
    let close_w = 24.0;
    let close_h = (header_h - 6.0).max(16.0);
    let close_rect = Rect::from_xywh(
        overlay_rect.max_x() - close_w - 6.0,
        overlay_rect.min_y() + ((header_h - close_h) / 2.0).max(2.0),
        close_w,
        close_h,
    );
    if close_rect.is_finite_positive() {
        hit.close_btn = Some(close_rect);
        draw_toolbar_button(scene, close_rect, "×", close_size, false, theme, font);
    }

    // Keyboard shortcut hint to the left of the close button
    let hint = "F7 / Shift+F7 / Esc";
    let hint_size = font.font_size * 0.8;
    let hint_w = font.text_width_sized(hint, hint_size);
    let hint_x = close_rect.min_x() - hint_w - 10.0;
    if hint_x > title_x + title_w + 12.0 {
        let hint_y = overlay_rect.min_y() + ((header_h - font.line_height) / 2.0).max(2.0);
        scene.push_finite_text(
            GlyphRun::new(
                hint.to_string(),
                Point::new(hint_x, hint_y),
                Rect::from_xywh(hint_x, hint_y, hint_w, font.line_height),
                theme.chrome.keybinding_label_fg,
                hint_size,
            )
            .with_font_metrics(font),
        );
    }

    // Body area
    let body_y = overlay_rect.min_y() + header_h + 4.0;
    let body_h = (overlay_rect.max_y() - body_y - 4.0).max(0.0);
    let max_visible_rows = (body_h / row_h).floor().max(1.0) as usize;
    hit.visible_rows = max_visible_rows;

    if state.lines.is_empty() {
        let empty_msg = "No differences in this file.";
        let msg_w = font.text_width_sized(empty_msg, font.font_size);
        let msg_x = overlay_rect.min_x() + 12.0;
        scene.push_finite_text(
            GlyphRun::new(
                empty_msg.to_string(),
                Point::new(msg_x, body_y + 2.0),
                Rect::from_xywh(
                    msg_x,
                    body_y + 2.0,
                    msg_w.min((overlay_w - 24.0).max(0.0)),
                    row_h,
                ),
                theme.chrome.description_fg,
                font.font_size,
            )
            .with_font_metrics(font),
        );
        scene.pop_clip();
        return hit;
    }

    let mut start = state.scroll_top.min(state.lines.len().saturating_sub(1));
    if state.keep_focus_in_view {
        if state.focused_line_index < start {
            start = state.focused_line_index;
        } else if state.focused_line_index >= start.saturating_add(max_visible_rows) {
            start = state
                .focused_line_index
                .saturating_add(1)
                .saturating_sub(max_visible_rows);
        }
    }
    let end = start.saturating_add(max_visible_rows).min(state.lines.len());

    let num_w = (4.0 * font.char_width).max(32.0);
    let marker_w = (2.0 * font.char_width).max(16.0);
    let gutter_total = num_w * 2.0 + marker_w + 8.0;

    for (vis_idx, (line_idx, line)) in state
        .lines
        .iter()
        .enumerate()
        .take(end)
        .skip(start)
        .enumerate()
    {
        let row_y = body_y + (vis_idx as f32) * row_h;
        let row_rect = Rect::from_xywh(
            overlay_rect.min_x() + 1.0,
            row_y,
            (overlay_w - 2.0).max(0.0),
            row_h,
        );
        if !row_rect.is_finite_positive() {
            continue;
        }
        hit.line_rects.push((line_idx, row_rect));

        // Diff line background tint
        let row_bg = match line.kind {
            AccessibleDiffLineKind::Inserted => theme.diff.inserted_line_bg,
            AccessibleDiffLineKind::Deleted => theme.diff.removed_line_bg,
            AccessibleDiffLineKind::Unchanged => theme.editor_background,
        };
        scene.push_finite_quad(Quad::new(row_rect).with_background(row_bg));

        // Gutter tint for inserted/deleted rows
        let gutter_rect = Rect::from_xywh(row_rect.min_x(), row_y, gutter_total.min(row_rect.width()), row_h);
        let gutter_bg = match line.kind {
            AccessibleDiffLineKind::Inserted => theme.diff.gutter_inserted_line_bg,
            AccessibleDiffLineKind::Deleted => theme.diff.gutter_removed_line_bg,
            AccessibleDiffLineKind::Unchanged => theme.editor_gutter_background,
        };
        scene.push_finite_quad(Quad::new(gutter_rect).with_background(gutter_bg));

        // Focused line highlight & accent bar
        if line_idx == state.focused_line_index {
            scene.push_finite_quad(
                Quad::new(row_rect)
                    .with_background(theme.list_active_selection_bg.with_alpha(0.35))
                    .with_border(theme.focus_border, 1.0),
            );
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(row_rect.min_x(), row_y, 3.0, row_h))
                    .with_background(theme.focus_border),
            );
        }

        // Original and modified 1-based line numbers
        if let Some(o_num) = line.orig_line {
            render_line_number(
                scene,
                o_num,
                row_rect.min_x() + num_w - 2.0,
                row_y,
                theme.editor_line_number,
                font,
            );
        }
        if let Some(m_num) = line.mod_line {
            render_line_number(
                scene,
                m_num,
                row_rect.min_x() + num_w * 2.0 - 2.0,
                row_y,
                theme.editor_line_number,
                font,
            );
        }

        // Unified diff marker (`+`, `-`, ` `)
        let marker_x = row_rect.min_x() + num_w * 2.0 + 4.0;
        let marker_color = match line.kind {
            AccessibleDiffLineKind::Inserted => theme.diff.overview_inserted_fg,
            AccessibleDiffLineKind::Deleted => theme.diff.overview_removed_fg,
            AccessibleDiffLineKind::Unchanged => theme.editor_line_number,
        };
        scene.push_finite_text(
            GlyphRun::new(
                line.prefix.to_string(),
                Point::new(marker_x, row_y),
                Rect::from_xywh(marker_x, row_y, marker_w, row_h),
                marker_color,
                font.font_size,
            )
            .with_font_metrics(font),
        );

        // Line text
        let text_x = row_rect.min_x() + gutter_total + 4.0;
        let text_w = (row_rect.max_x() - text_x - 8.0).max(0.0);
        if !line.text.is_empty() && text_w > 0.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    line.text.clone(),
                    Point::new(text_x, row_y),
                    Rect::from_xywh(text_x, row_y, text_w, row_h),
                    theme.editor_foreground,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
        }
    }

    scene.pop_clip();
    hit
}
