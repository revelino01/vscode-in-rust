//! Accessible View (`Alt+F2`) model, provider trait, and line-by-line keyboard navigation.
//!
//! Presents normally transient or visually rich content (hovers, terminal command output,
//! notifications, diff hunks, PR/review comments, notebook cell outputs, chat responses) in a
//! read-only, line-navigable, screen-reader-friendly dialog with caret tracking and summaries.

use super::{AccessibleLive, AccessibleNode, AccessibleRole};
use crate::render::geometry::Rect;
use serde::{Deserialize, Serialize};

/// Category of content surfaced in the Accessible View (`Alt+F2`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessibleViewKind {
    Hover,
    Terminal,
    Notification,
    Diff,
    Comment,
    NotebookOutput,
    Chat,
    Problems,
    Custom(String),
}

impl AccessibleViewKind {
    pub fn display_label(&self) -> &str {
        match self {
            Self::Hover => "Hover",
            Self::Terminal => "Terminal Output",
            Self::Notification => "Notification",
            Self::Diff => "Diff",
            Self::Comment => "Comment",
            Self::NotebookOutput => "Notebook Output",
            Self::Chat => "Chat Response",
            Self::Problems => "Problems",
            Self::Custom(name) => name.as_str(),
        }
    }
}

/// A single navigable snapshot opened in the Accessible View.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessibleViewContent {
    pub id: String,
    pub kind: AccessibleViewKind,
    pub title: String,
    pub lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node_id: Option<String>,
}

impl AccessibleViewContent {
    /// Construct content from arbitrary multi-line text, normalizing `\r\n` to line entries.
    pub fn from_text(
        id: impl Into<String>,
        kind: AccessibleViewKind,
        title: impl Into<String>,
        text: &str,
    ) -> Self {
        let normalized = text.replace("\r\n", "\n");
        let lines: Vec<String> = if normalized.is_empty() {
            vec![String::new()]
        } else {
            normalized.split('\n').map(str::to_string).collect()
        };
        Self {
            id: id.into(),
            kind,
            title: title.into(),
            lines,
            language: None,
            help_hint: Some("Use Up/Down arrows to read lines, Escape to close, Alt+F2 to inspect.".to_string()),
            source_node_id: None,
        }
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    pub fn with_help_hint(mut self, hint: impl Into<String>) -> Self {
        self.help_hint = Some(hint.into());
        self
    }

    pub fn with_source_node_id(mut self, id: impl Into<String>) -> Self {
        self.source_node_id = Some(id.into());
        self
    }

    pub fn full_text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Return `(start_byte, end_byte)` of 0-based `line_index` within [`Self::full_text`].
    pub fn line_byte_range(&self, line_index: usize) -> (usize, usize) {
        let target = line_index.min(self.lines.len().saturating_sub(1));
        let mut offset = 0usize;
        for (i, line) in self.lines.iter().enumerate() {
            if i == target {
                return (offset, offset + line.len());
            }
            offset += line.len() + 1;
        }
        (offset, offset)
    }
}

/// Implemented by workbench features that can supply content when the user presses `Alt+F2`.
pub trait AccessibleViewProvider: Send + Sync {
    fn kind(&self) -> AccessibleViewKind;
    fn provide_content(&self) -> Option<AccessibleViewContent>;
}

/// Interactive state machine for the Accessible View modal (`Alt+F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleViewState {
    open: bool,
    items: Vec<AccessibleViewContent>,
    active_item: usize,
    current_line: usize,
    scroll_top: usize,
    viewport_lines: usize,
    last_announcement: Option<String>,
}

impl Default for AccessibleViewState {
    fn default() -> Self {
        Self::new(20)
    }
}

