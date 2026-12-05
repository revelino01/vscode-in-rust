//! Extended editor tab sizing, pinned tab options, split-in-group state, Compare action
//! builders, and rich Reopen Closed Editor state snapshots.

use rustcode_editor::{EditorView, Position, Selection};
use rustcode_platform::render::Rect;
use serde::{Deserialize, Serialize};

/// Width sizing behavior for editor tabs (`workbench.editor.tabSizing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabSizingMode {
    /// Tab width adapts to title length (clamped to `[80, 220]`).
    #[default]
    Fit,
    /// Tabs shrink evenly down to a compact minimum before scrolling horizontally.
    Shrink,
    /// All unpinned tabs share a uniform fixed width.
    Fixed,
}

impl TabSizingMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "shrink" => Self::Shrink,
            "fixed" => Self::Fixed,
            _ => Self::Fit,
        }
    }
}

/// Visual sizing behavior for pinned tabs (`workbench.editor.pinnedTabSizing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinnedTabSizing {
    #[default]
    Normal,
    /// Icon-only compact pinned tabs (VS Code `"compact"`).
    Compact,
    /// Narrower pinned tabs showing icon + short title prefix.
    Shrink,
}

impl PinnedTabSizing {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "shrink" => Self::Shrink,
            _ => Self::Normal,
        }
    }
}

/// Full snapshot captured when closing an editor tab so `Reopen Closed Editor` (`Ctrl+Shift+T`)
/// restores the original group, cursor & multi-cursor selections, scroll offsets, pin state,
/// and unsaved/untitled buffer content + language mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedEditorState {
    pub uri: String,
    pub title: String,
    pub group_id: usize,
    pub cursor_position: Position,
    pub selections: Vec<Selection>,
    pub scroll_top: f32,
    pub scroll_left: f32,
    pub is_pinned: bool,
    pub is_preview: bool,
    pub untitled_content: Option<String>,
    pub language_id: Option<String>,
}

/// Side-by-side Split-in-Group pane state sharing the same underlying `TextDocument` inside a
/// single editor group (`workbench.action.splitEditorInGroup`).
pub struct SplitInGroupPane {
    pub uri: String,
    pub ratio: f32,
    /// `0` = primary (left) pane focused, `1` = secondary (right) pane focused.
    pub focused_pane: u8,
    pub secondary_editor: EditorView,
}

impl SplitInGroupPane {
    pub const DIVIDER_WIDTH: f32 = 4.0;

    /// Compute `(left_pane, divider_rect, right_pane)` inside `content_rect`.
    pub fn pane_rects(content_rect: Rect, ratio: f32) -> (Rect, Rect, Rect) {
        if !content_rect.is_finite_positive() {
            return (Rect::zero(), Rect::zero(), Rect::zero());
        }
        let clamped = ratio.clamp(0.15, 0.85);
        let usable = (content_rect.width() - Self::DIVIDER_WIDTH).max(0.0);
        let left_w = (usable * clamped).floor();
        let right_w = (usable - left_w).max(0.0);
        let left = Rect::from_xywh(
            content_rect.min_x(),
            content_rect.min_y(),
            left_w,
            content_rect.height(),
        );
        let divider = Rect::from_xywh(
            left.max_x(),
            content_rect.min_y(),
            Self::DIVIDER_WIDTH.min(content_rect.width()),
            content_rect.height(),
        );
        let right = Rect::from_xywh(
            divider.max_x(),
            content_rect.min_y(),
            right_w,
            content_rect.height(),
        );
        (left, divider, right)
    }
}

/// Built diff comparison payload for `Compare Active File with Saved` and
/// `Compare Active File with Clipboard`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareDiffSpec {
    pub uri: String,
    pub title: String,
    pub original: String,
    pub modified: String,
}

/// Pure builder for `Compare Active File with Saved`.
pub fn build_compare_with_saved_spec(
    file_uri: &str,
    title: &str,
    saved_on_disk: String,
    live_buffer: String,
) -> CompareDiffSpec {
    CompareDiffSpec {
        uri: format!("diff://saved/{file_uri}"),
        title: format!("{title} (Saved ↔ Working)"),
        original: saved_on_disk,
        modified: live_buffer,
    }
}

/// Pure builder for `Compare Active File with Clipboard`.
pub fn build_compare_with_clipboard_spec(
    file_uri: &str,
    title: &str,
    clipboard_text: &str,
    live_buffer: String,
) -> CompareDiffSpec {
    CompareDiffSpec {
        uri: format!("diff://clipboard/{file_uri}"),
        title: format!("Clipboard ↔ {title}"),
        original: clipboard_text.to_string(),
        modified: live_buffer,
    }
}