impl AccessibleViewState {
    pub fn new(viewport_lines: usize) -> Self {
        Self {
            open: false,
            items: Vec::new(),
            active_item: 0,
            current_line: 0,
            scroll_top: 0,
            viewport_lines: viewport_lines.max(1),
            last_announcement: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_viewport_lines(&mut self, lines: usize) {
        self.viewport_lines = lines.max(1);
        self.ensure_current_line_visible();
    }

    /// Open the Accessible View with a single content snapshot.
    pub fn open(&mut self, content: AccessibleViewContent) {
        self.open_items(vec![content], 0);
    }

    /// Open the Accessible View from a [`AccessibleViewProvider`]. Returns `true` if opened.
    pub fn open_from_provider(&mut self, provider: &dyn AccessibleViewProvider) -> bool {
        if let Some(content) = provider.provide_content() {
            self.open(content);
            true
        } else {
            false
        }
    }

    /// Open the Accessible View with a sequence of items (e.g. multiple notifications or comments)
    /// supporting `Alt+]` / `Alt+[` next/previous navigation.
    pub fn open_items(&mut self, items: Vec<AccessibleViewContent>, initial_index: usize) {
        if items.is_empty() {
            self.close();
            return;
        }
        self.items = items;
        self.active_item = initial_index.min(self.items.len() - 1);
        self.current_line = 0;
        self.scroll_top = 0;
        self.open = true;
        self.last_announcement = self.screen_reader_summary();
    }

    /// Close the Accessible View and return the `source_node_id` that should regain focus.
    pub fn close(&mut self) -> Option<String> {
        let return_focus = self
            .active_content()
            .and_then(|c| c.source_node_id.clone());
        self.open = false;
        self.last_announcement = Some("Closed Accessible View".to_string());
        return_focus
    }

    pub fn active_content(&self) -> Option<&AccessibleViewContent> {
        if !self.open {
            return None;
        }
        self.items.get(self.active_item)
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    pub fn active_item_index(&self) -> usize {
        self.active_item
    }

    pub fn current_line(&self) -> usize {
        self.current_line
    }

    pub fn scroll_top(&self) -> usize {
        self.scroll_top
    }

    pub fn current_line_text(&self) -> Option<&str> {
        self.active_content()
            .and_then(|c| c.lines.get(self.current_line))
            .map(String::as_str)
    }

    pub fn last_announcement(&self) -> Option<&str> {
        self.last_announcement.as_deref()
    }

    /// Visible slice `(first_line_0_based, lines)` according to `scroll_top` & `viewport_lines`.
    pub fn visible_lines(&self) -> (usize, &[String]) {
        let Some(content) = self.active_content() else {
            return (0, &[]);
        };
        let start = self.scroll_top.min(content.lines.len());
        let end = (start + self.viewport_lines).min(content.lines.len());
        (start, &content.lines[start..end])
    }

    pub fn show_next_item(&mut self) -> bool {
        if !self.open || self.active_item + 1 >= self.items.len() {
            return false;
        }
        self.active_item += 1;
        self.current_line = 0;
        self.scroll_top = 0;
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn show_previous_item(&mut self) -> bool {
        if !self.open || self.active_item == 0 {
            return false;
        }
        self.active_item -= 1;
        self.current_line = 0;
        self.scroll_top = 0;
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn move_down(&mut self) -> bool {
        let Some(count) = self.active_content().map(AccessibleViewContent::line_count) else {
            return false;
        };
        if self.current_line + 1 >= count {
            return false;
        }
        self.current_line += 1;
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn move_up(&mut self) -> bool {
        if !self.open || self.current_line == 0 {
            return false;
        }
        self.current_line -= 1;
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn page_down(&mut self) -> bool {
        let Some(count) = self.active_content().map(AccessibleViewContent::line_count) else {
            return false;
        };
        let max_line = count.saturating_sub(1);
        let next = self.current_line.saturating_add(self.viewport_lines).min(max_line);
        if next == self.current_line {
            return false;
        }
        self.current_line = next;
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn page_up(&mut self) -> bool {
        if !self.open || self.current_line == 0 {
            return false;
        }
        self.current_line = self.current_line.saturating_sub(self.viewport_lines);
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn move_top(&mut self) -> bool {
        if !self.open || self.current_line == 0 {
            return false;
        }
        self.current_line = 0;
        self.scroll_top = 0;
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn move_bottom(&mut self) -> bool {
        let Some(count) = self.active_content().map(AccessibleViewContent::line_count) else {
            return false;
        };
        let last = count.saturating_sub(1);
        if self.current_line == last {
            return false;
        }
        self.current_line = last;
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    pub fn goto_line(&mut self, one_based_line: usize) -> bool {
        let Some(count) = self.active_content().map(AccessibleViewContent::line_count) else {
            return false;
        };
        if count == 0 {
            return false;
        }
        self.current_line = one_based_line.saturating_sub(1).min(count - 1);
        self.ensure_current_line_visible();
        self.last_announcement = self.screen_reader_summary();
        true
    }

    /// Case-insensitive wrap-around search forward for `query`, moving `current_line` to the match.
    pub fn find_next_match(&mut self, query: &str) -> Option<usize> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return None;
        }
        let lines = &self.active_content()?.lines;
        if lines.is_empty() {
            return None;
        }
        for step in 1..=lines.len() {
            let idx = (self.current_line + step) % lines.len();
            if lines[idx].to_ascii_lowercase().contains(&q) {
                self.current_line = idx;
                self.ensure_current_line_visible();
                self.last_announcement = self.screen_reader_summary();
                return Some(idx);
            }
        }
        None
    }

    /// Screen-reader spoken summary describing kind, item position (when >1), line position, and text.
    pub fn screen_reader_summary(&self) -> Option<String> {
        let content = self.active_content()?;
        let line_text = content
            .lines
            .get(self.current_line)
            .map(String::as_str)
            .unwrap_or("");
        let line_spoken = if line_text.is_empty() {
            "blank"
        } else {
            line_text
        };
        let item_suffix = if self.items.len() > 1 {
            format!(" ({} of {})", self.active_item + 1, self.items.len())
        } else {
            String::new()
        };
        Some(format!(
            "{}{item_suffix}: {}, line {} of {}: {line_spoken}",
            content.kind.display_label(),
            content.title,
            self.current_line + 1,
            content.lines.len().max(1),
        ))
    }

    /// Build a semantic [`AccessibleNode`] dialog representing the open Accessible View for
    /// insertion into the workbench [`super::AccessibilityTree`].
    pub fn to_accessible_node(&self, bounds: Rect) -> Option<AccessibleNode> {
        let content = self.active_content()?;
        let full_text = content.full_text();
        let (sel_start, sel_end) = content.line_byte_range(self.current_line);
        let summary = self.screen_reader_summary().unwrap_or_default();

        let body_bounds = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + 28.0,
            bounds.width().max(1.0),
            (bounds.height() - 28.0).max(1.0),
        );
        let mut editor = AccessibleNode::new(
            format!("accessibleView.editor.{}", content.id),
            AccessibleRole::TextEditor,
            format!("{} — Accessible View", content.title),
            body_bounds,
        )
        .with_focused(true)
        .with_read_only(true)
        .with_value(full_text)
        .with_text_selection(sel_start, sel_end)
        .with_description(summary.clone())
        .with_actions(["focus", "scroll"]);
        if let Some(hint) = &content.help_hint {
            editor = editor.with_tooltip(hint.clone());
        }

        let live = AccessibleNode::new(
            "accessibleView.live",
            AccessibleRole::StaticText,
            summary,
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width().max(1.0), 1.0),
        )
        .with_live(AccessibleLive::Polite);

        let mut dialog = AccessibleNode::new(
            "workbench.accessibleView",
            AccessibleRole::Dialog,
            format!("Accessible View: {} ({})", content.title, content.kind.display_label()),
            bounds,
        )
        .with_keyboard_shortcut("Alt+F2")
        .with_child(editor)
        .with_child(live);

        if self.items.len() > 1 {
            dialog = dialog
                .with_pos_in_set(self.active_item + 1)
                .with_set_size(self.items.len());
        }
        Some(dialog)
    }

    fn ensure_current_line_visible(&mut self) {
        if self.current_line < self.scroll_top {
            self.scroll_top = self.current_line;
        } else if self.current_line >= self.scroll_top + self.viewport_lines {
            self.scroll_top = self.current_line + 1 - self.viewport_lines;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SampleHoverProvider;
    impl AccessibleViewProvider for SampleHoverProvider {
        fn kind(&self) -> AccessibleViewKind {
            AccessibleViewKind::Hover
        }
        fn provide_content(&self) -> Option<AccessibleViewContent> {
            Some(
                AccessibleViewContent::from_text(
                    "hover.1",
                    AccessibleViewKind::Hover,
                    "fn parse_cli_args",
                    "pub fn parse_cli_args()\r\nParses CLI flags.\r\nReturns Result.",
                )
                .with_language("rust")
                .with_source_node_id("editor.main"),
            )
        }
    }

    #[test]
    fn test_accessible_view_navigation_search_items_and_node() {
        let mut view = AccessibleViewState::new(2);
        assert!(!view.is_open());
        assert!(view.open_from_provider(&SampleHoverProvider));
        assert!(view.is_open());
        assert_eq!(view.current_line_text(), Some("pub fn parse_cli_args()"));

        assert!(view.move_down());
        assert_eq!(view.current_line(), 1);
        assert!(view.move_down());
        assert_eq!(view.current_line(), 2);
        assert_eq!(view.scroll_top(), 1);
        assert!(!view.move_down());

        assert_eq!(view.find_next_match("flags"), Some(1));
        assert!(view
            .screen_reader_summary()
            .unwrap()
            .contains("line 2 of 3: Parses CLI flags."));

        let node = view
            .to_accessible_node(Rect::from_xywh(10.0, 10.0, 400.0, 200.0))
            .unwrap();
        assert_eq!(node.role, AccessibleRole::Dialog);
        assert_eq!(node.keyboard_shortcut.as_deref(), Some("Alt+F2"));
        let editor = node.find_by_id("accessibleView.editor.hover.1").unwrap();
        assert!(editor.state.read_only);
        assert!(editor.state.focused);
        assert!(editor.text_selection.is_some());

        // Closing returns the source node id for focus restoration.
        assert_eq!(view.close().as_deref(), Some("editor.main"));
        assert!(!view.is_open());

        // Multi-item cycling (notifications / comments).
        view.open_items(
            vec![
                AccessibleViewContent::from_text(
                    "n1",
                    AccessibleViewKind::Notification,
                    "Update Ready",
                    "Restart to apply 1.2.0",
                ),
                AccessibleViewContent::from_text(
                    "n2",
                    AccessibleViewKind::NotebookOutput,
                    "Cell 3",
                    "accuracy: 0.99",
                ),
            ],
            0,
        );
        assert!(view.screen_reader_summary().unwrap().contains("(1 of 2)"));
        assert!(view.show_next_item());
        assert_eq!(view.active_item_index(), 1);
        assert!(view.show_previous_item());
        assert!(!view.show_previous_item());
    }
}
